//! Vulkan compute preview ISP for braun.
//!
//! Compiles `preview.wgsl` to SPIR-V once at startup, imports V4L2 capture
//! buffers directly via DMA-BUF (`VK_KHR_external_memory_fd` +
//! `VK_EXT_external_memory_dma_buf`) when available, and falls back to a
//! persistent host-visible upload buffer otherwise.

use std::ffi::{CStr, CString};
use std::os::fd::RawFd;
use std::sync::{Arc, Mutex, OnceLock};

use ash::vk;

use crate::camera::{Camera, Pipeline, SHADING_NODES, turned};
use crate::isp::{self, CLIP_RAMP, PREVIEW_CELLS, Rendering, Stats, Tone, ZONES_X, ZONES_Y};

const SHADER_WGSL: &str = include_str!("preview.wgsl");
const WORKGROUP_SIZE: u32 = 16;
const CENTRE_OFFSET: usize = 256 + ZONES_X * ZONES_Y * 4 + 1;
const STATS_U32S: usize = CENTRE_OFFSET + 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    dims0: [u32; 4],
    dims1: [u32; 4],
    dims2: [u32; 4],
    cell_dx: [u32; 4],
    cell_dy: [u32; 4],
    levels: [f32; 4],
    wb_dig: [f32; 4],
    ccm0: [f32; 4],
    ccm1: [f32; 4],
    ccm2: [f32; 4],
    refine_ltm: [f32; 4],
    shading: [[f32; 4]; SHADING_NODES],
    ltm_base: [[f32; 4]; (ZONES_X * ZONES_Y) / 4],
}

const _: () = assert!(size_of::<Params>() == 4480);

/// Compiles WGSL source into SPIR-V 1.3 words for Vulkan 1.1.
pub(crate) fn compile_wgsl(source: &str) -> Result<Vec<u32>, String> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|err| format!("wgsl parse failed: {}", err.emit_to_string(source)))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::SHADER_FLOAT16_IN_FLOAT32,
    );
    let info = validator
        .validate(&module)
        .map_err(|err| format!("wgsl validation failed: {}", err.emit_to_string(source)))?;
    let options = naga::back::spv::Options {
        lang_version: (1, 3),
        flags: naga::back::spv::WriterFlags::empty(),
        zero_initialize_workgroup_memory: naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
        ..naga::back::spv::Options::default()
    };
    naga::back::spv::write_vec(&module, &info, &options, None)
        .map_err(|err| format!("spir-v emit failed: {err}"))
}

/// Compiles `preview.wgsl` into SPIR-V 1.3 words for Vulkan 1.1.
fn compile_shader() -> Result<Vec<u32>, String> {
    compile_wgsl(SHADER_WGSL)
}

/// Shared Vulkan device and compiled preview compute pipeline.
pub struct Gpu {
    _entry: ash::Entry,
    instance: ash::Instance,
    pub(crate) device: ash::Device,
    pub(crate) queue: Mutex<vk::Queue>,
    pub(crate) queue_family: u32,
    pub(crate) memory_properties: vk::PhysicalDeviceMemoryProperties,
    external_memory_fd: Option<ash::khr::external_memory_fd::Device>,
    descriptor_set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pub(crate) tone_buffer: vk::Buffer,
    tone_memory: vk::DeviceMemory,
    pub(crate) tone_size: vk::DeviceSize,
    device_name: String,
    photo_pipelines: OnceLock<Result<crate::photo_gpu::PhotoPipelines, String>>,
}

// SAFETY: All mutable Vulkan state (`queue`) is guarded by a Mutex; immutable
// Vulkan handles (`device`, `pipeline`, `tone_buffer`, etc.) are thread-safe
// for read/use per the Vulkan specification.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    /// Initializes Vulkan on the first hardware GPU with a compute queue.
    pub fn new() -> Result<Arc<Self>, String> {
        let spirv = compile_shader()?;

        // SAFETY: dynamically loads libvulkan.so.1 via ash.
        let entry = unsafe { ash::Entry::load() }.map_err(|err| format!("load vulkan: {err}"))?;

        let app_name = CString::new("braun").unwrap();
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .api_version(vk::make_api_version(0, 1, 1, 0));
        let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);

        // SAFETY: valid instance create info.
        let instance = unsafe { entry.create_instance(&create_info, None) }
            .map_err(|err| format!("create instance: {err}"))?;

        let init = (|| -> Result<Self, String> {
            // SAFETY: valid instance.
            let physical_devices = unsafe { instance.enumerate_physical_devices() }
                .map_err(|err| format!("enumerate devices: {err}"))?;

            let mut chosen = None;
            for pd in physical_devices {
                // SAFETY: valid physical device handle.
                let props = unsafe { instance.get_physical_device_properties(pd) };
                if props.device_type == vk::PhysicalDeviceType::CPU {
                    continue;
                }
                if props.api_version < vk::make_api_version(0, 1, 1, 0) {
                    continue;
                }
                // SAFETY: valid physical device handle.
                let families = unsafe { instance.get_physical_device_queue_family_properties(pd) };
                let Some(queue_family) = families.iter().position(|qf| {
                    qf.queue_count > 0 && qf.queue_flags.contains(vk::QueueFlags::COMPUTE)
                }) else {
                    continue;
                };
                let name = CStr::from_bytes_until_nul(
                    // SAFETY: device_name is an i8 array of fixed length.
                    unsafe {
                        std::slice::from_raw_parts(
                            props.device_name.as_ptr().cast::<u8>(),
                            props.device_name.len(),
                        )
                    },
                )
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "unknown gpu".into());
                chosen = Some((pd, queue_family as u32, name));
                break;
            }

            let Some((physical_device, queue_family, device_name)) = chosen else {
                return Err("no Vulkan 1.1 hardware GPU with compute queue found".into());
            };

            // SAFETY: valid physical device handle.
            let exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }
                .unwrap_or_default();
            let has_ext = |wanted: &CStr| {
                exts.iter().any(|ext| {
                    CStr::from_bytes_until_nul(
                        // SAFETY: extension_name is an i8 array of fixed length.
                        unsafe {
                            std::slice::from_raw_parts(
                                ext.extension_name.as_ptr().cast::<u8>(),
                                ext.extension_name.len(),
                            )
                        },
                    )
                    .is_ok_and(|name| name == wanted)
                })
            };

            let dmabuf_supported = has_ext(ash::khr::external_memory_fd::NAME)
                && has_ext(ash::ext::external_memory_dma_buf::NAME);

            let mut enabled_exts = Vec::new();
            if dmabuf_supported {
                enabled_exts.push(ash::khr::external_memory_fd::NAME.as_ptr());
                enabled_exts.push(ash::ext::external_memory_dma_buf::NAME.as_ptr());
            }

            let priorities = [1.0f32];
            let queue_infos = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(queue_family)
                .queue_priorities(&priorities)];
            let device_info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&enabled_exts);

            // SAFETY: valid device create info on chosen physical device.
            let device = unsafe { instance.create_device(physical_device, &device_info, None) }
                .map_err(|err| format!("create device: {err}"))?;

            // SAFETY: valid device and queue family index.
            let queue = unsafe { device.get_device_queue(queue_family, 0) };
            // SAFETY: valid physical device.
            let memory_properties =
                unsafe { instance.get_physical_device_memory_properties(physical_device) };

            let external_memory_fd = dmabuf_supported
                .then(|| ash::khr::external_memory_fd::Device::new(&instance, &device));

            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(3)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(4)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            let dsl_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
            // SAFETY: valid descriptor set layout info.
            let descriptor_set_layout =
                unsafe { device.create_descriptor_set_layout(&dsl_info, None) }
                    .map_err(|err| format!("create descriptor set layout: {err}"))?;

            let set_layouts = [descriptor_set_layout];
            let pl_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
            // SAFETY: valid pipeline layout info.
            let pipeline_layout = unsafe { device.create_pipeline_layout(&pl_info, None) }
                .map_err(|err| format!("create pipeline layout: {err}"))?;

            let shader_info = vk::ShaderModuleCreateInfo::default().code(&spirv);
            // SAFETY: spirv was emitted and validated by naga.
            let shader_module = unsafe { device.create_shader_module(&shader_info, None) }
                .map_err(|err| format!("create shader module: {err}"))?;

            let entry_name = CString::new("main").unwrap();
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(shader_module)
                .name(&entry_name);
            let cp_info = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(pipeline_layout);
            // SAFETY: valid compute pipeline info.
            let pipeline_res = unsafe {
                device.create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None)
            };
            // SAFETY: shader module is no longer needed after pipeline creation.
            unsafe { device.destroy_shader_module(shader_module, None) };
            let pipeline =
                pipeline_res.map_err(|(_, err)| format!("create compute pipeline: {err}"))?[0];

            // Upload immutable tone LUT once into a GPU-readable buffer.
            let tone = Tone::new();
            let tone_u32: Vec<u32> = tone.lut().iter().map(|&v| v as u32).collect();
            let tone_bytes = (tone_u32.len() * size_of::<u32>()) as vk::DeviceSize;
            let tone_buf = MappedBuffer::create(
                &device,
                &memory_properties,
                tone_bytes,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                true,
            )?;
            // SAFETY: tone_buf is mapped for at least tone_bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    tone_u32.as_ptr().cast::<u8>(),
                    tone_buf.ptr,
                    tone_bytes as usize,
                );
            }
            tone_buf.flush(&device)?;
            let (tone_buffer, tone_memory) = tone_buf.into_unmapped(&device);

            Ok(Self {
                _entry: entry,
                instance: instance.clone(),
                device,
                queue: Mutex::new(queue),
                queue_family,
                memory_properties,
                external_memory_fd,
                descriptor_set_layout,
                pipeline_layout,
                pipeline,
                tone_buffer,
                tone_memory,
                tone_size: tone_bytes,
                device_name,
                photo_pipelines: OnceLock::new(),
            })
        })();

        match init {
            Ok(gpu) => Ok(Arc::new(gpu)),
            Err(err) => {
                // SAFETY: instance was created above and no device survived.
                unsafe { instance.destroy_instance(None) };
                Err(err)
            }
        }
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn supports_dmabuf(&self) -> bool {
        self.external_memory_fd.is_some()
    }

    pub(crate) fn photo_pipelines(&self) -> Result<&crate::photo_gpu::PhotoPipelines, String> {
        self.photo_pipelines
            .get_or_init(|| crate::photo_gpu::PhotoPipelines::new(&self.device))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Creates per-session Vulkan resources for streaming `camera`.
    pub fn open_session(
        self: &Arc<Self>,
        camera: &Camera,
        stride: usize,
        dmabufs: &[Option<(RawFd, usize)>],
        max_raw_bytes: usize,
    ) -> Result<GpuSession, String> {
        let out_bytes = isp::largest_preview(camera).max(4) as vk::DeviceSize;
        let stats_bytes = (STATS_U32S * size_of::<u32>()) as vk::DeviceSize;
        let params_bytes = size_of::<Params>() as vk::DeviceSize;

        let out_buf = MappedBuffer::create(
            &self.device,
            &self.memory_properties,
            out_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            true,
        )?;
        let stats_buf = MappedBuffer::create(
            &self.device,
            &self.memory_properties,
            stats_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            true,
        )?;
        let params_buf = MappedBuffer::create(
            &self.device,
            &self.memory_properties,
            params_bytes,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
            true,
        )?;

        let raw_source = self.try_import_dmabufs(dmabufs).unwrap_or_else(|reason| {
            if self.external_memory_fd.is_some() {
                eprintln!(
                    "braun: {}: dmabuf import fell back to upload ({reason})",
                    camera.id
                );
            }
            RawSource::PendingUpload
        });

        let raw_source = match raw_source {
            RawSource::Dmabuf(imported) => RawSource::Dmabuf(imported),
            RawSource::PendingUpload => {
                let raw_size = (max_raw_bytes.max(4) + 3) & !3;
                let upload = MappedBuffer::create(
                    &self.device,
                    &self.memory_properties,
                    raw_size as vk::DeviceSize,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    false,
                )?;
                RawSource::Upload(upload)
            }
            RawSource::Upload(upload) => RawSource::Upload(upload),
        };

        let set_count = match &raw_source {
            RawSource::Dmabuf(imported) => imported.len() as u32,
            RawSource::Upload(_) => 1,
            RawSource::PendingUpload => unreachable!(),
        };

        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(set_count * 4),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(set_count),
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(set_count)
            .pool_sizes(&pool_sizes);
        // SAFETY: valid pool info.
        let descriptor_pool = unsafe { self.device.create_descriptor_pool(&pool_info, None) }
            .map_err(|err| format!("create descriptor pool: {err}"))?;

        let layouts = vec![self.descriptor_set_layout; set_count as usize];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(descriptor_pool)
            .set_layouts(&layouts);
        // SAFETY: valid descriptor set allocation info.
        let descriptor_sets = unsafe { self.device.allocate_descriptor_sets(&alloc_info) }
            .map_err(|err| format!("allocate descriptor sets: {err}"))?;

        for (index, &set) in descriptor_sets.iter().enumerate() {
            let (raw_buffer, raw_size) = match &raw_source {
                RawSource::Dmabuf(imported) => (imported[index].buffer, imported[index].size),
                RawSource::Upload(upload) => (upload.buffer, upload.size),
                RawSource::PendingUpload => unreachable!(),
            };
            let raw_info = [vk::DescriptorBufferInfo::default()
                .buffer(raw_buffer)
                .offset(0)
                .range(raw_size)];
            let out_info = [vk::DescriptorBufferInfo::default()
                .buffer(out_buf.buffer)
                .offset(0)
                .range(out_buf.size)];
            let stats_info = [vk::DescriptorBufferInfo::default()
                .buffer(stats_buf.buffer)
                .offset(0)
                .range(stats_buf.size)];
            let tone_info = [vk::DescriptorBufferInfo::default()
                .buffer(self.tone_buffer)
                .offset(0)
                .range(self.tone_size)];
            let params_info = [vk::DescriptorBufferInfo::default()
                .buffer(params_buf.buffer)
                .offset(0)
                .range(params_buf.size)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&raw_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&out_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&stats_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&tone_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(4)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(&params_info),
            ];
            // SAFETY: all referenced buffers and descriptor set are live.
            unsafe { self.device.update_descriptor_sets(&writes, &[]) };
        }

        let cp_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: valid command pool create info.
        let command_pool = unsafe { self.device.create_command_pool(&cp_info, None) }
            .map_err(|err| format!("create command pool: {err}"))?;

        let cb_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: valid command buffer allocate info.
        let command_buffer = unsafe { self.device.allocate_command_buffers(&cb_info) }
            .map_err(|err| format!("allocate command buffer: {err}"))?[0];

        let fence_info = vk::FenceCreateInfo::default();
        // SAFETY: valid fence create info.
        let fence = unsafe { self.device.create_fence(&fence_info, None) }
            .map_err(|err| format!("create fence: {err}"))?;

        let mode = match &raw_source {
            RawSource::Dmabuf(_) => "dmabuf",
            RawSource::Upload(_) => "upload",
            RawSource::PendingUpload => unreachable!(),
        };
        eprintln!(
            "braun: {}: preview on {} (vulkan {mode})",
            camera.id, self.device_name
        );

        Ok(GpuSession {
            gpu: Arc::clone(self),
            stride,
            raw_source,
            out_buf,
            stats_buf,
            params_buf,
            descriptor_pool,
            descriptor_sets,
            command_pool,
            command_buffer,
            fence,
        })
    }

    fn try_import_dmabufs(&self, dmabufs: &[Option<(RawFd, usize)>]) -> Result<RawSource, String> {
        let Some(ext_fd) = &self.external_memory_fd else {
            return Err("VK_EXT_external_memory_dma_buf unavailable".into());
        };
        if dmabufs.is_empty() {
            return Err("no capture buffers".into());
        }
        let mut imported: Vec<ImportedBuffer> = Vec::with_capacity(dmabufs.len());
        for (index, entry) in dmabufs.iter().enumerate() {
            let Some((raw_fd, byte_len)) = *entry else {
                for buf in imported {
                    buf.destroy(&self.device);
                }
                return Err(format!("buffer {index} has no exported dmabuf"));
            };
            match self.import_one_dmabuf(ext_fd, raw_fd, byte_len) {
                Ok(buf) => imported.push(buf),
                Err(err) => {
                    for buf in imported {
                        buf.destroy(&self.device);
                    }
                    return Err(format!("buffer {index}: {err}"));
                }
            }
        }
        Ok(RawSource::Dmabuf(imported))
    }

    fn import_one_dmabuf(
        &self,
        ext_fd: &ash::khr::external_memory_fd::Device,
        raw_fd: RawFd,
        byte_len: usize,
    ) -> Result<ImportedBuffer, String> {
        let size = (byte_len & !3) as vk::DeviceSize;
        if size == 0 {
            return Err("zero-sized dmabuf".into());
        }
        let mut ext_buf_info = vk::ExternalMemoryBufferCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let buf_info = vk::BufferCreateInfo::default()
            .push_next(&mut ext_buf_info)
            .size(size)
            .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: valid buffer create info with external memory handle type.
        let buffer = unsafe { self.device.create_buffer(&buf_info, None) }
            .map_err(|err| format!("create external buffer: {err}"))?;

        // SAFETY: valid buffer.
        let mem_reqs = unsafe { self.device.get_buffer_memory_requirements(buffer) };

        // SAFETY: dup creates an independent fd whose ownership transfers to
        // Vulkan if and only if allocate_memory succeeds.
        let dup_fd = unsafe { libc::dup(raw_fd) };
        if dup_fd < 0 {
            // SAFETY: clean up buffer on failure.
            unsafe { self.device.destroy_buffer(buffer, None) };
            return Err(format!("dup dmabuf: {}", std::io::Error::last_os_error()));
        }

        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: valid external memory fd handle and output struct.
        let props_res = unsafe {
            ext_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                dup_fd,
                &mut fd_props,
            )
        };
        if let Err(err) = props_res {
            // SAFETY: Vulkan did not take ownership of dup_fd.
            unsafe {
                libc::close(dup_fd);
                self.device.destroy_buffer(buffer, None);
            }
            return Err(format!("get_memory_fd_properties: {err}"));
        }

        let valid_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
        let memory_type_index = find_memory_type(
            &self.memory_properties,
            valid_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .or_else(|| {
            find_memory_type(
                &self.memory_properties,
                valid_bits,
                vk::MemoryPropertyFlags::empty(),
            )
        });
        let Some(memory_type_index) = memory_type_index else {
            // SAFETY: Vulkan did not take ownership of dup_fd.
            unsafe {
                libc::close(dup_fd);
                self.device.destroy_buffer(buffer, None);
            }
            return Err(format!("no compatible memory type (bits {valid_bits:#x})"));
        };

        let mut import_info = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(dup_fd);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .push_next(&mut import_info)
            .push_next(&mut dedicated)
            .allocation_size(mem_reqs.size)
            .memory_type_index(memory_type_index);

        // SAFETY: valid import allocation info; Vulkan takes ownership of dup_fd on Ok.
        let memory = match unsafe { self.device.allocate_memory(&alloc_info, None) } {
            Ok(memory) => memory,
            Err(err) => {
                // SAFETY: allocate_memory failed so caller still owns dup_fd.
                unsafe {
                    libc::close(dup_fd);
                    self.device.destroy_buffer(buffer, None);
                }
                return Err(format!("allocate/import dmabuf memory: {err}"));
            }
        };

        // SAFETY: buffer and imported memory are valid and sized compatibly.
        if let Err(err) = unsafe { self.device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                self.device.destroy_buffer(buffer, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("bind dmabuf memory: {err}"));
        }

        Ok(ImportedBuffer {
            buffer,
            memory,
            size,
        })
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: destroying all Vulkan resources in reverse creation order
        // after waiting for device idle.
        unsafe {
            let _ = self.device.device_wait_idle();
            if let Some(Ok(photo)) = self.photo_pipelines.get() {
                photo.destroy(&self.device);
            }
            self.device.destroy_buffer(self.tone_buffer, None);
            self.device.free_memory(self.tone_memory, None);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device
                .destroy_pipeline_layout(self.pipeline_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

struct ImportedBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: vk::DeviceSize,
}

impl ImportedBuffer {
    fn destroy(self, device: &ash::Device) {
        // SAFETY: buffer and memory belong solely to this ImportedBuffer.
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

enum RawSource {
    Dmabuf(Vec<ImportedBuffer>),
    Upload(MappedBuffer),
    PendingUpload,
}

pub(crate) struct MappedBuffer {
    pub(crate) buffer: vk::Buffer,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) size: vk::DeviceSize,
    pub(crate) ptr: *mut u8,
    coherent: bool,
}

impl MappedBuffer {
    pub(crate) fn create(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        size: vk::DeviceSize,
        usage: vk::BufferUsageFlags,
        prefer_cached: bool,
    ) -> Result<Self, String> {
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: valid buffer create info.
        let buffer = unsafe { device.create_buffer(&buf_info, None) }
            .map_err(|err| format!("create buffer: {err}"))?;
        // SAFETY: valid buffer.
        let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };

        let preferences = if prefer_cached {
            [
                vk::MemoryPropertyFlags::HOST_VISIBLE
                    | vk::MemoryPropertyFlags::HOST_COHERENT
                    | vk::MemoryPropertyFlags::HOST_CACHED,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_CACHED,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            ]
        } else {
            [
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::HOST_VISIBLE
                    | vk::MemoryPropertyFlags::HOST_COHERENT
                    | vk::MemoryPropertyFlags::HOST_CACHED,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_CACHED,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            ]
        };

        let memory_type_index = preferences
            .iter()
            .find_map(|&flags| find_memory_type(mem_props, reqs.memory_type_bits, flags));
        let Some(memory_type_index) = memory_type_index else {
            // SAFETY: clean up buffer on failure.
            unsafe { device.destroy_buffer(buffer, None) };
            return Err("no host-visible Vulkan memory type".into());
        };
        let coherent = mem_props.memory_types[memory_type_index as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_COHERENT);

        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(memory_type_index);
        // SAFETY: valid allocation info.
        let memory = match unsafe { device.allocate_memory(&alloc_info, None) } {
            Ok(memory) => memory,
            Err(err) => {
                // SAFETY: clean up buffer on failure.
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(format!("allocate buffer memory: {err}"));
            }
        };
        // SAFETY: valid buffer and memory.
        if let Err(err) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                device.destroy_buffer(buffer, None);
                device.free_memory(memory, None);
            }
            return Err(format!("bind buffer memory: {err}"));
        }
        // SAFETY: memory is HOST_VISIBLE and freshly allocated.
        let ptr = match unsafe { device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) } {
            Ok(ptr) => ptr.cast::<u8>(),
            Err(err) => {
                unsafe {
                    device.destroy_buffer(buffer, None);
                    device.free_memory(memory, None);
                }
                return Err(format!("map buffer memory: {err}"));
            }
        };

        Ok(Self {
            buffer,
            memory,
            size,
            ptr,
            coherent,
        })
    }

    pub(crate) fn flush(&self, device: &ash::Device) -> Result<(), String> {
        if self.coherent {
            return Ok(());
        }
        let range = [vk::MappedMemoryRange::default()
            .memory(self.memory)
            .offset(0)
            .size(vk::WHOLE_SIZE)];
        // SAFETY: memory is mapped and WHOLE_SIZE is valid for non-coherent flush.
        unsafe { device.flush_mapped_memory_ranges(&range) }
            .map_err(|err| format!("flush mapped memory: {err}"))
    }

    pub(crate) fn invalidate(&self, device: &ash::Device) -> Result<(), String> {
        if self.coherent {
            return Ok(());
        }
        let range = [vk::MappedMemoryRange::default()
            .memory(self.memory)
            .offset(0)
            .size(vk::WHOLE_SIZE)];
        // SAFETY: memory is mapped and WHOLE_SIZE is valid for non-coherent invalidate.
        unsafe { device.invalidate_mapped_memory_ranges(&range) }
            .map_err(|err| format!("invalidate mapped memory: {err}"))
    }

    fn into_unmapped(self, device: &ash::Device) -> (vk::Buffer, vk::DeviceMemory) {
        // SAFETY: memory is currently mapped.
        unsafe { device.unmap_memory(self.memory) };
        (self.buffer, self.memory)
    }

    pub(crate) fn destroy(self, device: &ash::Device) {
        // SAFETY: buffer and mapped memory belong solely to this MappedBuffer.
        unsafe {
            device.unmap_memory(self.memory);
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

/// Device-local GPU buffer (with automatic fallback to host-visible on unified
/// memory architectures if needed).
pub(crate) struct DeviceBuffer {
    pub(crate) buffer: vk::Buffer,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) size: vk::DeviceSize,
}

impl DeviceBuffer {
    pub(crate) fn create(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        size: vk::DeviceSize,
        usage: vk::BufferUsageFlags,
    ) -> Result<Self, String> {
        let size = size.max(4);
        let buf_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: valid buffer create info.
        let buffer = unsafe { device.create_buffer(&buf_info, None) }
            .map_err(|err| format!("create device buffer: {err}"))?;
        // SAFETY: valid buffer.
        let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
        let memory_type_index = find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .or_else(|| {
            find_memory_type(
                mem_props,
                reqs.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            )
        });
        let Some(memory_type_index) = memory_type_index else {
            // SAFETY: clean up buffer on failure.
            unsafe { device.destroy_buffer(buffer, None) };
            return Err("no usable Vulkan memory type".into());
        };
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(memory_type_index);
        // SAFETY: valid allocation info.
        let memory = match unsafe { device.allocate_memory(&alloc_info, None) } {
            Ok(memory) => memory,
            Err(err) => {
                // SAFETY: clean up buffer on failure.
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(format!("allocate device memory: {err}"));
            }
        };
        // SAFETY: valid buffer and memory.
        if let Err(err) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                device.destroy_buffer(buffer, None);
                device.free_memory(memory, None);
            }
            return Err(format!("bind device buffer memory: {err}"));
        }
        Ok(Self {
            buffer,
            memory,
            size,
        })
    }

    pub(crate) fn destroy(self, device: &ash::Device) {
        // SAFETY: buffer and memory belong solely to this DeviceBuffer.
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..props.memory_type_count).find(|&idx| {
        (type_bits & (1 << idx)) != 0
            && props.memory_types[idx as usize]
                .property_flags
                .contains(required)
    })
}

/// Per-camera-session Vulkan compute runner.
pub struct GpuSession {
    gpu: Arc<Gpu>,
    stride: usize,
    raw_source: RawSource,
    out_buf: MappedBuffer,
    stats_buf: MappedBuffer,
    params_buf: MappedBuffer,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: Vec<vk::DescriptorSet>,
    command_pool: vk::CommandPool,
    command_buffer: vk::CommandBuffer,
    fence: vk::Fence,
}

impl GpuSession {
    /// Renders `raw_data` (or its imported DMA-BUF at `frame_index`) to the
    /// persistent BGRA output buffer and gathers AE/AWB statistics.
    #[allow(clippy::too_many_arguments)]
    pub fn preview(
        &mut self,
        frame_index: usize,
        raw_data: &[u8],
        camera: &Camera,
        rendering: &Rendering,
        gain: f32,
        digital: f32,
        zoom: f32,
    ) -> Result<(&[u8], usize, usize, Stats), String> {
        let cells_x = camera.width as usize / 2;
        let cells_y = camera.height as usize / 2;
        let (seen_x, seen_y) = isp::cropped(cells_x, cells_y, zoom);
        let (first_x, first_y) = ((cells_x - seen_x) / 2, (cells_y - seen_y) / 2);
        let step = seen_x.div_ceil(PREVIEW_CELLS).max(1);
        let width = seen_x / step;
        let height = seen_y / step;
        let (out_width, out_height) = turned(width, height, camera.rotation);
        let out_bytes = out_width * out_height * 4;
        if out_bytes > self.out_buf.size as usize {
            return Err("preview output exceeds allocated GPU buffer".into());
        }

        let cell = camera.bayer.cell();
        let black = camera.black;
        let scale = 1.0 / (1023.0 - black);
        let clip = camera.clip;
        let knee = clip - CLIP_RAMP;
        let has_shading = !camera.colour.shading.is_empty();
        let is_mtk = matches!(camera.pipeline, Pipeline::MtkSeninf { .. });
        let do_refine = rendering.preview_enhance || rendering.processing.denoise;
        let [dn_chroma, dn_luma, dn_sigma, dn_shadow_floor, dn_sharpen] =
            isp::preview_refine_params(
                rendering.preview_enhance,
                rendering.processing.denoise,
                gain,
                digital,
            );
        let flags = u32::from(camera.mirror)
            | (u32::from(is_mtk) << 1)
            | (u32::from(has_shading) << 2)
            | (u32::from(rendering.processing.centre_meter) << 3)
            | (u32::from(do_refine) << 4)
            | (u32::from(rendering.preview_enhance) << 5);

        let mut shading = [[1.0f32; 4]; SHADING_NODES];
        if has_shading {
            for (dst, src) in shading.iter_mut().zip(&rendering.shading) {
                *dst = [src[0], src[1], src[2], 0.0];
            }
        }
        let mut ltm_base = [[0.0f32; 4]; (ZONES_X * ZONES_Y) / 4];
        for (idx, dst) in ltm_base.iter_mut().enumerate() {
            let b = idx * 4;
            *dst = [
                rendering.preview_ltm_base[b],
                rendering.preview_ltm_base[b + 1],
                rendering.preview_ltm_base[b + 2],
                rendering.preview_ltm_base[b + 3],
            ];
        }
        let ltm_str = if rendering.preview_enhance {
            rendering.preview_ltm_strength
        } else {
            [0.0, 0.0]
        };
        let m = rendering.ccm;
        let params = Params {
            dims0: [
                width as u32,
                height as u32,
                out_width as u32,
                out_height as u32,
            ],
            dims1: [
                self.stride as u32,
                first_x as u32,
                first_y as u32,
                step as u32,
            ],
            dims2: [cells_x as u32, cells_y as u32, camera.rotation, flags],
            cell_dx: [
                cell[0].0 as u32,
                cell[1].0 as u32,
                cell[2].0 as u32,
                cell[3].0 as u32,
            ],
            cell_dy: [
                cell[0].1 as u32,
                cell[1].1 as u32,
                cell[2].1 as u32,
                cell[3].1 as u32,
            ],
            levels: [black, scale, clip, knee],
            wb_dig: [rendering.wb[0], rendering.wb[1], rendering.wb[2], digital],
            ccm0: [m[0], m[1], m[2], dn_chroma],
            ccm1: [m[3], m[4], m[5], dn_luma],
            ccm2: [m[6], m[7], m[8], dn_sigma],
            refine_ltm: [dn_shadow_floor, dn_sharpen, ltm_str[0], ltm_str[1]],
            shading,
            ltm_base,
        };

        // SAFETY: params_buf is mapped and sized to size_of::<Params>().
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const params).cast::<u8>(),
                self.params_buf.ptr,
                size_of::<Params>(),
            );
        }
        self.params_buf.flush(&self.gpu.device)?;

        // SAFETY: stats_buf is mapped for STATS_U32S * 4 bytes.
        unsafe {
            std::ptr::write_bytes(self.stats_buf.ptr, 0, STATS_U32S * size_of::<u32>());
        }
        self.stats_buf.flush(&self.gpu.device)?;

        let descriptor_set = match &self.raw_source {
            RawSource::Dmabuf(_) => *self
                .descriptor_sets
                .get(frame_index)
                .ok_or_else(|| format!("frame index {frame_index} out of range"))?,
            RawSource::Upload(upload) => {
                if raw_data.len() > upload.size as usize {
                    return Err("raw frame exceeds upload buffer".into());
                }
                // SAFETY: upload is mapped and bounds-checked above.
                unsafe {
                    std::ptr::copy_nonoverlapping(raw_data.as_ptr(), upload.ptr, raw_data.len());
                }
                upload.flush(&self.gpu.device)?;
                self.descriptor_sets[0]
            }
            RawSource::PendingUpload => unreachable!(),
        };

        let device = &self.gpu.device;
        let cb = self.command_buffer;

        // SAFETY: command buffer is not in flight (fence was waited on previous frame).
        unsafe {
            device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())
                .map_err(|err| format!("reset command buffer: {err}"))?;
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device
                .begin_command_buffer(cb, &begin)
                .map_err(|err| format!("begin command buffer: {err}"))?;

            // Invalidate GPU caches before reading host-updated buffers or a
            // ring-buffered V4L2 DMA-BUF rewritten by hardware since last use.
            let pre_barrier = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE | vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)];
            device.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &pre_barrier,
                &[],
                &[],
            );

            device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.gpu.pipeline);
            device.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.gpu.pipeline_layout,
                0,
                &[descriptor_set],
                &[],
            );
            device.cmd_dispatch(
                cb,
                (width as u32).div_ceil(WORKGROUP_SIZE),
                (height as u32).div_ceil(WORKGROUP_SIZE),
                1,
            );

            let post_barrier = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)];
            device.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &post_barrier,
                &[],
                &[],
            );

            device
                .end_command_buffer(cb)
                .map_err(|err| format!("end command buffer: {err}"))?;
            device
                .reset_fences(&[self.fence])
                .map_err(|err| format!("reset fence: {err}"))?;

            let cbs = [cb];
            let submit = [vk::SubmitInfo::default().command_buffers(&cbs)];
            let queue = self
                .gpu
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            device
                .queue_submit(*queue, &submit, self.fence)
                .map_err(|err| format!("queue submit: {err}"))?;
            drop(queue);

            device
                .wait_for_fences(&[self.fence], true, 2_000_000_000)
                .map_err(|err| format!("wait fence: {err}"))?;
        }

        self.out_buf.invalidate(device)?;
        self.stats_buf.invalidate(device)?;

        // SAFETY: stats_buf is 4-byte aligned (Vulkan allocation) and holds STATS_U32S u32s.
        let stats_raw =
            unsafe { std::slice::from_raw_parts(self.stats_buf.ptr.cast::<u32>(), STATS_U32S) };
        let mut histogram = [0u32; 256];
        histogram.copy_from_slice(&stats_raw[..256]);
        let zone_count = ZONES_X * ZONES_Y;
        let mut zones = Vec::with_capacity(zone_count);
        let mut counts = Vec::with_capacity(zone_count);
        for z in 0..zone_count {
            let base = 256 + z * 4;
            zones.push([
                stats_raw[base] as f64 / 65536.0,
                stats_raw[base + 1] as f64 / 65536.0,
                stats_raw[base + 2] as f64 / 65536.0,
            ]);
            counts.push(stats_raw[base + 3]);
        }
        let luminance = stats_raw[256 + zone_count * 4] as f64 / 512.0;
        let stats_cells = (width.div_ceil(4) * height.div_ceil(4)) as u32;
        let stats = isp::stats_from_raw(
            &histogram,
            zones,
            counts,
            luminance,
            stats_cells,
            stats_raw[CENTRE_OFFSET..].try_into().unwrap(),
        );

        // SAFETY: out_buf is mapped for at least out_bytes and GPU writes are visible.
        let bgra = unsafe { std::slice::from_raw_parts(self.out_buf.ptr, out_bytes) };
        Ok((bgra, out_width, out_height, stats))
    }
}

impl Drop for GpuSession {
    fn drop(&mut self) {
        let device = &self.gpu.device;
        // SAFETY: wait for queue idle before releasing session resources.
        unsafe {
            let _ = device.device_wait_idle();
            device.destroy_fence(self.fence, None);
            device.destroy_command_pool(self.command_pool, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
        }
        let raw = std::mem::replace(&mut self.raw_source, RawSource::PendingUpload);
        match raw {
            RawSource::Dmabuf(imported) => {
                for buf in imported {
                    buf.destroy(device);
                }
            }
            RawSource::Upload(upload) => upload.destroy(device),
            RawSource::PendingUpload => {}
        }
        // Dummy-move MappedBuffers out via std::ptr::read? Better: destroy in place.
        // SAFETY: Drop runs once; out_buf, stats_buf, params_buf are never used again.
        unsafe {
            device.unmap_memory(self.out_buf.memory);
            device.destroy_buffer(self.out_buf.buffer, None);
            device.free_memory(self.out_buf.memory, None);
            device.unmap_memory(self.stats_buf.memory);
            device.destroy_buffer(self.stats_buf.buffer, None);
            device.free_memory(self.stats_buf.memory, None);
            device.unmap_memory(self.params_buf.memory);
            device.destroy_buffer(self.params_buf.buffer, None);
            device.free_memory(self.params_buf.memory, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Gpu, compile_shader};
    use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline};
    use crate::isp::{self, Rendering, Tone};

    #[test]
    fn shader_compiles_to_spirv() {
        let words = compile_shader().expect("preview.wgsl must compile to SPIR-V");
        assert!(words.len() > 16);
        // SPIR-V magic number
        assert_eq!(words[0], 0x0723_0203);
    }

    #[test]
    fn preview_denoise_cleans_noise_and_matches_cpu() {
        let (w, h) = (128usize, 96usize);
        let stride = w * 5 / 4;
        let mut raw = vec![0u8; stride * h];
        // Noisy grey left half + clean bright right half to test edge preservation.
        for y in 0..h {
            let row = &mut raw[y * stride..][..stride];
            for g in 0..w / 4 {
                let mut lsb = 0u8;
                for s in 0..4 {
                    let x = g * 4 + s;
                    let hash = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263)) >> 13) & 63;
                    let v = if x < w / 2 {
                        (260 + hash as i32 - 32).clamp(64, 1023) as u16
                    } else {
                        650
                    };
                    row[g * 5 + s] = (v >> 2) as u8;
                    lsb |= ((v & 3) as u8) << (s * 2);
                }
                row[g * 5 + 4] = lsb;
            }
        }
        let cam = Camera {
            id: "test".into(),
            model: "test".into(),
            name: "TEST".into(),
            entity: "test".into(),
            media: std::path::PathBuf::new(),
            phy: "phy0".into(),
            pipeline: Pipeline::QcomCamss,
            facing: Facing::Back,
            role: None,
            zoom: None,
            width: w as u32,
            height: h as u32,
            bayer: Bayer::Rggb,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 1000,
            line_step: 1,
            gain: None,
            gain_codes: 0..=0,
            max_gain: 16.0,
            rotation: 90,
            mirror: false,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        };
        let mut r_off = Rendering::neutral(&cam.colour);
        r_off.preview_enhance = false;
        r_off.processing.denoise = false;
        let mut r_on = Rendering::neutral(&cam.colour);
        r_on.preview_enhance = true;
        r_on.processing.denoise = false;
        let tone = Tone::new();
        let (p_off, stats_off) = isp::preview(&raw, stride, &cam, &r_off, 8.0, 2.0, 1.0, &tone);
        // Seed temporal preview LTM so both CPU and GPU paths also exercise LTM parity.
        isp::update_preview_ltm(&stats_off, &mut r_on, 8.0, 2.0);
        let (p_on, _) = isp::preview(&raw, stride, &cam, &r_on, 8.0, 2.0, 1.0, &tone);

        let chroma_var = |buf: &[u8], pw: usize, ph: usize| -> f64 {
            let mut sum = 0.0f64;
            let mut n = 0usize;
            for y in 4..ph / 2 - 4 {
                for x in 4..pw - 4 {
                    let i = (y * pw + x) * 4;
                    let rb = buf[i + 2] as f64 - buf[i] as f64;
                    sum += rb * rb;
                    n += 1;
                }
            }
            let mean_sq = sum / n.max(1) as f64;
            // Measure variation relative to local average via adjacent diff.
            let mut dsum = 0.0f64;
            let mut dn = 0usize;
            for y in 4..ph / 2 - 4 {
                for x in 4..pw - 5 {
                    let i = (y * pw + x) * 4;
                    let j = i + 4;
                    let rb0 = buf[i + 2] as f64 - buf[i] as f64;
                    let rb1 = buf[j + 2] as f64 - buf[j] as f64;
                    dsum += (rb1 - rb0).powi(2);
                    dn += 1;
                }
            }
            let _ = mean_sq;
            dsum / dn.max(1) as f64
        };
        let v_off = chroma_var(&p_off.bgra, p_off.width, p_off.height);
        let v_on = chroma_var(&p_on.bgra, p_on.width, p_on.height);
        assert!(
            v_on < v_off * 0.5,
            "CPU preview denoise should cut chroma noise variance in half: off={v_off:.1} on={v_on:.1}"
        );

        let Ok(gpu) = Gpu::new() else {
            return;
        };
        let mut session = gpu.open_session(&cam, stride, &[], raw.len()).unwrap();
        let (g_on, gw, gh, _) = session
            .preview(0, &raw, &cam, &r_on, 8.0, 2.0, 1.0)
            .unwrap();
        assert_eq!((gw, gh), (p_on.width, p_on.height));
        let v_gpu = chroma_var(g_on, gw, gh);
        assert!(
            v_gpu < v_off * 0.5,
            "GPU preview denoise should cut chroma noise variance in half: off={v_off:.1} gpu={v_gpu:.1}"
        );
        let mad = g_on
            .iter()
            .zip(&p_on.bgra)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / g_on.len() as f64;
        assert!(
            mad < 3.0,
            "GPU vs CPU denoised preview MAD too high: {mad:.2}"
        );
    }
}
