//! Sprite blend modes and custom sprite fragment shaders (`Frame::set_material`,
//! `Renderer::create_sprite_shader`). Every pipeline is built when its shader is made (the
//! built-in blends when the renderer starts), so nothing compiles in the middle of play.

use crate::sprite::{Blend, Frame, SpriteMaterial, Sprite};

/// What a custom shader gets: the sprite's texture, its sampler, `params` and the
/// fragment's values. The game writes `fn shade(f: Frag) -> vec4<f32>` returning a
/// premultiplied colour.
pub const SHADER_PRELUDE: &str = r#"
struct Cam { scale: vec2<f32>, offset: vec2<f32> };
@group(0) @binding(0) var<uniform> cam: Cam;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;
struct Params { a: vec4<f32>, b: vec4<f32> };
@group(2) @binding(0) var<uniform> params: Params;

struct Frag {
    /// Texture coordinate.
    uv: vec2<f32>,
    /// The sprite's colour (premultiplied).
    color: vec4<f32>,
    /// Position inside the quad, 0..1 from its top left.
    local: vec2<f32>,
    /// The sprite's texture region: u0, v0, u1, v1.
    rect: vec4<f32>,
    /// Drawable pixel position.
    pixel: vec2<f32>,
};

/// The texture at `uv`, times nothing (the default shader returns `sample(f.uv) * f.color`).
fn sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(tex, samp, uv);
}

struct VIn {
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) rot: f32,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) local: vec2<f32>,
    @location(3) rect: vec4<f32>,
};

@vertex
fn vs(v: VIn) -> VOut {
    let corner = vec2<f32>(f32(v.vi & 1u), f32(v.vi >> 1u));
    let local = (corner - vec2<f32>(0.5, 0.5)) * v.size;
    let c = cos(v.rot);
    let s = sin(v.rot);
    let p = v.pos + vec2<f32>(local.x * c - local.y * s, local.x * s + local.y * c);
    var o: VOut;
    o.clip = vec4<f32>(p * cam.scale + cam.offset, 0.0, 1.0);
    o.uv = mix(v.uv.xy, v.uv.zw, corner);
    o.color = v.color;
    o.local = corner;
    o.rect = v.uv;
    return o;
}
"#;

const SHADER_MAIN: &str = r#"
@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    var f: Frag;
    f.uv = i.uv;
    f.color = i.color;
    f.local = i.local;
    f.rect = i.rect;
    f.pixel = i.clip.xy;
    return shade(f);
}
"#;

/// The whole WGSL module for a game's `shade` function.
pub fn sprite_shader_source(shade: &str) -> String {
    format!("{SHADER_PRELUDE}\n{shade}\n{SHADER_MAIN}")
}

/// Blending for premultiplied colours.
pub(crate) fn blend_state(b: Blend) -> wgpu::BlendState {
    use wgpu::{BlendComponent as C, BlendFactor as F, BlendOperation as O};
    let keep_alpha = C { src_factor: F::Zero, dst_factor: F::One, operation: O::Add };
    match b {
        Blend::Alpha => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        Blend::Add => wgpu::BlendState { color: C { src_factor: F::One, dst_factor: F::One, operation: O::Add }, alpha: keep_alpha },
        // dst * src + dst * (1 - src.a): a white or transparent sprite leaves it unchanged.
        Blend::Multiply => wgpu::BlendState { color: C { src_factor: F::Dst, dst_factor: F::OneMinusSrcAlpha, operation: O::Add }, alpha: keep_alpha },
        Blend::Screen => wgpu::BlendState { color: C { src_factor: F::One, dst_factor: F::OneMinusSrc, operation: O::Add }, alpha: keep_alpha },
    }
}

/// A sprite pipeline (instanced quads from `Sprite`s) with `module`'s `vs` and `fs`.
pub(crate) fn sprite_pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, layout: &wgpu::PipelineLayout, format: wgpu::TextureFormat, blend: Blend, label: &str) -> wgpu::RenderPipeline {
    let attrs = wgpu::vertex_attr_array![
        0 => Float32x2,
        1 => Float32x2,
        2 => Unorm16x4,
        3 => Unorm8x4,
        4 => Float32,
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Sprite>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &attrs })],
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend: Some(blend_state(blend)), write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Bytes between materials' parameters (Metal's uniform offset alignment).
pub(crate) const PARAM_STRIDE: u64 = 256;

/// The built-in blends' pipelines, custom shaders' pipelines and the parameter buffer.
pub(crate) struct SpriteFx {
    /// Add, Multiply and Screen with the default shader (Alpha is the renderer's own).
    blends: [wgpu::RenderPipeline; 3],
    /// Each shader in every blend.
    shaders: Vec<Option<[wgpu::RenderPipeline; 4]>>,
    shader_layout: wgpu::PipelineLayout,
    params_layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    params_cap: u64,
    pub(crate) params_bind: wgpu::BindGroup,
    format: wgpu::TextureFormat,
}

impl SpriteFx {
    pub(crate) fn new(device: &wgpu::Device, default_module: &wgpu::ShaderModule, sprite_layout: &wgpu::PipelineLayout, cam: &wgpu::BindGroupLayout, tex: &wgpu::BindGroupLayout, format: wgpu::TextureFormat) -> SpriteFx {
        let blends = [Blend::Add, Blend::Multiply, Blend::Screen].map(|b| sprite_pipeline(device, default_module, sprite_layout, format, b, "sprite blend"));
        let params_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sprite params"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: wgpu::BufferSize::new(32) },
                count: None,
            }],
        });
        let shader_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sprite shader"),
            bind_group_layouts: &[Some(cam), Some(tex), Some(&params_layout)],
            immediate_size: 0,
        });
        let (params, params_bind) = Self::make_params(device, &params_layout, 16);
        SpriteFx { blends, shaders: Vec::new(), shader_layout, params_layout, params, params_cap: 16, params_bind, format }
    }

    fn make_params(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, n: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sprite params"), size: n * PARAM_STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sprite params"),
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &buf, offset: 0, size: wgpu::BufferSize::new(32) }) }],
        });
        (buf, bind)
    }

    /// Compile a game's `shade` function into one pipeline per blend. Errors are WGSL
    /// messages.
    pub(crate) fn create(&mut self, device: &wgpu::Device, shade: &str) -> Result<u32, String> {
        let pipes = self.build(device, shade)?;
        self.shaders.push(Some(pipes));
        Ok(self.shaders.len() as u32 - 1)
    }

    /// New source for an existing shader id (hot reload); the old pipelines stay on an error.
    pub(crate) fn replace(&mut self, device: &wgpu::Device, id: u32, shade: &str) -> Result<(), String> {
        let slot = self.shaders.get(id as usize).ok_or("unknown sprite shader")?;
        if slot.is_none() {
            return Err("sprite shader was destroyed".into());
        }
        let pipes = self.build(device, shade)?;
        self.shaders[id as usize] = Some(pipes);
        Ok(())
    }

    fn build(&self, device: &wgpu::Device, shade: &str) -> Result<[wgpu::RenderPipeline; 4], String> {
        let src = sprite_shader_source(shade);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sprite shader"), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let pipes = Blend::ALL.map(|b| sprite_pipeline(device, &module, &self.shader_layout, self.format, b, "sprite shader"));
        if let Some(e) = pollster::block_on(scope.pop()) {
            return Err(e.to_string());
        }
        Ok(pipes)
    }

    pub(crate) fn destroy(&mut self, id: u32) {
        if let Some(s) = self.shaders.get_mut(id as usize) {
            *s = None;
        }
    }

    /// The pipeline for a material, given the renderer's default; `None` for a destroyed
    /// or unknown shader (its sprites are skipped).
    pub(crate) fn pipeline<'a>(&'a self, default: &'a wgpu::RenderPipeline, m: &SpriteMaterial) -> Option<&'a wgpu::RenderPipeline> {
        let bi = Blend::ALL.iter().position(|b| *b == m.blend).unwrap_or(0);
        match m.shader {
            None if bi == 0 => Some(default),
            None => Some(&self.blends[bi - 1]),
            Some(s) => self.shaders.get(s.0 as usize)?.as_ref().map(|p| &p[bi]),
        }
    }

    /// Write this frame's shader parameters (only when a material uses a shader).
    pub(crate) fn upload(&mut self, device: &wgpu::Device, belt: &mut wgpu::util::StagingBelt, enc: &mut wgpu::CommandEncoder, frame: &Frame) {
        let mats = frame.materials();
        if !mats.iter().any(|m| m.shader.is_some()) {
            return;
        }
        let n = mats.len() as u64;
        if n > self.params_cap {
            self.params_cap = n.next_power_of_two();
            (self.params, self.params_bind) = Self::make_params(device, &self.params_layout, self.params_cap);
        }
        let Some(size) = wgpu::BufferSize::new(n * PARAM_STRIDE) else { return };
        // Straight into the staging belt (no per-frame buffer); the padding between
        // materials is never read.
        let mut view = belt.write_buffer(enc, &self.params, 0, size);
        for (i, m) in mats.iter().enumerate() {
            let o = i * PARAM_STRIDE as usize;
            view.slice(o..o + 32).copy_from_slice(bytemuck::cast_slice(&m.params));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn custom_shader_source_validates() {
        let shade = r#"
fn shade(f: Frag) -> vec4<f32> {
    // Dissolve by params.a.x, with a glowing edge in params.b.
    let base = sample(f.uv) * f.color;
    let n = fract(sin(dot(f.pixel, vec2<f32>(12.9898, 78.233))) * 43758.5453);
    let edge = smoothstep(params.a.x, params.a.x + 0.05, n);
    return mix(params.b * base.a, base, edge) * step(params.a.x, n);
}
"#;
        let module = naga::front::wgsl::parse_str(&super::sprite_shader_source(shade)).expect("WGSL parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("WGSL validates");
    }
}
