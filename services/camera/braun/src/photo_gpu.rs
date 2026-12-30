//! Vulkan compute still-photo ISP for braun.
//!
//! Runs the full computational photography pipeline on the shared `Gpu`
//! (lucky reference selection, per-tile alignment, noise-model robust HDR+
//! burst merge, Bayer BPC + 17x13 LSC, Hamilton-Adams edge-directed demosaic,
//! variance-stabilized a-trous bilateral denoising, halo-free guided-filter
//! local tone mapping, filmic tone LUT, noise-gated sharpening, rotation,
//! mirror, and zoom crop) using standard Vulkan 1.1 + SPIR-V 1.3 shaders.

#[path = "photo_shaders.rs"]
mod shaders;

use std::ffi::CString;
use std::time::{Duration, Instant};

use ash::vk;

use crate::camera::{Camera, Pipeline, SHADING_NODES, turned};
use crate::gpu::{DeviceBuffer, Gpu, MappedBuffer, compile_wgsl};
use crate::isp::{self, Rendering};
use crate::photo::{
    CLIP_TAPER, DevelopOptions, GUIDED_EPS, Group, LTM_HIST_MAX, LTM_HIST_MIN, LtmParams,
    MAX_SHIFT, NoiseProfile, TILE_CELLS, estimate_group_gain, fit, pick_ref_group,
    select_sharp_frame_order,
};

const UNIFORM_ALIGN: usize = 256;
const UNIFORM_ARENA_BYTES: usize = 256 * 1024;
const MAX_DESCRIPTOR_SETS: u32 = 128;

struct ComputeStage {
    dsl: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

impl ComputeStage {
    fn new(device: &ash::Device, wgsl: &str, storage_count: u32) -> Result<Self, String> {
        let spirv = compile_wgsl(wgsl)?;
        let mut bindings = Vec::with_capacity(storage_count as usize + 1);
        for b in 0..storage_count {
            bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            );
        }
        bindings.push(
            vk::DescriptorSetLayoutBinding::default()
                .binding(storage_count)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
        );
        let dsl_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: valid descriptor set layout info.
        let dsl = unsafe { device.create_descriptor_set_layout(&dsl_info, None) }
            .map_err(|err| format!("photo dsl: {err}"))?;

        let layouts = [dsl];
        let pl_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts);
        // SAFETY: valid pipeline layout info.
        let layout = match unsafe { device.create_pipeline_layout(&pl_info, None) } {
            Ok(l) => l,
            Err(err) => {
                unsafe { device.destroy_descriptor_set_layout(dsl, None) };
                return Err(format!("photo pipeline layout: {err}"));
            }
        };

        let sm_info = vk::ShaderModuleCreateInfo::default().code(&spirv);
        // SAFETY: spirv validated by naga.
        let module = match unsafe { device.create_shader_module(&sm_info, None) } {
            Ok(m) => m,
            Err(err) => {
                unsafe {
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_set_layout(dsl, None);
                }
                return Err(format!("photo shader module: {err}"));
            }
        };

        let entry = CString::new("main").unwrap();
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(&entry);
        let cp_info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(layout);
        // SAFETY: valid compute pipeline info.
        let res =
            unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None) };
        // SAFETY: module is no longer needed after pipeline creation.
        unsafe { device.destroy_shader_module(module, None) };
        let pipeline = match res {
            Ok(list) => list[0],
            Err((_, err)) => {
                unsafe {
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_set_layout(dsl, None);
                }
                return Err(format!("photo compute pipeline: {err}"));
            }
        };
        Ok(Self {
            dsl,
            layout,
            pipeline,
        })
    }

    fn destroy(&self, device: &ash::Device) {
        // SAFETY: stage belongs solely to PhotoPipelines and GPU is idle.
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.dsl, None);
        }
    }
}

/// All compiled Vulkan compute pipelines for still-photo development.
pub(crate) struct PhotoPipelines {
    unpack_guide: ComputeStage,
    downsample: ComputeStage,
    tile_align: ComputeStage,
    tile_median: ComputeStage,
    warp_frame: ComputeStage,
    group_accum: ComputeStage,
    norm_group: ComputeStage,
    hdr_merge: ComputeStage,
    finalize_hdr: ComputeStage,
    bpc_lsc: ComputeStage,
    demosaic_green: ComputeStage,
    demosaic_wb: ComputeStage,
    denoise: ComputeStage,
    ltm_ds_hist: ComputeStage,
    box_vec2: ComputeStage,
    guided_ab: ComputeStage,
    tonemap: ComputeStage,
    sharpen_orient: ComputeStage,
}

impl PhotoPipelines {
    pub(crate) fn new(device: &ash::Device) -> Result<Self, String> {
        let mut created: Vec<ComputeStage> = Vec::new();
        let specs: [(&str, u32); 18] = [
            (shaders::UNPACK_GUIDE_WGSL, 4),
            (shaders::DOWNSAMPLE_WGSL, 2),
            (shaders::TILE_ALIGN_WGSL, 5),
            (shaders::TILE_MEDIAN_WGSL, 2),
            (shaders::WARP_FRAME_WGSL, 5),
            (shaders::GROUP_ACCUM_WGSL, 5),
            (shaders::NORM_GROUP_WGSL, 2),
            (shaders::HDR_MERGE_WGSL, 4),
            (shaders::FINALIZE_HDR_WGSL, 3),
            (shaders::BPC_LSC_WGSL, 2),
            (shaders::DEMOSAIC_GREEN_WGSL, 2),
            (shaders::DEMOSAIC_WB_WGSL, 3),
            (shaders::DENOISE_WGSL, 2),
            (shaders::LTM_DS_HIST_WGSL, 3),
            (shaders::BOX_VEC2_WGSL, 2),
            (shaders::GUIDED_AB_WGSL, 2),
            (shaders::TONEMAP_WGSL, 5),
            (shaders::SHARPEN_ORIENT_WGSL, 2),
        ];
        for (wgsl, n_storage) in specs {
            match ComputeStage::new(device, wgsl, n_storage) {
                Ok(stage) => created.push(stage),
                Err(err) => {
                    for s in &created {
                        s.destroy(device);
                    }
                    return Err(err);
                }
            }
        }
        let mut it = created.into_iter();
        Ok(Self {
            unpack_guide: it.next().unwrap(),
            downsample: it.next().unwrap(),
            tile_align: it.next().unwrap(),
            tile_median: it.next().unwrap(),
            warp_frame: it.next().unwrap(),
            group_accum: it.next().unwrap(),
            norm_group: it.next().unwrap(),
            hdr_merge: it.next().unwrap(),
            finalize_hdr: it.next().unwrap(),
            bpc_lsc: it.next().unwrap(),
            demosaic_green: it.next().unwrap(),
            demosaic_wb: it.next().unwrap(),
            denoise: it.next().unwrap(),
            ltm_ds_hist: it.next().unwrap(),
            box_vec2: it.next().unwrap(),
            guided_ab: it.next().unwrap(),
            tonemap: it.next().unwrap(),
            sharpen_orient: it.next().unwrap(),
        })
    }

    pub(crate) fn destroy(&self, device: &ash::Device) {
        self.unpack_guide.destroy(device);
        self.downsample.destroy(device);
        self.tile_align.destroy(device);
        self.tile_median.destroy(device);
        self.warp_frame.destroy(device);
        self.group_accum.destroy(device);
        self.norm_group.destroy(device);
        self.hdr_merge.destroy(device);
        self.finalize_hdr.destroy(device);
        self.bpc_lsc.destroy(device);
        self.demosaic_green.destroy(device);
        self.demosaic_wb.destroy(device);
        self.denoise.destroy(device);
        self.ltm_ds_hist.destroy(device);
        self.box_vec2.destroy(device);
        self.guided_ab.destroy(device);
        self.tonemap.destroy(device);
        self.sharpen_orient.destroy(device);
    }
}

/// Host-visible uniform buffer sliced into 256-byte-aligned slots so multiple
/// dispatches in one command buffer each have immutable uniform parameters.
struct UniformArena {
    buf: MappedBuffer,
    offset: usize,
}

impl UniformArena {
    fn new(gpu: &Gpu) -> Result<Self, String> {
        let buf = MappedBuffer::create(
            &gpu.device,
            &gpu.memory_properties,
            UNIFORM_ARENA_BYTES as vk::DeviceSize,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
            true,
        )?;
        Ok(Self { buf, offset: 0 })
    }

    fn reset(&mut self) {
        self.offset = 0;
    }

    fn push<T: Copy>(&mut self, value: &T) -> Result<(vk::DeviceSize, vk::DeviceSize), String> {
        let size = size_of::<T>();
        let aligned = size.next_multiple_of(UNIFORM_ALIGN);
        if self.offset + aligned > self.buf.size as usize {
            return Err("photo uniform arena exhausted".into());
        }
        let off = self.offset;
        // SAFETY: offset + size <= buf.size and ptr is valid mapped memory.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (value as *const T).cast::<u8>(),
                self.buf.ptr.add(off),
                size,
            );
        }
        self.offset += aligned;
        Ok((off as vk::DeviceSize, size as vk::DeviceSize))
    }

    fn flush(&self, device: &ash::Device) -> Result<(), String> {
        self.buf.flush(device)
    }

    fn destroy(self, device: &ash::Device) {
        self.buf.destroy(device);
    }
}

/// Lightweight per-shot command/descriptor execution helper with clean RAII
/// teardown so error exits never leak Vulkan handles.
struct ShotRunner<'a> {
    gpu: &'a Gpu,
    cmd_pool: vk::CommandPool,
    cb: vk::CommandBuffer,
    desc_pool: vk::DescriptorPool,
    fence: vk::Fence,
    uniforms: Option<UniformArena>,
}

impl<'a> ShotRunner<'a> {
    fn new(gpu: &'a Gpu) -> Result<Self, String> {
        let cp_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(gpu.queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: valid command pool create info.
        let cmd_pool = unsafe { gpu.device.create_command_pool(&cp_info, None) }
            .map_err(|err| format!("photo cmd pool: {err}"))?;

        let cb_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: valid allocate info.
        let cb = match unsafe { gpu.device.allocate_command_buffers(&cb_info) } {
            Ok(cbs) => cbs[0],
            Err(err) => {
                unsafe { gpu.device.destroy_command_pool(cmd_pool, None) };
                return Err(format!("photo cmd buf: {err}"));
            }
        };

        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(MAX_DESCRIPTOR_SETS * 6),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(MAX_DESCRIPTOR_SETS),
        ];
        let dp_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(MAX_DESCRIPTOR_SETS)
            .pool_sizes(&pool_sizes);
        // SAFETY: valid descriptor pool create info.
        let desc_pool = match unsafe { gpu.device.create_descriptor_pool(&dp_info, None) } {
            Ok(p) => p,
            Err(err) => {
                unsafe { gpu.device.destroy_command_pool(cmd_pool, None) };
                return Err(format!("photo desc pool: {err}"));
            }
        };

        let f_info = vk::FenceCreateInfo::default();
        // SAFETY: valid fence create info.
        let fence = match unsafe { gpu.device.create_fence(&f_info, None) } {
            Ok(f) => f,
            Err(err) => {
                unsafe {
                    gpu.device.destroy_descriptor_pool(desc_pool, None);
                    gpu.device.destroy_command_pool(cmd_pool, None);
                }
                return Err(format!("photo fence: {err}"));
            }
        };

        let uniforms = match UniformArena::new(gpu) {
            Ok(u) => u,
            Err(err) => {
                unsafe {
                    gpu.device.destroy_fence(fence, None);
                    gpu.device.destroy_descriptor_pool(desc_pool, None);
                    gpu.device.destroy_command_pool(cmd_pool, None);
                }
                return Err(err);
            }
        };

        Ok(Self {
            gpu,
            cmd_pool,
            cb,
            desc_pool,
            fence,
            uniforms: Some(uniforms),
        })
    }

    fn begin(&mut self) -> Result<(), String> {
        self.uniforms.as_mut().unwrap().reset();
        // SAFETY: previous batch fence was waited before calling begin().
        unsafe {
            self.gpu
                .device
                .reset_descriptor_pool(self.desc_pool, vk::DescriptorPoolResetFlags::empty())
                .map_err(|err| format!("reset desc pool: {err}"))?;
            self.gpu
                .device
                .reset_command_buffer(self.cb, vk::CommandBufferResetFlags::empty())
                .map_err(|err| format!("reset cb: {err}"))?;
            let info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            self.gpu
                .device
                .begin_command_buffer(self.cb, &info)
                .map_err(|err| format!("begin cb: {err}"))?;
            let pre = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE)
                .dst_access_mask(
                    vk::AccessFlags::SHADER_READ
                        | vk::AccessFlags::SHADER_WRITE
                        | vk::AccessFlags::TRANSFER_READ
                        | vk::AccessFlags::TRANSFER_WRITE,
                )];
            self.gpu.device.cmd_pipeline_barrier(
                self.cb,
                vk::PipelineStageFlags::HOST,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &pre,
                &[],
                &[],
            );
        }
        Ok(())
    }

    fn barrier(&self) {
        let b = [vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(
                vk::AccessFlags::SHADER_READ
                    | vk::AccessFlags::SHADER_WRITE
                    | vk::AccessFlags::TRANSFER_READ
                    | vk::AccessFlags::TRANSFER_WRITE,
            )];
        // SAFETY: cb is currently recording.
        unsafe {
            self.gpu.device.cmd_pipeline_barrier(
                self.cb,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &b,
                &[],
                &[],
            );
        }
    }

    fn fill_zero(&self, buffer: vk::Buffer, size: vk::DeviceSize) {
        // SAFETY: cb is recording and size is a multiple of 4.
        unsafe {
            self.gpu
                .device
                .cmd_fill_buffer(self.cb, buffer, 0, size & !3, 0);
        }
    }

    fn copy(&self, src: vk::Buffer, dst: vk::Buffer, size: vk::DeviceSize) {
        let region = [vk::BufferCopy::default().size(size)];
        // SAFETY: cb is recording and buffers hold at least size bytes.
        unsafe {
            self.gpu.device.cmd_copy_buffer(self.cb, src, dst, &region);
        }
    }

    fn dispatch<T: Copy>(
        &mut self,
        stage: &ComputeStage,
        storage_bufs: &[(vk::Buffer, vk::DeviceSize)],
        uniform: &T,
        groups_x: u32,
        groups_y: u32,
    ) -> Result<(), String> {
        let (u_off, u_size) = self.uniforms.as_mut().unwrap().push(uniform)?;
        let u_buf = self.uniforms.as_ref().unwrap().buf.buffer;
        let layouts = [stage.dsl];
        let alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.desc_pool)
            .set_layouts(&layouts);
        // SAFETY: desc_pool is live and sized for MAX_DESCRIPTOR_SETS.
        let set = unsafe { self.gpu.device.allocate_descriptor_sets(&alloc) }
            .map_err(|err| format!("alloc desc set: {err}"))?[0];

        let mut infos = Vec::with_capacity(storage_bufs.len() + 1);
        for &(buf, sz) in storage_bufs {
            infos.push(vk::DescriptorBufferInfo::default().buffer(buf).range(sz));
        }
        infos.push(
            vk::DescriptorBufferInfo::default()
                .buffer(u_buf)
                .offset(u_off)
                .range(u_size),
        );
        let mut writes = Vec::with_capacity(infos.len());
        for (i, info) in infos.iter().enumerate() {
            let ty = if i < storage_bufs.len() {
                vk::DescriptorType::STORAGE_BUFFER
            } else {
                vk::DescriptorType::UNIFORM_BUFFER
            };
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(i as u32)
                    .descriptor_type(ty)
                    .buffer_info(std::slice::from_ref(info)),
            );
        }
        // SAFETY: writes point to live buffers and set.
        unsafe {
            self.gpu.device.update_descriptor_sets(&writes, &[]);
            self.gpu.device.cmd_bind_pipeline(
                self.cb,
                vk::PipelineBindPoint::COMPUTE,
                stage.pipeline,
            );
            self.gpu.device.cmd_bind_descriptor_sets(
                self.cb,
                vk::PipelineBindPoint::COMPUTE,
                stage.layout,
                0,
                &[set],
                &[],
            );
            self.gpu.device.cmd_dispatch(self.cb, groups_x, groups_y, 1);
        }
        Ok(())
    }

    fn submit_and_wait(&mut self) -> Result<(), String> {
        self.uniforms.as_ref().unwrap().flush(&self.gpu.device)?;
        // SAFETY: cb is recording; wait for completion before returning.
        unsafe {
            let post = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)];
            self.gpu.device.cmd_pipeline_barrier(
                self.cb,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &post,
                &[],
                &[],
            );
            self.gpu
                .device
                .end_command_buffer(self.cb)
                .map_err(|err| format!("end cb: {err}"))?;
            self.gpu
                .device
                .reset_fences(&[self.fence])
                .map_err(|err| format!("reset fence: {err}"))?;
            let cbs = [self.cb];
            let submits = [vk::SubmitInfo::default().command_buffers(&cbs)];
            let queue = self
                .gpu
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.gpu
                .device
                .queue_submit(*queue, &submits, self.fence)
                .map_err(|err| format!("photo queue submit: {err}"))?;
            drop(queue);
            self.gpu
                .device
                .wait_for_fences(&[self.fence], true, 15_000_000_000)
                .map_err(|err| format!("photo wait fence: {err}"))?;
        }
        Ok(())
    }
}

impl Drop for ShotRunner<'_> {
    fn drop(&mut self) {
        if let Some(u) = self.uniforms.take() {
            u.destroy(&self.gpu.device);
        }
        // SAFETY: all submissions waited on fence before dropping.
        unsafe {
            self.gpu.device.destroy_fence(self.fence, None);
            self.gpu
                .device
                .destroy_descriptor_pool(self.desc_pool, None);
            self.gpu.device.destroy_command_pool(self.cmd_pool, None);
        }
    }
}

/// RAII wrapper for a `DeviceBuffer` tied to `&ash::Device`.
struct ScopedDevBuf<'a> {
    device: &'a ash::Device,
    buf: Option<DeviceBuffer>,
}

impl<'a> ScopedDevBuf<'a> {
    fn new(gpu: &'a Gpu, size: usize) -> Result<Self, String> {
        let sz = (size.max(4) + 3) & !3;
        let buf = DeviceBuffer::create(
            &gpu.device,
            &gpu.memory_properties,
            sz as vk::DeviceSize,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        Ok(Self {
            device: &gpu.device,
            buf: Some(buf),
        })
    }

    fn pair(&self) -> (vk::Buffer, vk::DeviceSize) {
        let b = self.buf.as_ref().unwrap();
        (b.buffer, b.size)
    }

    fn buffer(&self) -> vk::Buffer {
        self.buf.as_ref().unwrap().buffer
    }

    fn size(&self) -> vk::DeviceSize {
        self.buf.as_ref().unwrap().size
    }
}

impl Drop for ScopedDevBuf<'_> {
    fn drop(&mut self) {
        if let Some(b) = self.buf.take() {
            b.destroy(self.device);
        }
    }
}

/// RAII wrapper for a `MappedBuffer` tied to `&ash::Device`.
struct ScopedMapBuf<'a> {
    device: &'a ash::Device,
    buf: Option<MappedBuffer>,
}

impl<'a> ScopedMapBuf<'a> {
    fn new(
        gpu: &'a Gpu,
        size: usize,
        usage: vk::BufferUsageFlags,
        prefer_cached: bool,
    ) -> Result<Self, String> {
        let sz = (size.max(4) + 3) & !3;
        let buf = MappedBuffer::create(
            &gpu.device,
            &gpu.memory_properties,
            sz as vk::DeviceSize,
            usage,
            prefer_cached,
        )?;
        Ok(Self {
            device: &gpu.device,
            buf: Some(buf),
        })
    }

    fn raw(&self) -> &MappedBuffer {
        self.buf.as_ref().unwrap()
    }

    fn pair(&self) -> (vk::Buffer, vk::DeviceSize) {
        let b = self.buf.as_ref().unwrap();
        (b.buffer, b.size)
    }
}

impl Drop for ScopedMapBuf<'_> {
    fn drop(&mut self) {
        if let Some(b) = self.buf.take() {
            b.destroy(self.device);
        }
    }
}

// --- Uniform structs (std140-aligned, matching WGSL layouts exactly) ---

#[repr(C)]
#[derive(Clone, Copy)]
struct UnpackUniform {
    dims: [u32; 4],
    cell_dx: [u32; 4],
    cell_dy: [u32; 4],
    levels: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DownsampleUniform {
    dims: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TileAlignUniform {
    dims: [u32; 4],
    grid: [i32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TileMedianUniform {
    dims: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WarpUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GroupAccumUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NormGroupUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HdrMergeUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
    cfg2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FinalizeHdrUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BpcLscUniform {
    dims0: [u32; 4],
    dims1: [u32; 4],
    cfg: [f32; 4],
    shading: [[f32; 4]; SHADING_NODES],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DemosaicGreenUniform {
    dims0: [u32; 4],
    dims1: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DemosaicWbUniform {
    dims0: [u32; 4],
    dims1: [u32; 4],
    wb: [f32; 4],
    sat: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DenoiseUniform {
    dims: [u32; 4],
    cfg0: [f32; 4],
    cfg1: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LtmDsUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BoxVec2Uniform {
    dims: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GuidedAbUniform {
    dims: [u32; 4],
    cfg: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TonemapUniform {
    dims: [u32; 4],
    flags: [u32; 4],
    ltm: [f32; 4],
    ltm2: [f32; 4],
    ccm0: [f32; 4],
    ccm1: [f32; 4],
    ccm2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SharpenOrientUniform {
    dims0: [u32; 4],
    crop: [u32; 4],
    orient: [u32; 4],
    sharp: [f32; 4],
}

/// Fast CPU sharpness score sampled directly from raw Bayer bytes (~0.15 ms per
/// 12 MP frame) using the same log-radiance green metric as the CPU ISP,
/// avoiding redundant GPU uploads during lucky frame selection.
fn fast_raw_sharpness(data: &[u8], stride: usize, camera: &Camera, exposure: f32) -> f32 {
    let cells_x = camera.width as usize / 2;
    let cells_y = camera.height as usize / 2;
    if cells_x < 8 || cells_y < 8 {
        return 0.0;
    }
    let cell = camera.bayer.cell();
    let (g1x, g1y) = cell[1];
    let (g2x, g2y) = cell[2];
    let inv = 1e4 / exposure.max(1e-6);
    let log_green_at = |cx: usize, cy: usize| -> f32 {
        let r1 = &data[(2 * cy + g1y) * stride..][..stride];
        let r2 = &data[(2 * cy + g2y) * stride..][..stride];
        let g = (0.5 * (camera.sample(r1, 2 * cx + g1x) + camera.sample(r2, 2 * cx + g2x))
            - camera.black)
            .max(0.0);
        (1.0 + g * inv).ln()
    };
    let x0 = cells_x / 5;
    let x1 = cells_x - x0 - 1;
    let y0 = cells_y / 5;
    let y1 = cells_y - y0 - 1;
    let step = (cells_x / 256).max(1);
    let mut sum = 0.0f64;
    let mut cnt = 0u64;
    for y in (y0..y1).step_by(step) {
        for x in (x0..x1).step_by(step) {
            let c = log_green_at(x, y);
            let dx = (log_green_at(x + 1, y) - c).abs();
            let dy = (log_green_at(x, y + 1) - c).abs();
            sum += (dx + dy) as f64;
            cnt += 1;
        }
    }
    if cnt == 0 {
        0.0
    } else {
        (sum / cnt as f64) as f32
    }
}

fn sharp_raw_frame_order(
    frames: &[Vec<u8>],
    stride: usize,
    camera: &Camera,
    exposure: f32,
) -> Vec<usize> {
    if frames.len() <= 1 {
        return (0..frames.len()).collect();
    }
    let scores: Vec<f32> = frames
        .iter()
        .map(|f| fast_raw_sharpness(f, stride, camera, exposure))
        .collect();
    select_sharp_frame_order(&scores)
}

/// Normalized cross-correlation unlikeness on a small pyramid plane.
fn pyr_unlikeness(
    a: &[f32],
    b: &[f32],
    w: usize,
    h: usize,
    dx: i32,
    dy: i32,
    margin: usize,
) -> f32 {
    let step = (w / 128).max(1);
    let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut n) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for y in (margin..h - margin).step_by(step) {
        let by = (y as i32 + dy) as usize;
        let ra = y * w;
        let rb = by * w;
        for x in (margin..w - margin).step_by(step) {
            let bx = (x as i32 + dx) as usize;
            let va = a[ra + x] as f64;
            let vb = b[rb + bx] as f64;
            sa += va;
            sb += vb;
            saa += va * va;
            sbb += vb * vb;
            sab += va * vb;
            n += 1.0;
        }
    }
    let cov = sab - sa * sb / n;
    let spread = ((saa - sa * sa / n) * (sbb - sb * sb / n)).sqrt();
    if spread <= 0.0 {
        return 1.0;
    }
    (1.0 - cov / spread) as f32
}

/// Coarse-to-fine global shift search on tiny level-2/3/4 pyramids (~0.2 ms),
/// returning `(shift_in_pyr0_cells, post_alignment_unlikeness)`.
fn global_shift_from_pyr2(
    ref_p2: &[f32],
    cur_p2: &[f32],
    w2: usize,
    h2: usize,
) -> ((i32, i32), f32) {
    let max2 = (MAX_SHIFT >> 2) as usize;
    if w2 <= 2 * (max2 + 2) || h2 <= 2 * (max2 + 2) {
        return ((0, 0), 0.0);
    }
    let downsample_cpu = |src: &[f32], sw: usize, sh: usize| -> (Vec<f32>, usize, usize) {
        let dw = (sw / 2).max(1);
        let dh = (sh / 2).max(1);
        let mut out = vec![0.0f32; dw * dh];
        for y in 0..dh {
            let y0 = (2 * y).min(sh - 1);
            let y1 = (2 * y + 1).min(sh - 1);
            for x in 0..dw {
                let x0 = (2 * x).min(sw - 1);
                let x1 = (2 * x + 1).min(sw - 1);
                out[y * dw + x] = 0.25
                    * (src[y0 * sw + x0]
                        + src[y0 * sw + x1]
                        + src[y1 * sw + x0]
                        + src[y1 * sw + x1]);
            }
        }
        (out, dw, dh)
    };
    let (r3, w3, h3) = downsample_cpu(ref_p2, w2, h2);
    let (c3, _, _) = downsample_cpu(cur_p2, w2, h2);
    let (r4, w4, h4) = downsample_cpu(&r3, w3, h3);
    let (c4, _, _) = downsample_cpu(&c3, w3, h3);

    let levels = [
        (r4.as_slice(), c4.as_slice(), w4, h4, MAX_SHIFT >> 4),
        (r3.as_slice(), c3.as_slice(), w3, h3, MAX_SHIFT >> 3),
        (ref_p2, cur_p2, w2, h2, MAX_SHIFT >> 2),
    ];
    let (mut dx, mut dy) = (0i32, 0i32);
    for (idx, &(a, b, w, h, max_s)) in levels.iter().enumerate() {
        dx *= 2;
        dy *= 2;
        let rad = if idx == 0 { max_s } else { 1 };
        let margin = max_s as usize + 2;
        if w <= 2 * margin || h <= 2 * margin {
            continue;
        }
        let mut best = (f32::MAX, dx, dy);
        for oy in -rad..=rad {
            for ox in -rad..=rad {
                let cx = dx + ox;
                let cy = dy + oy;
                if cx.unsigned_abs() as usize >= margin || cy.unsigned_abs() as usize >= margin {
                    continue;
                }
                let s = pyr_unlikeness(a, b, w, h, cx, cy, margin);
                if s < best.0 {
                    best = (s, cx, cy);
                }
            }
        }
        dx = best.1;
        dy = best.2;
    }
    let margin = max2 + 2;
    let still = pyr_unlikeness(ref_p2, cur_p2, w2, h2, 0, 0, margin);
    if dx == 0 && dy == 0 {
        return ((0, 0), still);
    }
    let shifted = pyr_unlikeness(ref_p2, cur_p2, w2, h2, dx, dy, margin);
    if shifted < still * 0.9 {
        ((dx * 4, dy * 4), shifted)
    } else {
        ((0, 0), still)
    }
}

/// Runs the full still-photo ISP on Vulkan compute and returns upright,
/// cropped/fitted RGB8 pixels plus `(width, height, isp_elapsed)`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn develop_to_rgb_gpu(
    gpu: &Gpu,
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    options: &DevelopOptions,
) -> Result<(Vec<u8>, usize, usize, Duration), String> {
    develop_to_rgb_gpu_prepass(
        gpu, groups, camera, stride, base, digital, zoom, size, rendering, options, false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn develop_to_rgb_gpu_prepass(
    gpu: &Gpu,
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    options: &DevelopOptions,
    npu_prepass: bool,
) -> Result<(Vec<u8>, usize, usize, Duration), String> {
    let total_frames: usize = groups.iter().map(|g| g.frames.len()).sum();
    if groups.is_empty() || total_frames == 0 {
        return Err("no frames to develop".into());
    }
    let pipes = gpu.photo_pipelines()?;
    let started = Instant::now();
    let profile = std::env::var_os("BRAUN_PROFILE").is_some();
    let mut t_sharp = Duration::ZERO;
    let mut t_unpack = Duration::ZERO;
    let mut t_align_merge = Duration::ZERO;
    let mut t_alloc_merge = Duration::ZERO;

    let width = camera.width as usize;
    let height = camera.height as usize;
    let cells_x = width / 2;
    let cells_y = height / 2;
    let cell = camera.bayer.cell();
    let is_mtk = u32::from(matches!(camera.pipeline, Pipeline::MtkSeninf { .. }));
    let non_empty_groups = groups.iter().filter(|g| !g.frames.is_empty()).count();
    let multi_exposure = non_empty_groups > 1;
    let single_frame = groups.len() == 1 && groups[0].frames.len() == 1;

    let mut runner = ShotRunner::new(gpu)?;

    // Persistent across merge -> post-merge:
    //   hdr_num: full-res f32 Bayer radiance (width * height)
    //   hdr_state: per-cell vec4<f32> (cells_x * cells_y)
    let bayer_bytes = width * height * size_of::<f32>();
    let cell_f32_bytes = cells_x * cells_y * size_of::<f32>();
    let cell_v4_bytes = cells_x * cells_y * size_of::<[f32; 4]>();
    let max_raw = groups
        .iter()
        .flat_map(|g| g.frames.iter())
        .map(Vec::len)
        .max()
        .unwrap_or(4);

    let hdr_num = ScopedDevBuf::new(gpu, bayer_bytes)?;
    let hdr_state = ScopedDevBuf::new(gpu, cell_v4_bytes)?;
    let peak_single = ScopedDevBuf::new(gpu, cell_f32_bytes)?;

    let effective_frames: f32;
    let shortest_exp_for_sat: f32;

    if single_frame {
        let raw_upload =
            ScopedMapBuf::new(gpu, max_raw, vk::BufferUsageFlags::STORAGE_BUFFER, false)?;
        let frame = &groups[0].frames[0];
        // SAFETY: raw_upload is sized to at least max_raw bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(frame.as_ptr(), raw_upload.raw().ptr, frame.len());
        }
        raw_upload.raw().flush(&gpu.device)?;

        let pyr0_tmp = ScopedDevBuf::new(gpu, cell_f32_bytes)?;
        let exp = groups[0].exposure.max(1e-6);
        effective_frames = 1.0;
        shortest_exp_for_sat = exp;

        let unpack_u = UnpackUniform {
            dims: [width as u32, height as u32, stride as u32, is_mtk],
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
            levels: [camera.black, 1e4 / exp, camera.clip, 0.0],
        };
        let fin_u = FinalizeHdrUniform {
            dims: [width as u32, height as u32, 1, 0],
            cfg: [
                (camera.clip - camera.black) / exp,
                1.0 / exp,
                camera.clip,
                CLIP_TAPER,
            ],
        };

        runner.begin()?;
        runner.dispatch(
            &pipes.unpack_guide,
            &[
                raw_upload.pair(),
                hdr_num.pair(),
                pyr0_tmp.pair(),
                peak_single.pair(),
            ],
            &unpack_u,
            (cells_x as u32).div_ceil(16),
            (cells_y as u32).div_ceil(16),
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.finalize_hdr,
            &[hdr_num.pair(), hdr_state.pair(), peak_single.pair()],
            &fin_u,
            (cells_x as u32).div_ceil(16),
            (cells_y as u32).div_ceil(16),
        )?;
        runner.submit_and_wait()?;
    } else {
        // Multi-frame HDR+ alignment and noise-model robust merge on GPU.
        let w1 = (cells_x / 2).max(1);
        let h1 = (cells_y / 2).max(1);
        let w2 = (w1 / 2).max(1);
        let h2 = (h1 / 2).max(1);
        let tiles_x = cells_x.div_ceil(TILE_CELLS).max(1);
        let tiles_y = cells_y.div_ceil(TILE_CELLS).max(1);

        let t0 = Instant::now();
        let raw_upload =
            ScopedMapBuf::new(gpu, max_raw, vk::BufferUsageFlags::STORAGE_BUFFER, false)?;
        let cur_bayer = ScopedDevBuf::new(gpu, bayer_bytes)?;
        let warped_bayer = ScopedDevBuf::new(gpu, bayer_bytes)?;
        let anchor_bayer = ScopedDevBuf::new(gpu, bayer_bytes)?;
        let group_accum = ScopedDevBuf::new(gpu, bayer_bytes)?;

        let cur_pyr0 = ScopedDevBuf::new(gpu, cell_f32_bytes)?;
        let cur_pyr1 = ScopedDevBuf::new(gpu, w1 * h1 * size_of::<f32>())?;
        let cur_pyr2 = ScopedDevBuf::new(gpu, w2 * h2 * size_of::<f32>())?;
        let ref_pyr0 = ScopedDevBuf::new(gpu, cell_f32_bytes)?;
        let ref_pyr1 = ScopedDevBuf::new(gpu, w1 * h1 * size_of::<f32>())?;
        let pyr2_readback = ScopedMapBuf::new(
            gpu,
            w2 * h2 * size_of::<f32>(),
            vk::BufferUsageFlags::TRANSFER_DST,
            true,
        )?;

        let warped_cw = ScopedDevBuf::new(gpu, cell_f32_bytes)?;
        let group_state = ScopedDevBuf::new(gpu, cell_v4_bytes)?;
        let tile_shifts = ScopedDevBuf::new(gpu, tiles_x * tiles_y * size_of::<[f32; 2]>())?;
        let tile_shifts_smooth = ScopedDevBuf::new(gpu, tiles_x * tiles_y * size_of::<[f32; 2]>())?;
        t_alloc_merge = t0.elapsed();

        let ref_group_idx = pick_ref_group(groups, base);
        let shortest_exp = groups
            .iter()
            .filter(|g| !g.frames.is_empty())
            .map(|g| g.exposure)
            .fold(f32::MAX, f32::min);
        shortest_exp_for_sat = shortest_exp.max(1e-6);

        let ref_group = &groups[ref_group_idx];
        let ref_exp = ref_group.exposure.max(1e-6);
        let ref_clip_guide = (1.0 + (camera.clip - camera.black) * 0.90 * (1e4 / ref_exp)).ln();
        let ref_gain = estimate_group_gain(ref_exp, base, options.sensor_gain);

        // Order groups: reference group first, then remaining non-empty groups
        // in descending exposure order (Long -> Mid -> Short) for smooth
        // cascaded HDR ghost checking.
        let mut order: Vec<usize> = Vec::with_capacity(groups.len());
        order.push(ref_group_idx);
        let mut others: Vec<usize> = (0..groups.len())
            .filter(|&i| i != ref_group_idx && !groups[i].frames.is_empty())
            .collect();
        others.sort_by(|&a, &b| groups[b].exposure.total_cmp(&groups[a].exposure));
        order.extend(others);
        let num_active_groups = order.len();
        let mut ref_p2_cpu = Vec::new();

        for (order_pos, g_idx) in order.into_iter().enumerate() {
            let group = &groups[g_idx];
            if group.frames.is_empty() {
                continue;
            }
            let is_ref_group = g_idx == ref_group_idx;
            let is_last_group = order_pos + 1 == num_active_groups;
            let g_exp = group.exposure.max(1e-6);
            let g_gain = estimate_group_gain(g_exp, base, options.sensor_gain);
            let is_short = (group.exposure - shortest_exp).abs() < 1e-3;

            let ts = Instant::now();
            let frame_order = sharp_raw_frame_order(&group.frames, stride, camera, g_exp);
            t_sharp += ts.elapsed();
            let mut merged_frames = 0usize;

            for (pos, f_idx) in frame_order.into_iter().enumerate() {
                let is_anchor = pos == 0;
                let is_identity = is_ref_group && is_anchor;

                let tu = Instant::now();
                let frame = &group.frames[f_idx];
                // SAFETY: raw_upload holds at least max_raw >= frame.len() bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        frame.as_ptr(),
                        raw_upload.raw().ptr,
                        frame.len(),
                    );
                }
                raw_upload.raw().flush(&gpu.device)?;

                let unpack_u = UnpackUniform {
                    dims: [width as u32, height as u32, stride as u32, is_mtk],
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
                    levels: [camera.black, 1e4 / g_exp, camera.clip, 0.0],
                };
                let ds1_u = DownsampleUniform {
                    dims: [cells_x as u32, cells_y as u32, w1 as u32, h1 as u32],
                };
                let ds2_u = DownsampleUniform {
                    dims: [w1 as u32, h1 as u32, w2 as u32, h2 as u32],
                };

                let (dst_p0, dst_p1) = if is_identity {
                    (&ref_pyr0, &ref_pyr1)
                } else {
                    (&cur_pyr0, &cur_pyr1)
                };

                runner.begin()?;
                if is_identity {
                    runner.fill_zero(hdr_num.buffer(), hdr_num.size());
                    runner.fill_zero(hdr_state.buffer(), hdr_state.size());
                }
                runner.dispatch(
                    &pipes.unpack_guide,
                    &[
                        raw_upload.pair(),
                        cur_bayer.pair(),
                        dst_p0.pair(),
                        peak_single.pair(),
                    ],
                    &unpack_u,
                    (cells_x as u32).div_ceil(16),
                    (cells_y as u32).div_ceil(16),
                )?;
                runner.barrier();
                runner.dispatch(
                    &pipes.downsample,
                    &[dst_p0.pair(), dst_p1.pair()],
                    &ds1_u,
                    (w1 as u32).div_ceil(16),
                    (h1 as u32).div_ceil(16),
                )?;
                runner.barrier();
                runner.dispatch(
                    &pipes.downsample,
                    &[dst_p1.pair(), cur_pyr2.pair()],
                    &ds2_u,
                    (w2 as u32).div_ceil(16),
                    (h2 as u32).div_ceil(16),
                )?;
                runner.barrier();
                runner.copy(
                    cur_pyr2.buffer(),
                    pyr2_readback.raw().buffer,
                    cur_pyr2.size(),
                );

                if is_identity {
                    let warp_u = WarpUniform {
                        dims: [width as u32, height as u32, tiles_x as u32, tiles_y as u32],
                        cfg: [camera.clip, CLIP_TAPER, 1.0, 0.0],
                    };
                    runner.dispatch(
                        &pipes.warp_frame,
                        &[
                            cur_bayer.pair(),
                            peak_single.pair(),
                            tile_shifts.pair(),
                            warped_bayer.pair(),
                            warped_cw.pair(),
                        ],
                        &warp_u,
                        (cells_x as u32).div_ceil(16),
                        (cells_y as u32).div_ceil(16),
                    )?;
                    runner.barrier();
                    runner.copy(
                        warped_bayer.buffer(),
                        anchor_bayer.buffer(),
                        bayer_bytes as vk::DeviceSize,
                    );
                    runner.barrier();
                    let acc_u = GroupAccumUniform {
                        dims: [width as u32, height as u32, 1, 0],
                        cfg: [g_gain, 0.0, 0.0, 0.0],
                    };
                    runner.dispatch(
                        &pipes.group_accum,
                        &[
                            warped_bayer.pair(),
                            warped_cw.pair(),
                            anchor_bayer.pair(),
                            group_accum.pair(),
                            group_state.pair(),
                        ],
                        &acc_u,
                        (cells_x as u32).div_ceil(16),
                        (cells_y as u32).div_ceil(16),
                    )?;
                    runner.submit_and_wait()?;
                    pyr2_readback.raw().invalidate(&gpu.device)?;
                    // SAFETY: pyr2_readback holds w2 * h2 f32s.
                    let slice = unsafe {
                        std::slice::from_raw_parts(pyr2_readback.raw().ptr.cast::<f32>(), w2 * h2)
                    };
                    ref_p2_cpu = slice.to_vec();
                    merged_frames += 1;
                    t_unpack += tu.elapsed();
                    continue;
                }

                runner.submit_and_wait()?;
                pyr2_readback.raw().invalidate(&gpu.device)?;
                // SAFETY: pyr2_readback holds w2 * h2 f32s.
                let p2 = unsafe {
                    std::slice::from_raw_parts(pyr2_readback.raw().ptr.cast::<f32>(), w2 * h2)
                };
                let ((gdx, gdy), score) = global_shift_from_pyr2(&ref_p2_cpu, p2, w2, h2);
                t_unpack += tu.elapsed();

                // Drop non-anchor frames that shook past alignment range.
                if !is_anchor && score > 0.42 {
                    continue;
                }
                merged_frames += 1;

                let tm = Instant::now();
                runner.begin()?;
                let align_u = TileAlignUniform {
                    dims: [cells_x as u32, cells_y as u32, w1 as u32, h1 as u32],
                    grid: [tiles_x as i32, tiles_y as i32, gdx, gdy],
                    cfg: [ref_clip_guide, 0.0, 0.0, 0.0],
                };
                runner.dispatch(
                    &pipes.tile_align,
                    &[
                        ref_pyr0.pair(),
                        cur_pyr0.pair(),
                        ref_pyr1.pair(),
                        cur_pyr1.pair(),
                        tile_shifts.pair(),
                    ],
                    &align_u,
                    tiles_x as u32,
                    tiles_y as u32,
                )?;
                runner.barrier();
                let med_u = TileMedianUniform {
                    dims: [tiles_x as u32, tiles_y as u32, 0, 0],
                };
                runner.dispatch(
                    &pipes.tile_median,
                    &[tile_shifts.pair(), tile_shifts_smooth.pair()],
                    &med_u,
                    (tiles_x as u32).div_ceil(8),
                    (tiles_y as u32).div_ceil(8),
                )?;
                runner.barrier();

                let warp_u = WarpUniform {
                    dims: [width as u32, height as u32, tiles_x as u32, tiles_y as u32],
                    cfg: [camera.clip, CLIP_TAPER, 0.0, 0.0],
                };
                runner.dispatch(
                    &pipes.warp_frame,
                    &[
                        cur_bayer.pair(),
                        peak_single.pair(),
                        tile_shifts_smooth.pair(),
                        warped_bayer.pair(),
                        warped_cw.pair(),
                    ],
                    &warp_u,
                    (cells_x as u32).div_ceil(16),
                    (cells_y as u32).div_ceil(16),
                )?;
                runner.barrier();

                if is_anchor {
                    runner.copy(
                        warped_bayer.buffer(),
                        anchor_bayer.buffer(),
                        bayer_bytes as vk::DeviceSize,
                    );
                    runner.barrier();
                }

                let acc_u = GroupAccumUniform {
                    dims: [width as u32, height as u32, u32::from(is_anchor), 0],
                    cfg: [g_gain, 0.0, 0.0, 0.0],
                };
                runner.dispatch(
                    &pipes.group_accum,
                    &[
                        warped_bayer.pair(),
                        warped_cw.pair(),
                        anchor_bayer.pair(),
                        group_accum.pair(),
                        group_state.pair(),
                    ],
                    &acc_u,
                    (cells_x as u32).div_ceil(16),
                    (cells_y as u32).div_ceil(16),
                )?;
                runner.submit_and_wait()?;
                t_align_merge += tm.elapsed();
            }

            // Normalize this group by its actual merged frame count and merge
            // into HDR radiance accumulators (+ finalize after last group).
            let tm = Instant::now();
            let merged = merged_frames.max(1) as f32;
            let norm_u = NormGroupUniform {
                dims: [width as u32, height as u32, 0, 0],
                cfg: [1.0 / merged, merged, 0.0, 0.0],
            };
            let clip_rad_ref = (camera.clip - camera.black - 0.5 * CLIP_TAPER).max(1.0) / ref_exp;
            let g_clip_level = (camera.clip - camera.black) / g_exp;
            let hdr_u = HdrMergeUniform {
                dims: [
                    width as u32,
                    height as u32,
                    u32::from(is_ref_group),
                    u32::from(is_short),
                ],
                cfg: [g_exp, ref_exp, g_gain, ref_gain],
                cfg2: [clip_rad_ref, g_clip_level, 0.0, 0.0],
            };
            runner.begin()?;
            runner.dispatch(
                &pipes.norm_group,
                &[group_accum.pair(), group_state.pair()],
                &norm_u,
                (cells_x as u32).div_ceil(16),
                (cells_y as u32).div_ceil(16),
            )?;
            runner.barrier();
            runner.dispatch(
                &pipes.hdr_merge,
                &[
                    group_accum.pair(),
                    group_state.pair(),
                    hdr_num.pair(),
                    hdr_state.pair(),
                ],
                &hdr_u,
                (cells_x as u32).div_ceil(16),
                (cells_y as u32).div_ceil(16),
            )?;
            if is_last_group {
                let fin_u = FinalizeHdrUniform {
                    dims: [width as u32, height as u32, 0, 0],
                    cfg: [0.0, ref_exp, 0.0, 0.0],
                };
                runner.barrier();
                runner.dispatch(
                    &pipes.finalize_hdr,
                    &[hdr_num.pair(), hdr_state.pair(), peak_single.pair()],
                    &fin_u,
                    (cells_x as u32).div_ceil(16),
                    (cells_y as u32).div_ceil(16),
                )?;
            }
            runner.submit_and_wait()?;
            t_align_merge += tm.elapsed();
        }

        let eff: f32 = groups
            .iter()
            .map(|g| g.frames.len() as f32 * (g.exposure / base.max(1.0)).clamp(0.1, 3.0))
            .sum();
        effective_frames = eff.max(1.0);
        // All merge scratch buffers drop right here before allocating RGB/sRGB buffers!
    }
    drop(peak_single);

    // --- Post-merge full-resolution ISP stages on GPU ---
    let mut noise = NoiseProfile::compute(
        options.sensor_gain,
        digital,
        effective_frames,
        rendering.processing.denoise,
        options.brighten_low_light,
    );
    if npu_prepass {
        noise = noise.for_npu_prepass();
    }
    let gx = (width as u32).div_ceil(16);
    let gy = (height as u32).div_ceil(16);
    let ycocg_bytes = width * height * size_of::<[u32; 2]>();
    let dw = (width / 4).max(1);
    let dh = (height / 4).max(1);
    let ds_vec2_bytes = dw * dh * size_of::<[f32; 2]>();

    let bayer_clean = ScopedDevBuf::new(gpu, bayer_bytes)?;
    let green_full = ScopedDevBuf::new(gpu, bayer_bytes)?;
    let ycocg_a = ScopedDevBuf::new(gpu, ycocg_bytes)?;
    let ycocg_b = ScopedDevBuf::new(gpu, ycocg_bytes)?;
    let luma_ds = ScopedDevBuf::new(gpu, ds_vec2_bytes)?;
    let ltm_hist = ScopedMapBuf::new(
        gpu,
        256 * size_of::<u32>(),
        vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
        true,
    )?;

    let mut shading = [[1.0f32; 4]; SHADING_NODES];
    for (dst, src) in shading.iter_mut().zip(&rendering.shading) {
        *dst = [src[0], src[1], src[2], 0.0];
    }
    let sigma_floor = 2.0 * options.sensor_gain.max(1.0) / base.max(1.0);
    let bpc_u = BpcLscUniform {
        dims0: [
            width as u32,
            height as u32,
            cell[0].0 as u32,
            cell[0].1 as u32,
        ],
        dims1: [
            cell[3].0 as u32,
            cell[3].1 as u32,
            u32::from(width >= 8 && height >= 8),
            0,
        ],
        cfg: [sigma_floor, 0.0, 0.0, 0.0],
        shading,
    };
    let dem_g_u = DemosaicGreenUniform {
        dims0: [
            width as u32,
            height as u32,
            cell[0].0 as u32,
            cell[0].1 as u32,
        ],
        dims1: [cell[3].0 as u32, cell[3].1 as u32, 0, 0],
    };
    let scale = base / (1023.0 - camera.black);
    let sat_rad = (camera.clip - camera.black) / shortest_exp_for_sat.max(1e-6);
    let dem_wb_u = DemosaicWbUniform {
        dims0: [
            width as u32,
            height as u32,
            cell[0].0 as u32,
            cell[0].1 as u32,
        ],
        dims1: [cell[3].0 as u32, cell[3].1 as u32, 0, 0],
        wb: [
            rendering.wb[0] * scale,
            rendering.wb[1] * scale,
            rendering.wb[2] * scale,
            digital,
        ],
        sat: [
            sat_rad * rendering.wb[0] * scale,
            sat_rad * rendering.wb[1] * scale,
            sat_rad * rendering.wb[2] * scale,
            0.0,
        ],
    };

    let do_denoise = width >= 8
        && height >= 8
        && (noise.chroma_blend > 0.01 || noise.luma_blend > 0.01 || noise.luma_blend_pass2 > 0.01);
    let inv_2sc2 = 0.5 / (noise.sigma_chroma * noise.sigma_chroma);
    let inv_2sc2_4 = 0.5 / ((noise.sigma_chroma * 1.25) * (noise.sigma_chroma * 1.25));
    let inv_2sc2_8 = 0.5 / ((noise.sigma_chroma * 1.45) * (noise.sigma_chroma * 1.45));
    let inv_2syg2 = 0.5 / (noise.sigma_luma_guide * noise.sigma_luma_guide);
    let inv_2sy2 = 0.5 / (noise.sigma_luma * noise.sigma_luma);
    let denoise1_u = DenoiseUniform {
        dims: [width as u32, height as u32, 1, 0],
        cfg0: [inv_2sc2, inv_2syg2, inv_2sy2, noise.chroma_blend],
        cfg1: [noise.luma_blend, 0.0, noise.shadow_chroma_min_keep, 0.0],
    };
    let denoise2_u = DenoiseUniform {
        dims: [
            width as u32,
            height as u32,
            2,
            u32::from(!noise.coarse_chroma_passes),
        ],
        cfg0: [inv_2sc2, inv_2syg2, inv_2sy2, noise.chroma_blend],
        cfg1: [
            noise.luma_blend_pass2,
            noise.shadow_chroma_floor,
            noise.shadow_chroma_min_keep,
            0.0,
        ],
    };
    let denoise3_u = DenoiseUniform {
        dims: [width as u32, height as u32, 4, 0],
        cfg0: [inv_2sc2_4, inv_2syg2, inv_2sy2, noise.chroma_blend],
        cfg1: [
            noise.luma_blend_pass3,
            0.0,
            noise.shadow_chroma_min_keep,
            0.0,
        ],
    };
    let denoise4_u = DenoiseUniform {
        dims: [width as u32, height as u32, 8, 1],
        cfg0: [inv_2sc2_8, inv_2syg2, inv_2sy2, noise.chroma_blend],
        cfg1: [
            0.0,
            noise.shadow_chroma_floor,
            noise.shadow_chroma_min_keep,
            0.0,
        ],
    };
    let do_guided = width >= 64 && height >= 64;
    let ltm_ds_u = LtmDsUniform {
        dims: [width as u32, height as u32, dw as u32, dh as u32],
        cfg: [
            LTM_HIST_MIN,
            255.0 / (LTM_HIST_MAX - LTM_HIST_MIN),
            0.0,
            0.0,
        ],
    };

    // Batch 1: BPC+LSC -> Demosaic Green -> Demosaic WB -> Denoise (2 passes) -> LTM 4x Downsample + Hist.
    let tb1 = Instant::now();
    runner.begin()?;
    runner.dispatch(
        &pipes.bpc_lsc,
        &[hdr_num.pair(), bayer_clean.pair()],
        &bpc_u,
        gx,
        gy,
    )?;
    runner.barrier();
    runner.dispatch(
        &pipes.demosaic_green,
        &[bayer_clean.pair(), green_full.pair()],
        &dem_g_u,
        gx,
        gy,
    )?;
    runner.barrier();
    runner.dispatch(
        &pipes.demosaic_wb,
        &[bayer_clean.pair(), green_full.pair(), ycocg_a.pair()],
        &dem_wb_u,
        gx,
        gy,
    )?;
    runner.barrier();
    if do_denoise {
        runner.dispatch(
            &pipes.denoise,
            &[ycocg_a.pair(), ycocg_b.pair()],
            &denoise1_u,
            gx,
            gy,
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.denoise,
            &[ycocg_b.pair(), ycocg_a.pair()],
            &denoise2_u,
            gx,
            gy,
        )?;
        runner.barrier();
        if noise.coarse_chroma_passes {
            runner.dispatch(
                &pipes.denoise,
                &[ycocg_a.pair(), ycocg_b.pair()],
                &denoise3_u,
                gx,
                gy,
            )?;
            runner.barrier();
            runner.dispatch(
                &pipes.denoise,
                &[ycocg_b.pair(), ycocg_a.pair()],
                &denoise4_u,
                gx,
                gy,
            )?;
            runner.barrier();
        }
    }
    if do_guided {
        runner.fill_zero(ltm_hist.raw().buffer, ltm_hist.raw().size);
        runner.barrier();
        runner.dispatch(
            &pipes.ltm_ds_hist,
            &[ycocg_a.pair(), luma_ds.pair(), ltm_hist.pair()],
            &ltm_ds_u,
            (dw as u32).div_ceil(16),
            (dh as u32).div_ceil(16),
        )?;
    }
    runner.submit_and_wait()?;
    let t_batch1 = tb1.elapsed();
    // Free Bayer buffers before allocating final sRGB / output buffers.
    drop(hdr_num);
    drop(bayer_clean);
    drop(green_full);
    drop(ycocg_b);

    let ltm_params = if do_guided {
        ltm_hist.raw().invalidate(&gpu.device)?;
        // SAFETY: ltm_hist holds 256 u32s.
        let hist_slice =
            unsafe { std::slice::from_raw_parts(ltm_hist.raw().ptr.cast::<u32>(), 256) };
        let hist_arr: [u32; 256] = hist_slice.try_into().unwrap();
        LtmParams::from_histogram(
            &hist_arr,
            options.dro,
            options.brighten_low_light,
            noise.eff_iso,
            multi_exposure,
        )
    } else {
        LtmParams {
            shadow_lift_stops: 0.0,
            highlight_pull: 0.0,
            clarity: 0.0,
            shadow_knee: -1.5,
            hi_knee: -0.4,
            hi_softness: 1.2,
            black_anchor: -100.0,
            enabled: false,
        }
    };
    drop(ltm_hist);

    let (out_w, out_h) = turned(width, height, camera.rotation);
    let (crop_w, crop_h) = isp::cropped(out_w, out_h, zoom);
    let crop_x = (out_w - crop_w) / 2;
    let crop_y = (out_h - crop_h) / 2;

    let ds_tmp = ScopedDevBuf::new(gpu, ds_vec2_bytes)?;
    let mean_ab = ScopedDevBuf::new(gpu, ds_vec2_bytes)?;
    let srgb_buf = ScopedDevBuf::new(gpu, width * height * size_of::<u32>())?;
    let out_rgba = ScopedMapBuf::new(
        gpu,
        crop_w * crop_h * size_of::<u32>(),
        vk::BufferUsageFlags::STORAGE_BUFFER,
        true,
    )?;

    let dg_x = (dw as u32).div_ceil(16);
    let dg_y = (dh as u32).div_ceil(16);
    let m = rendering.ccm;
    let ltm_flags = u32::from(ltm_params.enabled) | (u32::from(!do_guided && options.dro) << 1);
    let tm_u = TonemapUniform {
        dims: [width as u32, height as u32, dw as u32, dh as u32],
        flags: [ltm_flags, 0, 0, 0],
        ltm: [
            ltm_params.shadow_lift_stops,
            ltm_params.highlight_pull,
            ltm_params.clarity,
            ltm_params.shadow_knee,
        ],
        ltm2: [
            ltm_params.hi_knee,
            ltm_params.hi_softness,
            ltm_params.black_anchor,
            0.0,
        ],
        ccm0: [m[0], m[1], m[2], 0.0],
        ccm1: [m[3], m[4], m[5], 0.0],
        ccm2: [m[6], m[7], m[8], 0.0],
    };
    let do_sharpen = width >= 32 && height >= 32 && noise.sharpen_amount > 0.01;
    let sh_u = SharpenOrientUniform {
        dims0: [width as u32, height as u32, out_w as u32, out_h as u32],
        crop: [crop_x as u32, crop_y as u32, crop_w as u32, crop_h as u32],
        orient: [
            camera.rotation,
            u32::from(options.mirror),
            u32::from(do_sharpen),
            0,
        ],
        sharp: [noise.sharpen_amount, noise.sharpen_coring, 0.075, 0.0],
    };

    // Batch 2: Guided filter (if active) -> Tonemap -> Sharpen + Orient + Zoom Crop.
    let tb2 = Instant::now();
    runner.begin()?;
    if ltm_params.enabled {
        let radius = (dw.min(dh) / 24).clamp(4, 24) as u32;
        let bh_u = BoxVec2Uniform {
            dims: [dw as u32, dh as u32, radius, 0],
        };
        let bv_u = BoxVec2Uniform {
            dims: [dw as u32, dh as u32, radius, 1],
        };
        let gab_u = GuidedAbUniform {
            dims: [dw as u32, dh as u32, 0, 0],
            cfg: [GUIDED_EPS, 0.0, 0.0, 0.0],
        };
        runner.dispatch(
            &pipes.box_vec2,
            &[luma_ds.pair(), ds_tmp.pair()],
            &bh_u,
            dg_x,
            dg_y,
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.box_vec2,
            &[ds_tmp.pair(), mean_ab.pair()],
            &bv_u,
            dg_x,
            dg_y,
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.guided_ab,
            &[mean_ab.pair(), luma_ds.pair()],
            &gab_u,
            dg_x,
            dg_y,
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.box_vec2,
            &[luma_ds.pair(), ds_tmp.pair()],
            &bh_u,
            dg_x,
            dg_y,
        )?;
        runner.barrier();
        runner.dispatch(
            &pipes.box_vec2,
            &[ds_tmp.pair(), mean_ab.pair()],
            &bv_u,
            dg_x,
            dg_y,
        )?;
        runner.barrier();
    }
    runner.dispatch(
        &pipes.tonemap,
        &[
            ycocg_a.pair(),
            mean_ab.pair(),
            hdr_state.pair(),
            (gpu.tone_buffer, gpu.tone_size),
            srgb_buf.pair(),
        ],
        &tm_u,
        gx,
        gy,
    )?;
    runner.barrier();
    runner.dispatch(
        &pipes.sharpen_orient,
        &[srgb_buf.pair(), out_rgba.pair()],
        &sh_u,
        (crop_w as u32).div_ceil(16),
        (crop_h as u32).div_ceil(16),
    )?;
    runner.submit_and_wait()?;
    let t_batch2 = tb2.elapsed();

    out_rgba.raw().invalidate(&gpu.device)?;
    let isp_elapsed = started.elapsed();
    if profile {
        eprintln!(
            "braun-profile: alloc_merge={:.1}ms sharp={:.1}ms unpack={:.1}ms align_merge={:.1}ms batch1={:.1}ms batch2={:.1}ms total_isp={:.1}ms",
            t_alloc_merge.as_secs_f64() * 1e3,
            t_sharp.as_secs_f64() * 1e3,
            t_unpack.as_secs_f64() * 1e3,
            t_align_merge.as_secs_f64() * 1e3,
            t_batch1.as_secs_f64() * 1e3,
            t_batch2.as_secs_f64() * 1e3,
            isp_elapsed.as_secs_f64() * 1e3,
        );
    }

    // Unpack RGBA8 -> RGB8 for JPEG encoding.
    let n_px = crop_w * crop_h;
    // SAFETY: out_rgba holds n_px u32 pixels.
    let rgba_slice = unsafe { std::slice::from_raw_parts(out_rgba.raw().ptr.cast::<u32>(), n_px) };
    let mut rgb_bytes = vec![0u8; n_px * 3];
    for (dst, &px) in rgb_bytes.chunks_exact_mut(3).zip(rgba_slice) {
        dst[0] = (px & 0xff) as u8;
        dst[1] = ((px >> 8) & 0xff) as u8;
        dst[2] = ((px >> 16) & 0xff) as u8;
    }

    let (pixels, final_w, final_h) = match size {
        Some(sz) => fit(rgb_bytes, crop_w, crop_h, sz),
        None => (rgb_bytes, crop_w, crop_h),
    };
    Ok((pixels, final_w, final_h, isp_elapsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline};
    use crate::photo::develop_to_rgb_cpu;

    #[test]
    fn all_photo_shaders_compile_to_spirv() {
        let all = [
            ("unpack_guide", shaders::UNPACK_GUIDE_WGSL),
            ("downsample", shaders::DOWNSAMPLE_WGSL),
            ("tile_align", shaders::TILE_ALIGN_WGSL),
            ("tile_median", shaders::TILE_MEDIAN_WGSL),
            ("warp_frame", shaders::WARP_FRAME_WGSL),
            ("group_accum", shaders::GROUP_ACCUM_WGSL),
            ("norm_group", shaders::NORM_GROUP_WGSL),
            ("hdr_merge", shaders::HDR_MERGE_WGSL),
            ("finalize_hdr", shaders::FINALIZE_HDR_WGSL),
            ("bpc_lsc", shaders::BPC_LSC_WGSL),
            ("demosaic_green", shaders::DEMOSAIC_GREEN_WGSL),
            ("demosaic_wb", shaders::DEMOSAIC_WB_WGSL),
            ("denoise", shaders::DENOISE_WGSL),
            ("ltm_ds_hist", shaders::LTM_DS_HIST_WGSL),
            ("box_vec2", shaders::BOX_VEC2_WGSL),
            ("guided_ab", shaders::GUIDED_AB_WGSL),
            ("tonemap", shaders::TONEMAP_WGSL),
            ("sharpen_orient", shaders::SHARPEN_ORIENT_WGSL),
        ];
        for (name, wgsl) in all {
            let words = compile_wgsl(wgsl)
                .unwrap_or_else(|err| panic!("shader {name} failed to compile: {err}"));
            assert!(words.len() > 16, "shader {name} too short");
            assert_eq!(words[0], 0x0723_0203, "shader {name} bad SPIR-V magic");
        }
    }

    fn make_raw10(w: usize, h: usize, f: impl Fn(usize, usize) -> u16) -> Vec<u8> {
        let stride = w * 5 / 4;
        let mut buf = vec![0u8; stride * h];
        for y in 0..h {
            let row = &mut buf[y * stride..][..stride];
            for g in 0..w / 4 {
                let mut lsb = 0u8;
                for s in 0..4 {
                    let v = f(g * 4 + s, y).min(1023);
                    row[g * 5 + s] = (v >> 2) as u8;
                    lsb |= ((v & 3) as u8) << (s * 2);
                }
                row[g * 5 + 4] = lsb;
            }
        }
        buf
    }

    fn test_cam(w: u32, h: u32, bayer: Bayer, rotation: u32) -> Camera {
        Camera {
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
            width: w,
            height: h,
            bayer,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 1000,
            line_step: 1,
            gain: None,
            gain_codes: 0..=0,
            max_gain: 16.0,
            rotation,
            mirror: false,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        }
    }

    #[test]
    fn gpu_and_cpu_photo_pipelines_match_on_hdr_burst_and_orientations() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skipping GPU photo parity test: no hardware Vulkan device");
            return;
        };
        let (w, h) = (128usize, 96usize);
        let stride = w * 5 / 4;
        // Synthetic HDR scene: dark left, midtone gradient center, bright sky right,
        // plus one hot pixel at (64, 48).
        let scene_val = |x: usize, y: usize, scale: f32| -> u16 {
            let base = if x < 40 {
                25.0 + (y as f32 * 0.4)
            } else if x < 88 {
                120.0 + ((x - 40) as f32 * 4.0) + ((y % 16) as f32 * 3.0)
            } else {
                1400.0 + (y as f32 * 2.0)
            };
            let mut v = 64.0 + base * scale;
            if x == 64 && y == 48 {
                v = 1020.0;
            }
            v.round().clamp(0.0, 1023.0) as u16
        };
        let groups = vec![
            Group {
                exposure: 20_000.0,
                frames: vec![
                    make_raw10(w, h, |x, y| scene_val(x, y, 2.0)),
                    make_raw10(w, h, |x, y| scene_val(x, y, 2.0)),
                ],
            },
            Group {
                exposure: 5_000.0,
                frames: vec![
                    make_raw10(w, h, |x, y| scene_val(x, y, 0.5)),
                    make_raw10(w, h, |x, y| scene_val(x, y, 0.5)),
                ],
            },
            Group {
                exposure: 1_250.0,
                frames: vec![make_raw10(w, h, |x, y| scene_val(x, y, 0.125))],
            },
        ];

        for (bayer, rot, mirror, zoom) in [
            (Bayer::Rggb, 0u32, false, 1.0f32),
            (Bayer::Bggr, 90, true, 1.0),
            (Bayer::Grbg, 180, false, 1.5),
            (Bayer::Gbrg, 270, false, 1.0),
        ] {
            let camera = test_cam(w as u32, h as u32, bayer, rot);
            let rendering = Rendering::neutral(&camera.colour);
            let opts = DevelopOptions {
                quality: 92,
                mirror,
                dro: false,
                brighten_low_light: false,
                npu_denoise: crate::proto::NpuDenoise::Off,
                exif: None,
                sensor_gain: 2.0,
                gpu: Some(gpu.clone()),
            };
            let (cpu_px, cw, ch, _) = develop_to_rgb_cpu(
                &groups, &camera, stride, 10_000.0, 1.0, zoom, None, &rendering, &opts,
            )
            .unwrap();
            let (gpu_px, gw, gh, _) = develop_to_rgb_gpu(
                &gpu, &groups, &camera, stride, 10_000.0, 1.0, zoom, None, &rendering, &opts,
            )
            .unwrap();
            assert_eq!((cw, ch), (gw, gh));
            assert_eq!(cpu_px.len(), gpu_px.len());
            let mut sum_abs = 0u64;
            let mut max_abs = 0u8;
            for (&a, &b) in cpu_px.iter().zip(&gpu_px) {
                let d = a.abs_diff(b);
                sum_abs += d as u64;
                max_abs = max_abs.max(d);
            }
            let mad = sum_abs as f64 / cpu_px.len() as f64;
            assert!(
                mad < 1.0 && max_abs <= 6,
                "GPU vs CPU mismatch ({bayer:?}, rot={rot}, mirror={mirror}, zoom={zoom}): MAD={mad:.3} max={max_abs}"
            );
        }

        // Verify NPU prepass mode (chroma-only linear denoise, luma and
        // sharpening bypassed) keeps exact CPU vs GPU parity too.
        let camera = test_cam(w as u32, h as u32, Bayer::Bggr, 90);
        let rendering = Rendering::neutral(&camera.colour);
        let pre_opts = DevelopOptions {
            sensor_gain: 8.0,
            brighten_low_light: true,
            gpu: Some(gpu.clone()),
            ..DevelopOptions::default()
        };
        let (cpu_pre, cw, ch, _) = crate::photo::develop_to_rgb_cpu_prepass(
            &groups, &camera, stride, 10_000.0, 2.0, 1.0, None, &rendering, &pre_opts, true,
        )
        .unwrap();
        let (gpu_pre, gw, gh, _) = develop_to_rgb_gpu_prepass(
            &gpu, &groups, &camera, stride, 10_000.0, 2.0, 1.0, None, &rendering, &pre_opts, true,
        )
        .unwrap();
        assert_eq!((cw, ch), (gw, gh));
        let pre_mad = cpu_pre
            .iter()
            .zip(&gpu_pre)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / cpu_pre.len() as f64;
        assert!(
            pre_mad < 1.0,
            "GPU vs CPU NPU-prepass mismatch: MAD={pre_mad:.3}"
        );
    }

    #[test]
    fn gpu_rejects_moving_ghost_and_matches_cpu_on_mtk_single_frame() {
        let Ok(gpu) = Gpu::new() else {
            return;
        };
        let (w, h) = (128usize, 96usize);
        let stride = w * 5 / 4;
        // 3 frames: frames 0 and 2 static grey, frame 1 has a bright moving box
        // in the middle. GPU burst merge must reject the ghost just like CPU.
        let static_frame = make_raw10(w, h, |x, y| (260 + ((x + y) % 12) as u16).min(1023));
        let ghost_frame = make_raw10(w, h, |x, y| {
            if (44..84).contains(&x) && (32..64).contains(&y) {
                860
            } else {
                (260 + ((x + y) % 12) as u16).min(1023)
            }
        });
        let groups = vec![Group {
            exposure: 10_000.0,
            frames: vec![static_frame.clone(), ghost_frame, static_frame],
        }];
        let cam = test_cam(w as u32, h as u32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&cam.colour);
        let opts = DevelopOptions {
            sensor_gain: 1.5,
            dro: true,
            gpu: Some(gpu.clone()),
            ..DevelopOptions::default()
        };
        let (cpu_px, _, _, _) = develop_to_rgb_cpu(
            &groups, &cam, stride, 10_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let (gpu_px, _, _, _) = develop_to_rgb_gpu(
            &gpu, &groups, &cam, stride, 10_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let mad = cpu_px
            .iter()
            .zip(&gpu_px)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / cpu_px.len() as f64;
        assert!(
            mad < 1.0,
            "GPU ghost-rejection mismatch vs CPU: MAD={mad:.3}"
        );

        // MediaTek 16-bit LE unpacked (10-bit sample in bits 13..4) single frame.
        let mtk_stride = w * 2;
        let mut mtk_frame = vec![0u8; mtk_stride * h];
        for y in 0..h {
            for x in 0..w {
                let v = ((140 + x * 3 + y * 2) as u16).min(1023);
                let word = v << 4;
                let off = y * mtk_stride + x * 2;
                mtk_frame[off] = (word & 0xff) as u8;
                mtk_frame[off + 1] = (word >> 8) as u8;
            }
        }
        let mut mtk_cam = test_cam(w as u32, h as u32, Bayer::Bggr, 90);
        mtk_cam.pipeline = Pipeline::MtkSeninf {
            camsv: "camsv0".into(),
            video: "/dev/video0".into(),
        };
        let mtk_groups = vec![Group {
            exposure: 10_000.0,
            frames: vec![mtk_frame],
        }];
        let (mc, cw, ch, _) = develop_to_rgb_cpu(
            &mtk_groups,
            &mtk_cam,
            mtk_stride,
            10_000.0,
            1.5,
            1.0,
            None,
            &rendering,
            &opts,
        )
        .unwrap();
        let (mg, gw, gh, _) = develop_to_rgb_gpu(
            &gpu,
            &mtk_groups,
            &mtk_cam,
            mtk_stride,
            10_000.0,
            1.5,
            1.0,
            None,
            &rendering,
            &opts,
        )
        .unwrap();
        assert_eq!((cw, ch), (gw, gh));
        let mtk_mad = mc
            .iter()
            .zip(&mg)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / mc.len() as f64;
        assert!(
            mtk_mad < 1.0,
            "GPU MTK single-frame mismatch: MAD={mtk_mad:.3}"
        );

        // High-ISO brightened night HDR burst exercises pass-2 luma bilateral,
        // hue-preserving digital lift, and widened shadow/highlight LTM knees.
        let night_groups = vec![
            Group {
                exposure: 200_000.0,
                frames: vec![
                    make_raw10(w, h, |x, y| {
                        let base = if x < 84 {
                            18.0 + (y % 12) as f32
                        } else {
                            960.0
                        };
                        (64.0 + base).clamp(0.0, 1023.0) as u16
                    }),
                    make_raw10(w, h, |x, y| {
                        let base = if x < 84 {
                            20.0 + (y % 12) as f32
                        } else {
                            960.0
                        };
                        (64.0 + base).clamp(0.0, 1023.0) as u16
                    }),
                ],
            },
            Group {
                exposure: 12_500.0,
                frames: vec![make_raw10(w, h, |x, y| {
                    let base = if x < 84 {
                        1.5
                    } else {
                        420.0 + (y % 16) as f32 * 4.0
                    };
                    (64.0 + base).clamp(0.0, 1023.0) as u16
                })],
            },
        ];
        let night_opts = DevelopOptions {
            sensor_gain: 15.9,
            brighten_low_light: true,
            gpu: Some(gpu.clone()),
            ..DevelopOptions::default()
        };
        let (nc, _, _, _) = develop_to_rgb_cpu(
            &night_groups,
            &cam,
            stride,
            200_000.0,
            6.0,
            1.0,
            None,
            &rendering,
            &night_opts,
        )
        .unwrap();
        let (ng, _, _, _) = develop_to_rgb_gpu(
            &gpu,
            &night_groups,
            &cam,
            stride,
            200_000.0,
            6.0,
            1.0,
            None,
            &rendering,
            &night_opts,
        )
        .unwrap();
        let night_mad = nc
            .iter()
            .zip(&ng)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / nc.len() as f64;
        assert!(
            night_mad < 1.0,
            "GPU brightened high-ISO night mismatch vs CPU: MAD={night_mad:.3}"
        );
    }

    #[test]
    fn gpu_tile_align_tracks_local_motion_like_cpu() {
        let Ok(gpu) = Gpu::new() else {
            return;
        };
        let (w, h) = (160usize, 128usize);
        let stride = w * 5 / 4;
        // Structured checkerboard/sine pattern where right half shifts by (3, -2) cells
        // (6, -4 pixels) in frame 1 so tile alignment must find non-zero local shifts.
        let pattern = |x: usize, y: usize| -> u16 {
            let cx = x / 2;
            let cy = y / 2;
            let fx = ((cx as f32 * 0.45).sin() * 140.0) + ((cy as f32 * 0.37).cos() * 140.0);
            let box_bump = if (cx / 6 + cy / 6).is_multiple_of(2) {
                90.0
            } else {
                -90.0
            };
            (460.0 + fx + box_bump).round().clamp(80.0, 960.0) as u16
        };
        let frame0 = make_raw10(w, h, pattern);
        let frame1 = make_raw10(w, h, |x, y| {
            if x >= w / 2 {
                let sx = (x as isize - 6).clamp(0, (w - 1) as isize) as usize;
                let sy = (y as isize + 4).clamp(0, (h - 1) as isize) as usize;
                pattern(sx, sy)
            } else {
                pattern(x, y)
            }
        });
        let groups = vec![Group {
            exposure: 10_000.0,
            frames: vec![frame0, frame1],
        }];
        let cam = test_cam(w as u32, h as u32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&cam.colour);
        let opts = DevelopOptions {
            sensor_gain: 1.5,
            gpu: Some(gpu.clone()),
            ..DevelopOptions::default()
        };
        let (cpu_px, _, _, _) = develop_to_rgb_cpu(
            &groups, &cam, stride, 10_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let (gpu_px, _, _, _) = develop_to_rgb_gpu(
            &gpu, &groups, &cam, stride, 10_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let mad = cpu_px
            .iter()
            .zip(&gpu_px)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / cpu_px.len() as f64;
        assert!(
            mad < 1.5,
            "GPU vs CPU local tile-motion alignment mismatch: MAD={mad:.3}"
        );
    }

    #[test]
    fn gpu_moving_clipped_highlight_matches_cpu_without_hole() {
        let Ok(gpu) = Gpu::new() else {
            return;
        };
        let (w, h) = (96usize, 96usize);
        let stride = w * 5 / 4;
        let wb = [2.2f32, 1.0, 1.3];
        let bg_raw = |x: usize, y: usize, amp: f32| -> u16 {
            let lum = 180.0 + ((x / 4 + y / 4) % 2) as f32 * amp;
            let inv_wb = match (x & 1, y & 1) {
                (1, 1) => 1.0 / wb[0],
                (0, 0) => 1.0 / wb[2],
                _ => 1.0 / wb[1],
            };
            (64.0 + lum * inv_wb).round().clamp(64.0, 1023.0) as u16
        };
        let f_anchor = make_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && ((16..40).contains(&x) || (56..80).contains(&x)) {
                1023
            } else {
                bg_raw(x, y, 80.0)
            }
        });
        let f_later = make_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && (56..80).contains(&x) {
                1023
            } else {
                bg_raw(x, y, 50.0)
            }
        });
        let f_short = make_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && (56..80).contains(&x) {
                let inv_wb = match (x & 1, y & 1) {
                    (1, 1) => 1.0 / wb[0],
                    (0, 0) => 1.0 / wb[2],
                    _ => 1.0 / wb[1],
                };
                (64.0 + 360.0 * inv_wb).round() as u16
            } else {
                64 + ((bg_raw(x, y, 80.0) - 64) / 16)
            }
        });
        let groups = vec![
            Group {
                exposure: 160_000.0,
                frames: vec![f_anchor, f_later.clone(), f_later],
            },
            Group {
                exposure: 10_000.0,
                frames: vec![f_short.clone(), f_short],
            },
        ];
        let cam = test_cam(w as u32, h as u32, Bayer::Bggr, 0);
        let mut rendering = Rendering::neutral(&cam.colour);
        rendering.wb = wb;
        let opts = DevelopOptions {
            sensor_gain: 8.0,
            dro: true,
            gpu: Some(gpu.clone()),
            ..DevelopOptions::default()
        };
        let (cpu_px, _, _, _) = develop_to_rgb_cpu(
            &groups, &cam, stride, 160_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let (gpu_px, _, _, _) = develop_to_rgb_gpu(
            &gpu, &groups, &cam, stride, 160_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let p_flash = (48 * w + 28) * 3;
        assert!(
            gpu_px[p_flash] > 235 && gpu_px[p_flash + 1] > 235 && gpu_px[p_flash + 2] > 235,
            "GPU moving clipped flash got dark hole: {:?}",
            &gpu_px[p_flash..p_flash + 3]
        );
        let mad = cpu_px
            .iter()
            .zip(&gpu_px)
            .map(|(&a, &b)| a.abs_diff(b) as f64)
            .sum::<f64>()
            / cpu_px.len() as f64;
        assert!(
            mad < 1.5,
            "GPU vs CPU moving clipped highlight mismatch: MAD={mad:.3}"
        );
    }
}
