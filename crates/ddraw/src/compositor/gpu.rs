//! Direct3D 11 side of the compositor (spec/ddraw.md §4): pipeline creation, view checks, recording of prepared draws
//! as instanced calls with cached bindings, and the water effect passes.

use super::*;
use crate::d3d::{self, *};
use core::mem::offset_of;
use core::ptr::null_mut;

const INSTANCE_SIZE: u32 = core::mem::size_of::<Geometry>() as u32;
const MIN_INSTANCES: u32 = 4096;
const MIN_WATER_TILES: u32 = 1024;
/// Marks bound shader resources as unknown after a target change (binding a target unbinds views of it).
const UNKNOWN: *mut c_void = usize::MAX as *mut c_void;

/// Size and format of a source owned by the surface renderer, which verifies its views itself.
#[derive(Clone, Copy, Debug)]
pub struct RendererSource {
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

/// The views of one draw.
#[derive(Clone, Copy)]
pub struct Views<'a> {
    pub target: &'a RenderTargetView,
    pub source: &'a ShaderResourceView,
    pub palette: Option<&'a ShaderResourceView>,
    pub mask: Option<&'a ShaderResourceView>,
    pub background: Option<&'a ShaderResourceView>,
}

struct WaterTexture {
    _texture: Texture2D,
    view: ShaderResourceView,
    target: Option<RenderTargetView>,
}

/// Per-pixel working textures in the coordinates of the written area: height bytes (one more row and column), write
/// order, and two pointer-jumping states.
struct WaterTextures {
    width: u32,
    height: u32,
    heights: WaterTexture,
    order: WaterTexture,
    states: [WaterTexture; 2],
}

struct Water {
    vertex_shader: VertexShader,
    /// order, start, jump, finish.
    pixel_shaders: [PixelShader; 4],
    blend_state: BlendState,
    constants: Buffer,
    tiles: Option<(Buffer, ShaderResourceView)>,
    tile_capacity: u32,
    area: Option<WaterTextures>,
}

/// The water effect input.
pub struct WaterDraw<'a> {
    pub target: &'a RenderTargetView,
    /// Pixels of the target before the effect; the target itself is not read.
    pub source: &'a ShaderResourceView,
    /// Distinct target rectangles inside the area, in the original's order.
    pub tiles: &'a [Clip],
    pub area: WaterArea,
    /// Height byte of pixel (area.left, area.top) first; rows of `area.height_pitch` bytes.
    pub heights: &'a [u8],
}

pub struct Compositor {
    device: Device,
    vertex_shader: VertexShader,
    shaders: Vec<PixelShader>,
    blend_states: Vec<BlendState>,
    input_layout: InputLayout,
    sampler: SamplerState,
    present_sampler: SamplerState,
    rasterizer: RasterizerState,
    /// Per-draw data, one [`Geometry`] per instance, filled as a ring and grown on demand.
    instances: Option<Buffer>,
    instance_capacity: u32,
    instance_next: u32,
    // Renderer-owned draws keep these bindings between calls; any other draw invalidates them.
    state_context: *mut c_void,
    bound_shader: *mut c_void,
    bound_target: *mut c_void,
    bound_viewport: (u32, u32),
    blend_bound: bool,
    bound_blend: *mut c_void,
    bound_factor: u8,
    bound_resources: [*mut c_void; 5],
    water: Water,
}

fn ps(code: &Blob, device: &Device) -> Result<PixelShader, Error> {
    device.create_pixel_shader(code.bytes())
}

fn element(name: &'static CStr, format: u32, offset: usize) -> InputElementDesc {
    InputElementDesc {
        semantic_name: name.as_ptr().cast(),
        semantic_index: 0,
        format,
        input_slot: 0,
        aligned_byte_offset: offset as u32,
        input_slot_class: INPUT_PER_INSTANCE_DATA,
        instance_data_step_rate: 1,
    }
}

fn same_device(device: Option<d3d::Com>, expected: &Device) -> bool {
    device.is_some_and(|d| d.as_raw() == expected.as_raw())
}

impl Compositor {
    /// Compiles the shaders and creates the pipeline state on `device`.
    pub fn new(device: &Device) -> Result<Self, Error> {
        let vs_4_0 = c"vs_4_0";
        let ps_4_0 = c"ps_4_0";
        let vertex_code = compile(SHADER, c"vertex_main", vs_4_0)?;
        let mut shaders = Vec::with_capacity(Shader::COUNT);
        for entry in Shader::ENTRIES {
            shaders.push(ps(&compile(SHADER, entry, ps_4_0)?, device)?);
        }
        let vertex_shader = device.create_vertex_shader(vertex_code.bytes())?;
        let mut blend_states = Vec::with_capacity(HardwareBlend::COUNT);
        for mode in HardwareBlend::ALL {
            let b = blend_desc(mode);
            let mut desc = d3d::BlendDesc::default();
            desc.render_target[0] = RenderTargetBlendDesc {
                blend_enable: 1,
                src_blend: b.src,
                dest_blend: b.dest,
                blend_op: BLEND_OP_ADD,
                src_blend_alpha: b.src_alpha,
                dest_blend_alpha: b.dest_alpha,
                blend_op_alpha: BLEND_OP_ADD,
                write_mask: b.write_mask,
            };
            blend_states.push(device.create_blend_state(&desc)?);
        }
        let elements = [
            element(c"DESTINATION", FORMAT_R32G32B32A32_FLOAT, offset_of!(Geometry, destination)),
            element(c"SOURCE_UV", FORMAT_R32G32B32A32_FLOAT, offset_of!(Geometry, source_uv)),
            element(c"OUTPUT_SIZE", FORMAT_R32G32_FLOAT, offset_of!(Geometry, output_size)),
            element(c"SOURCE_ORIGIN", FORMAT_R32G32_FLOAT, offset_of!(Geometry, source_origin)),
            element(c"COLOR_KEY", FORMAT_R32_UINT, offset_of!(Geometry, color_key)),
            element(c"FIXED_SAMPLING", FORMAT_R32_UINT, offset_of!(Geometry, fixed_sampling)),
            element(c"FIXED_ORIGIN", FORMAT_R32G32_UINT, offset_of!(Geometry, fixed_origin)),
            element(c"FIXED_STEP", FORMAT_R32G32_UINT, offset_of!(Geometry, fixed_step)),
            element(c"FRACTIONAL_STEP", FORMAT_R32G32_FLOAT, offset_of!(Geometry, fractional_step)),
            element(c"MODULATION_COLOR", FORMAT_R32G32B32A32_FLOAT, offset_of!(Geometry, modulation_color)),
            element(c"CLIP", FORMAT_R32G32B32A32_SINT, offset_of!(Geometry, clip)),
        ];
        let input_layout = device.create_input_layout(&elements, vertex_code.bytes())?;
        let mut sampler = SamplerDesc {
            filter: FILTER_MIN_MAG_MIP_POINT,
            address_u: TEXTURE_ADDRESS_CLAMP,
            address_v: TEXTURE_ADDRESS_CLAMP,
            address_w: TEXTURE_ADDRESS_CLAMP,
            max_lod: FLOAT32_MAX,
            ..SamplerDesc::default()
        };
        let point_sampler = device.create_sampler_state(&sampler)?;
        sampler.filter = FILTER_MIN_MAG_MIP_LINEAR;
        let present_sampler = device.create_sampler_state(&sampler)?;
        let rasterizer = device.create_rasterizer_state(&RasterizerDesc {
            fill_mode: FILL_SOLID,
            cull_mode: CULL_NONE,
            depth_clip_enable: 1,
            scissor_enable: 1,
            ..RasterizerDesc::default()
        })?;

        let water_vertex = device.create_vertex_shader(compile(WATER_SHADER, c"water_vertex", vs_4_0)?.bytes())?;
        let water_shader = |entry| -> Result<PixelShader, Error> { ps(&compile(WATER_SHADER, entry, ps_4_0)?, device) };
        let water_pixel_shaders = [
            water_shader(c"water_order")?,
            water_shader(c"water_start")?,
            water_shader(c"water_jump")?,
            water_shader(c"water_finish")?,
        ];
        // The effect replaces the colour channels and keeps the target alpha.
        let mut water_blend = d3d::BlendDesc::default();
        water_blend.render_target[0].write_mask = COLOR_WRITE_RGB;
        let water_blend_state = device.create_blend_state(&water_blend)?;
        let water_constants = device.create_buffer(&BufferDesc {
            byte_width: core::mem::size_of::<WaterConstants>() as u32,
            usage: USAGE_DYNAMIC,
            bind_flags: BIND_CONSTANT_BUFFER,
            cpu_access_flags: CPU_ACCESS_WRITE,
            ..BufferDesc::default()
        })?;

        Ok(Self {
            device: device.clone(),
            vertex_shader,
            shaders,
            blend_states,
            input_layout,
            sampler: point_sampler,
            present_sampler,
            rasterizer,
            instances: None,
            instance_capacity: 0,
            instance_next: 0,
            state_context: null_mut(),
            bound_shader: null_mut(),
            bound_target: null_mut(),
            bound_viewport: (0, 0),
            blend_bound: false,
            bound_blend: null_mut(),
            bound_factor: 0xff,
            bound_resources: [null_mut(); 5],
            water: Water {
                vertex_shader: water_vertex,
                pixel_shaders: water_pixel_shaders,
                blend_state: water_blend_state,
                constants: water_constants,
                tiles: None,
                tile_capacity: 0,
                area: None,
            },
        })
    }

    /// BGRA source into `target`.
    pub fn copy(&mut self, context: &Context, target: &RenderTargetView, source: &ShaderResourceView,
        background: Option<&ShaderResourceView>, draw: Draw) -> Result<(), Failure> {
        let views = Views { target, source, palette: None, mask: None, background };
        self.copy_impl(context, views, draw, None)
    }

    /// Indexed source (`R8_UINT`) through a 256x1 palette.
    pub fn copy_indexed(&mut self, context: &Context, target: &RenderTargetView, indices: &ShaderResourceView,
        palette: &ShaderResourceView, background: Option<&ShaderResourceView>, draw: Draw) -> Result<(), Failure> {
        let views = Views { target, source: indices, palette: Some(palette), mask: None, background };
        self.copy_impl(context, views, draw, None)
    }

    /// Indexed source with an `R8_UINT` alpha mask over a copy of the target (fixed-point sampling, alpha mask blend).
    pub fn copy_masked_indexed(&mut self, context: &Context, target: &RenderTargetView, indices: &ShaderResourceView,
        palette: &ShaderResourceView, mask: &ShaderResourceView, background: &ShaderResourceView, draw: Draw)
        -> Result<(), Failure> {
        let views = Views { target, source: indices, palette: Some(palette), mask: Some(mask), background: Some(background) };
        let draw = Draw { color_key: None, sampling: Sampling::SglFixedPoint, blend: BlendMode::AlphaMask, ..draw };
        self.copy_impl(context, views, draw, None)
    }

    pub fn copy_impl(&mut self, context: &Context, views: Views, draw: Draw, renderer: Option<RendererSource>)
        -> Result<(), Failure> {
        if renderer.is_none() {
            self.invalidate_renderer_bindings();
        }
        if let Some(prepared) = self.prepare(context, views, draw, renderer)? {
            self.record(context, &[&prepared], renderer.is_some());
        }
        Ok(())
    }

    /// Validates a draw and resolves its shader, resources and constants without touching the pipeline; `Ok(None)`
    /// when nothing is visible.
    pub fn prepare(&self, context: &Context, views: Views, mut draw: Draw, renderer: Option<RendererSource>)
        -> Result<Option<PreparedDraw>, Failure> {
        draw.inputs = Inputs { palette: views.palette.is_some(), mask: views.mask.is_some(), background: views.background.is_some() };
        validate(&draw)?;
        let (texture, target_desc, source_view, target_view, target_resource) = match renderer {
            Some(source) => {
                if source.width == 0 || source.height == 0
                    || (source.format != FORMAT_R8_UINT && source.format != FORMAT_B8G8R8A8_UNORM)
                {
                    return Err(("invalid renderer-owned source metadata", Error::InvalidArg));
                }
                let texture = Texture2DDesc { width: source.width, height: source.height, format: source.format, ..Default::default() };
                let target = Texture2DDesc {
                    width: draw.target_width,
                    height: draw.target_height,
                    format: FORMAT_B8G8R8A8_UNORM,
                    ..Default::default()
                };
                let source_view = ShaderResourceViewDesc { format: source.format, dimension: SRV_DIMENSION_TEXTURE2D, union: [0; 4] };
                let target_view = RenderTargetViewDesc { format: FORMAT_B8G8R8A8_UNORM, dimension: RTV_DIMENSION_TEXTURE2D, union: [0; 3] };
                (texture, target, source_view, target_view, null_mut())
            }
            None => {
                if !same_device(context.device(), &self.device)
                    || !same_device(views.target.device(), &self.device)
                    || !same_device(views.source.device(), &self.device)
                {
                    return Err(("compositor device mismatch", Error::InvalidArg));
                }
                let (Some(source_resource), Some(target_resource)) = (views.source.resource(), views.target.resource())
                else {
                    return Err(("compositor source/target resource identity", Error::InvalidArg));
                };
                if source_resource.as_raw() == target_resource.as_raw() {
                    return Err(("compositor source/target resource identity", Error::InvalidArg));
                }
                let texture = source_resource.texture2d().map_err(|e| ("source texture query", e))?;
                let target_texture = target_resource.texture2d().map_err(|e| ("target texture query", e))?;
                (texture.desc(), target_texture.desc(), views.source.desc(), views.target.desc(), target_resource.as_raw())
            }
        };
        if source_view.dimension != SRV_DIMENSION_TEXTURE2D
            || source_view.union[0] != 0
            || target_view.dimension != RTV_DIMENSION_TEXTURE2D
            || target_view.union[0] != 0
        {
            return Err(("unsupported SRV/RTV view", Error::NotImpl));
        }
        let color = |format| format == FORMAT_R8G8B8A8_UNORM || format == FORMAT_B8G8R8A8_UNORM;
        if let Some(palette) = views.palette {
            if source_view.format != FORMAT_R8_UINT {
                return Err(("unsupported indexed source format", Error::NotImpl));
            }
            if renderer.is_none() {
                if !same_device(palette.device(), &self.device) {
                    return Err(("palette device mismatch", Error::InvalidArg));
                }
                let view = palette.desc();
                if view.dimension != SRV_DIMENSION_TEXTURE2D || view.union[0] != 0 || !color(view.format) {
                    return Err(("unsupported palette view", Error::NotImpl));
                }
                let resource = palette.resource().filter(|r| r.as_raw() != target_resource);
                let resource = resource.ok_or(("palette/target resource identity", Error::InvalidArg))?;
                let desc = resource.texture2d().map_err(|e| ("palette texture query", e))?.desc();
                if desc.width != 256 || desc.height != 1 {
                    return Err(("palette texture dimensions", Error::InvalidArg));
                }
            }
        } else if !color(source_view.format) {
            return Err(("unsupported BGRA source format", Error::NotImpl));
        }
        if !color(target_view.format) {
            return Err(("unsupported target format", Error::NotImpl));
        }
        if draw.target_width != target_desc.width || draw.target_height != target_desc.height {
            return Err(("target dimensions do not match texture", Error::InvalidArg));
        }
        if renderer.is_none() {
            if let Some(background) = views.background {
                let fail = ("background resource validation", Error::InvalidArg);
                if !same_device(background.device(), &self.device) {
                    return Err(fail);
                }
                let resource = background.resource().filter(|r| r.as_raw() != target_resource).ok_or(fail)?;
                let desc = resource.texture2d().map_err(|_| fail)?.desc();
                if desc.width != draw.target_width || desc.height != draw.target_height || desc.format != target_desc.format {
                    return Err(("background texture dimensions/format", Error::InvalidArg));
                }
            }
            if let Some(mask) = views.mask {
                let fail = ("unsupported alpha mask view", Error::InvalidArg);
                let view = mask.desc();
                if !same_device(mask.device(), &self.device)
                    || view.dimension != SRV_DIMENSION_TEXTURE2D
                    || view.union[0] != 0
                    || view.format != FORMAT_R8_UINT
                {
                    return Err(fail);
                }
                let resource = mask.resource().filter(|r| r.as_raw() != target_resource).ok_or(fail)?;
                let desc = resource.texture2d().map_err(|_| fail)?.desc();
                if desc.width != texture.width || desc.height != texture.height {
                    return Err(("alpha mask dimensions do not match source", Error::InvalidArg));
                }
            }
        }
        let Some(plan) = plan(&draw, SourceSize { width: texture.width, height: texture.height })? else {
            return Ok(None);
        };
        let (blend_state, blend_factor) = match plan.blend {
            Some((mode, factor)) => (self.blend_states[mode as usize].as_raw(), factor),
            None => (null_mut(), 0xff),
        };
        let source = views.source.as_raw();
        let palette = views.palette.map_or(null_mut(), |v| v.as_raw());
        let indexed = views.palette.is_some();
        Ok(Some(PreparedDraw {
            target: views.target.as_raw(),
            target_width: draw.target_width,
            target_height: draw.target_height,
            clip: plan.clip,
            pixel_shader: self.shaders[plan.shader as usize].as_raw(),
            blend_state,
            blend_factor,
            resources: [
                if indexed { null_mut() } else { source },
                if indexed { source } else { null_mut() },
                palette,
                views.background.map_or(null_mut(), |v| v.as_raw()),
                views.mask.map_or(null_mut(), |v| v.as_raw()),
            ],
            geometry: plan.geometry,
            clip_in_shader: false,
        }))
    }

    /// Records prepared draws in order: their constants go into the instance ring with one map, and every [`runs`] entry
    /// becomes one instanced call. Renderer-owned draws keep their bindings cached; other draws unbind their shader
    /// resources afterwards.
    pub fn record(&mut self, context: &Context, draws: &[&PreparedDraw], renderer_owned: bool) {
        let Ok(count) = u32::try_from(draws.len()) else { return };
        if count == 0 {
            return;
        }
        if let Some(capacity) = grown_capacity(self.instance_capacity, count, MIN_INSTANCES) {
            let Some(byte_width) = capacity.checked_mul(INSTANCE_SIZE) else { return };
            let desc = BufferDesc {
                byte_width,
                usage: USAGE_DYNAMIC,
                bind_flags: BIND_VERTEX_BUFFER,
                cpu_access_flags: CPU_ACCESS_WRITE,
                ..BufferDesc::default()
            };
            let Ok(buffer) = self.device.create_buffer(&desc) else { return };
            self.instances = Some(buffer);
            self.instance_capacity = capacity;
            self.instance_next = capacity;
            // The new buffer still has to be bound.
            self.state_context = null_mut();
        }
        let Some(instances) = self.instances.as_ref().map(Buffer::as_raw) else { return };
        // Append to the ring without waiting for the GPU; start over (discarding the old contents) when it is full.
        let wrap = self.instance_next + count > self.instance_capacity;
        let Ok(mapped) = context.map(instances, if wrap { MAP_WRITE_DISCARD } else { MAP_WRITE_NO_OVERWRITE }) else {
            return;
        };
        if wrap {
            self.instance_next = 0;
        }
        let first = self.instance_next;
        // SAFETY: the mapped buffer holds `instance_capacity` instances and `first + count` fits.
        unsafe {
            let output = (mapped.data as *mut u8).add(first as usize * INSTANCE_SIZE as usize);
            for (index, draw) in draws.iter().enumerate() {
                core::ptr::copy_nonoverlapping(
                    (&draw.geometry as *const Geometry).cast::<u8>(),
                    output.add(index * INSTANCE_SIZE as usize),
                    INSTANCE_SIZE as usize,
                );
            }
        }
        context.unmap(instances);
        self.instance_next += count;

        if !renderer_owned || self.state_context != context.as_raw() {
            context.rs_set_state(self.rasterizer.as_raw());
            context.om_set_blend_state(null_mut(), None);
            context.ia_set_input_layout(self.input_layout.as_raw());
            context.ia_set_vertex_buffer(instances, INSTANCE_SIZE);
            context.ia_set_primitive_topology(PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.vs_set_shader(self.vertex_shader.as_raw());
            context.gs_set_shader(null_mut());
            context.hs_set_shader(null_mut());
            context.ds_set_shader(null_mut());
            context.ps_set_samplers(0, &[self.sampler.as_raw(), self.present_sampler.as_raw()]);
            self.state_context = if renderer_owned { context.as_raw() } else { null_mut() };
            self.bound_shader = null_mut();
            self.bound_target = null_mut();
            self.bound_viewport = (0, 0);
            self.blend_bound = true;
            self.bound_blend = null_mut();
            self.bound_factor = 0xff;
        }
        for (start, end, scissor) in runs(draws) {
            let draw = draws[start];
            if self.bound_target != draw.target {
                context.om_set_render_target(draw.target);
                self.bound_target = draw.target;
                self.bound_resources = [UNKNOWN; 5];
            }
            if self.bound_viewport != (draw.target_width, draw.target_height) {
                context.rs_set_viewport(&Viewport {
                    width: draw.target_width as f32,
                    height: draw.target_height as f32,
                    max_depth: 1.0,
                    ..Viewport::default()
                });
                self.bound_viewport = (draw.target_width, draw.target_height);
            }
            context.rs_set_scissor_rect(&d3d::Rect { left: scissor.left, top: scissor.top, right: scissor.right, bottom: scissor.bottom });
            if !self.blend_bound
                || self.bound_blend != draw.blend_state
                || (!draw.blend_state.is_null() && self.bound_factor != draw.blend_factor)
            {
                let factor = draw.blend_factor as f32 / 255.0;
                context.om_set_blend_state(draw.blend_state, Some(&[factor; 4]));
                self.bound_blend = draw.blend_state;
                self.bound_factor = draw.blend_factor;
                self.blend_bound = true;
            }
            if self.bound_shader != draw.pixel_shader {
                context.ps_set_shader(draw.pixel_shader);
                self.bound_shader = draw.pixel_shader;
            }
            if self.bound_resources != draw.resources {
                context.ps_set_shader_resources(0, &draw.resources);
                self.bound_resources = draw.resources;
            }
            // Draws of one call are rasterized and blended in instance order, as separate calls would be.
            context.draw_instanced(6, (end - start) as u32, 0, first + start as u32);
        }
        if !renderer_owned {
            context.ps_set_shader_resources(0, &[null_mut(); 5]);
            self.invalidate_renderer_bindings();
        }
    }

    /// Call after binding or unbinding pipeline state outside the compositor.
    pub fn invalidate_renderer_bindings(&mut self) {
        self.state_context = null_mut();
        self.bound_shader = null_mut();
        self.bound_target = null_mut();
        self.bound_viewport = (0, 0);
        self.blend_bound = false;
        self.bound_resources = [null_mut(); 5];
    }

    fn water_texture(&self, width: u32, height: u32, format: u32, target: bool) -> Result<WaterTexture, Error> {
        let texture = self.device.create_texture2d(&Texture2DDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format,
            sample_count: 1,
            usage: USAGE_DEFAULT,
            bind_flags: BIND_SHADER_RESOURCE | if target { BIND_RENDER_TARGET } else { 0 },
            ..Texture2DDesc::default()
        })?;
        let view = self.device.create_shader_resource_view(texture.as_raw(), None)?;
        let target = if target { Some(self.device.create_render_target_view(texture.as_raw())?) } else { None };
        Ok(WaterTexture { _texture: texture, view, target })
    }

    fn reserve_water_area(&mut self, width: u32, height: u32) -> Result<(), Error> {
        let (current_width, current_height) = self.water.area.as_ref().map_or((0, 0), |a| (a.width, a.height));
        if width <= current_width && height <= current_height {
            return Ok(());
        }
        let (width, height) = (water_texture_size(current_width, width), water_texture_size(current_height, height));
        let area = WaterTextures {
            width,
            height,
            heights: self.water_texture(width, height, FORMAT_R8_UINT, false)?,
            order: self.water_texture(width, height, FORMAT_R32_UINT, true)?,
            states: [
                self.water_texture(width, height, FORMAT_R32G32_UINT, true)?,
                self.water_texture(width, height, FORMAT_R32G32_UINT, true)?,
            ],
        };
        self.water.area = Some(area);
        Ok(())
    }

    fn set_water_output(&self, context: &Context, water: &WaterArea, origin: (i32, i32), size: (u32, u32))
        -> Result<(), Error> {
        let constants = self.water.constants.as_raw();
        let mapped = context.map(constants, MAP_WRITE_DISCARD)?;
        let values = WaterConstants {
            area: [water.area.left, water.area.top, water.area.right, water.area.bottom],
            limit: [water.limit_width as i32, water.limit_height as i32, 0, 0],
            output: [origin.0, origin.1, size.0 as i32, size.1 as i32],
        };
        // SAFETY: the constant buffer is sizeof(WaterConstants) bytes.
        unsafe { (mapped.data as *mut WaterConstants).write_unaligned(values) };
        context.unmap(constants);
        context.rs_set_viewport(&Viewport { width: size.0 as f32, height: size.1 as f32, max_depth: 1.0, ..Viewport::default() });
        context.rs_set_scissor_rect(&d3d::Rect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 });
        Ok(())
    }

    fn water_pass(&self, context: &Context, shader: &PixelShader, target: *mut c_void, source: *mut c_void,
        order: *mut c_void, state: *mut c_void, vertices: u32) {
        let (Some((_, tiles)), Some(area)) = (&self.water.tiles, &self.water.area) else { return };
        context.ps_set_shader_resources(0, &[null_mut(); 5]);
        context.om_set_render_target(target);
        context.ps_set_shader_resources(0, &[tiles.as_raw(), source, area.heights.view.as_raw(), order, state]);
        context.ps_set_shader(shader.as_raw());
        context.draw(vertices, 0);
    }

    /// Records the water effect with its own pipeline state and leaves no shader resources bound.
    pub fn draw_water(&mut self, context: &Context, draw: &WaterDraw) -> Result<(), Error> {
        let water = WaterArea { tile_count: draw.tiles.len().try_into().unwrap_or(u32::MAX), ..draw.area };
        if !water_valid(&water) {
            return Err(Error::InvalidArg);
        }
        let (area_width, area_height) = ((water.area.right - water.area.left) as u32, (water.area.bottom - water.area.top) as u32);
        let needed = area_height as u64 * water.height_pitch as u64 + area_width as u64 + 1;
        if (draw.heights.len() as u64) < needed {
            return Err(Error::InvalidArg);
        }
        self.reserve_water_area(area_width + 1, area_height + 1)?;
        if let Some(capacity) = grown_capacity(self.water.tile_capacity, water.tile_count, MIN_WATER_TILES) {
            let buffer = self.device.create_buffer(&BufferDesc {
                byte_width: capacity * 16,
                usage: USAGE_DYNAMIC,
                bind_flags: BIND_SHADER_RESOURCE,
                cpu_access_flags: CPU_ACCESS_WRITE,
                ..BufferDesc::default()
            })?;
            let view = self.device.create_shader_resource_view(
                buffer.as_raw(),
                Some(&ShaderResourceViewDesc {
                    format: FORMAT_R32G32B32A32_SINT,
                    dimension: SRV_DIMENSION_BUFFER,
                    union: [0, capacity, 0, 0],
                }),
            )?;
            self.water.tiles = Some((buffer, view));
            self.water.tile_capacity = capacity;
        }
        let (Some((tile_buffer, tile_view)), Some(area)) = (&self.water.tiles, &self.water.area) else {
            return Err(Error::Fail);
        };
        let (tile_buffer, tile_view) = (tile_buffer.as_raw(), tile_view.as_raw());
        let (area_size, heights_texture) = ((area.width, area.height), area.heights._texture.as_raw());
        let order = (area.order.target.as_ref().map_or(null_mut(), |t| t.as_raw()), area.order.view.as_raw());
        let states = [
            (area.states[0].target.as_ref().map_or(null_mut(), |t| t.as_raw()), area.states[0].view.as_raw()),
            (area.states[1].target.as_ref().map_or(null_mut(), |t| t.as_raw()), area.states[1].view.as_raw()),
        ];

        let mapped = context.map(tile_buffer, MAP_WRITE_DISCARD)?;
        // SAFETY: the buffer holds `tile_capacity` >= tile_count entries of four i32.
        unsafe {
            let tiles = mapped.data as *mut [i32; 4];
            for (index, tile) in draw.tiles.iter().enumerate() {
                tiles.add(index).write_unaligned([tile.left, tile.top, tile.right, tile.bottom]);
            }
        }
        context.unmap(tile_buffer);
        let pixels = water_pixels(draw.tiles);

        self.set_water_output(context, &water, (water.area.left, water.area.top), area_size)?;
        let region = Box3 { right: area_width + 1, bottom: area_height + 1, back: 1, ..Box3::default() };
        // SAFETY: `heights` covers area_height + 1 rows of the pitch up to column area_width (checked above).
        unsafe { context.update_subresource(heights_texture, Some(&region), draw.heights.as_ptr().cast(), water.height_pitch) };
        context.clear_render_target_view(order.0, &[0.0; 4]);

        context.ps_set_shader_resources(0, &[null_mut(); 5]);
        context.rs_set_state(self.rasterizer.as_raw());
        context.om_set_blend_state(null_mut(), None);
        context.ia_set_input_layout(null_mut());
        context.ia_set_primitive_topology(PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.vs_set_shader(self.water.vertex_shader.as_raw());
        context.gs_set_shader(null_mut());
        context.hs_set_shader(null_mut());
        context.ds_set_shader(null_mut());
        let constants = self.water.constants.as_raw();
        context.vs_set_constant_buffers(0, &[constants]);
        context.ps_set_constant_buffers(0, &[constants]);
        context.vs_set_shader_resources(0, &[tile_view]);
        let vertices = water.tile_count * 6;
        let source = draw.source.as_raw();
        let [order_shader, start_shader, jump_shader, finish_shader] = &self.water.pixel_shaders;
        self.water_pass(context, order_shader, order.0, source, null_mut(), null_mut(), vertices);
        self.water_pass(context, start_shader, states[0].0, source, order.1, null_mut(), vertices);
        let mut current = 0;
        for _ in 0..water_jumps(pixels) {
            self.water_pass(context, jump_shader, states[current ^ 1].0, source, null_mut(), states[current].1, vertices);
            current ^= 1;
        }
        let output = self.set_water_output(context, &water, (0, 0), (water.target_width, water.target_height));
        if output.is_ok() {
            context.om_set_blend_state(self.water.blend_state.as_raw(), None);
            self.water_pass(context, finish_shader, draw.target.as_raw(), source, null_mut(), states[current].1, vertices);
        }
        context.vs_set_shader_resources(0, &[null_mut()]);
        context.ps_set_shader_resources(0, &[null_mut(); 5]);
        if output.is_ok() {
            context.om_set_blend_state(null_mut(), None);
        }
        self.invalidate_renderer_bindings();
        output
    }
}
