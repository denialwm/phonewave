//! Checks where a compute shader's textureStore lands. On the Adreno 722
//! in the Motorola Edge 70 (Mesa 27.0-devel, Linux 7.3) the stores to a
//! tiled texture put rows 16 to 31 of every 32 in the wrong place unless a
//! row is an odd number of 512-byte units; the texture unit and copies
//! agree with each other, so textures filled by copies read back right.

use anyhow::Result;

use crate::gpu::Gpu;
use crate::tex::TexFormat;

/// What one probe found: texels read back wrong through textureLoad and
/// through a copy, and the first rows with a wrong texel.
pub struct Outcome {
    pub loaded: usize,
    pub copied: usize,
    pub rows: Vec<u32>,
}

impl Outcome {
    pub fn right(&self) -> bool {
        self.loaded == 0 && self.copied == 0
    }
}

/// Stores (x, y, layer, 1) at every texel of a `width` x `height` x
/// `layers` texture with textureStore, then reads it back with textureLoad
/// and with a copy to a buffer.
pub fn stores(gpu: &Gpu, format: TexFormat, width: u32, height: u32, layers: u32) -> Result<Outcome> {
    let device = &gpu.device;
    let size = wgpu::Extent3d { width, height, depth_or_array_layers: layers };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("probe"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format.wgpu(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view =
        texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
    let texels = width * height * layers;
    let wgsl = format!(
        "
@group(0) @binding(0) var w: texture_storage_2d_array<{fmt}, write>;
@group(0) @binding(1) var r: texture_2d_array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4<f32>>;
const W = {width}u; const H = {height}u; const N = {texels}u;
@compute @workgroup_size(64)
fn store_(@builtin(global_invocation_id) g: vec3<u32>) {{
    if (g.x >= N) {{ return; }}
    let x = g.x % W; let y = (g.x / W) % H; let l = g.x / (W * H);
    textureStore(w, vec2<i32>(i32(x), i32(y)), i32(l), vec4<f32>(f32(x), f32(y), f32(l), 1.0));
}}
@compute @workgroup_size(64)
fn load_(@builtin(global_invocation_id) g: vec3<u32>) {{
    if (g.x >= N) {{ return; }}
    let x = g.x % W; let y = (g.x / W) % H; let l = g.x / (W * H);
    out[g.x] = textureLoad(r, vec2<i32>(i32(x), i32(y)), i32(l), 0);
}}
",
        fmt = format.wgsl()
    );
    let module =
        device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("probe"), source: wgpu::ShaderSource::Wgsl(wgsl.into()) });
    let pass = |encoder: &mut wgpu::CommandEncoder, entry: &str, entries: &[wgpu::BindGroupEntry]| {
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("probe"),
            layout: None,
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let group =
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &pipeline.get_bind_group_layout(0), entries });
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(texels.div_ceil(64), 1, 1);
    };
    let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
        device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
    };
    let texel = format.texel_bytes() as u32;
    let row = (width * texel).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let read = wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
    let out = buffer("probe load", u64::from(texels) * 16, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let copy = buffer("probe copy", u64::from(row * height * layers), read);
    let mut encoder = device.create_command_encoder(&Default::default());
    pass(&mut encoder, "store_", &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }]);
    pass(
        &mut encoder,
        "load_",
        &[
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
        ],
    );
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &copy,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) },
        },
        size,
    );
    // Both results come back through one mappable buffer.
    let staging = buffer("probe read", out.size() + copy.size(), wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    encoder.copy_buffer_to_buffer(&out, 0, &staging, 0, out.size());
    encoder.copy_buffer_to_buffer(&copy, 0, &staging, out.size(), copy.size());
    gpu.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    gpu.wait()?;
    rx.recv()?.map_err(|e| anyhow::anyhow!("mapping failed: {e}"))?;
    let bytes = staging.slice(..).get_mapped_range()?.to_vec();
    let (loaded, copied) = bytes.split_at(out.size() as usize);
    let loaded: &[f32] = bytemuck::cast_slice(loaded);
    let mut o = Outcome { loaded: 0, copied: 0, rows: Vec::new() };
    for l in 0..layers {
        for y in 0..height {
            for x in 0..width {
                let want = [x as f32, y as f32, l as f32, 1.0];
                let i = ((l * height + y) * width + x) as usize;
                let at = ((l * height + y) * row + x * texel) as usize;
                let c = &copied[at..at + texel as usize];
                let copy: [f32; 4] = std::array::from_fn(|k| match format {
                    TexFormat::F16 => half::f16::from_le_bytes([c[2 * k], c[2 * k + 1]]).to_f32(),
                    TexFormat::F32 => f32::from_le_bytes([c[4 * k], c[4 * k + 1], c[4 * k + 2], c[4 * k + 3]]),
                });
                let (bad_load, bad_copy) = (loaded[i * 4..i * 4 + 4] != want, copy != want);
                o.loaded += usize::from(bad_load);
                o.copied += usize::from(bad_copy);
                if (bad_load || bad_copy) && o.rows.last() != Some(&y) && o.rows.len() < 16 {
                    o.rows.push(y);
                }
            }
        }
    }
    Ok(o)
}
