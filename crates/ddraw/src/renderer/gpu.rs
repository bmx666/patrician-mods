//! Direct3D 11 side of the surface renderer (spec/ddraw.md §4): the device, one texture set per game surface, CPU / GPU
//! transfers, queued draws through the compositor, and the water effect.

use super::*;
use crate::compositor::gpu::{Compositor, RendererSource, Views, WaterDraw};
use crate::compositor::{Draw, Failure, Inputs, Rect, WaterArea};
use crate::config::{DisplayMode, DisplaySize};
use crate::d3d::*;
use crate::presentation::gpu::Presentation;
use std::collections::HashMap;
use std::path::Path;

#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
}

fn ticks() -> i64 {
    let mut value = 0;
    // SAFETY: writes one i64.
    unsafe { QueryPerformanceCounter(&mut value) };
    value
}

fn texture_format(format: ImageFormat) -> u32 {
    if format == ImageFormat::Indexed8 {
        FORMAT_R8_UINT
    } else {
        FORMAT_B8G8R8A8_UNORM
    }
}

fn box3(region: Clip) -> Box3 {
    Box3 {
        left: region.left as u32,
        top: region.top as u32,
        front: 0,
        right: region.right as u32,
        bottom: region.bottom as u32,
        back: 1,
    }
}

/// Copies `region` of `source` to the same position of `target`.
fn copy_region(context: &Context, target: *mut c_void, source: *mut c_void, region: Clip) {
    context.copy_subresource_region(target, region.left as u32, region.top as u32, source, &box3(region));
}

/// A shader-readable texture.
struct Readable {
    texture: Texture2D,
    view: ShaderResourceView,
}

/// The textures of one game surface. BGRA surfaces are render targets with a staging copy for readback; indexed ones
/// have a 256x1 palette.
struct Surface {
    desc: Texture2DDesc,
    texture: Texture2D,
    view: ShaderResourceView,
    target: Option<RenderTargetView>,
    staging: Option<Texture2D>,
    /// Target pixels under blended draws (exact blending) and the water effect's source.
    background: Option<Readable>,
    /// Source pixels of a self-copy. Separate from `background`: the background copies of queued draws are recorded
    /// when the queue is flushed and would overwrite a snapshot that a queued self-copy still reads.
    snapshot: Option<Readable>,
    palette: Option<Readable>,
    cpu_needs_upload: bool,
    cpu_needs_readback: bool,
    palette_needs_upload: bool,
    /// Bounds of the GPU writes not yet copied to the CPU pixels; readback copies only this region.
    gpu_dirty: Clip,
}

struct Gpu {
    device: Device,
    context: Context,
    compositor: Compositor,
    queue: Queue,
    /// The target the last recorded draw left bound; null when none is.
    bound_target: *mut c_void,
}

impl Gpu {
    /// A shader-readable texture of `desc`'s size and format.
    fn readable(&self, desc: &Texture2DDesc) -> Result<Readable, Error> {
        let texture = self.device.create_texture2d(&Texture2DDesc { bind_flags: BIND_SHADER_RESOURCE, ..*desc })?;
        let view = self.device.create_shader_resource_view(texture.as_raw(), None)?;
        Ok(Readable { texture, view })
    }

    fn create_surface(&self, image: &DecodedImage) -> Result<Surface, Error> {
        let indexed = image.format == ImageFormat::Indexed8;
        let desc = Texture2DDesc {
            width: image.width,
            height: image.height,
            mip_levels: 1,
            array_size: 1,
            format: texture_format(image.format),
            sample_count: 1,
            usage: USAGE_DEFAULT,
            bind_flags: BIND_SHADER_RESOURCE | if indexed { 0 } else { BIND_RENDER_TARGET },
            ..Texture2DDesc::default()
        };
        let texture = self.device.create_texture2d(&desc)?;
        let view = self.device.create_shader_resource_view(texture.as_raw(), None)?;
        let (mut target, mut staging, mut palette) = (None, None, None);
        if indexed {
            palette = Some(self.readable(&Texture2DDesc { width: 256, height: 1, format: FORMAT_B8G8R8A8_UNORM, ..desc })?);
        } else {
            target = Some(self.device.create_render_target_view(texture.as_raw())?);
            staging = Some(self.device.create_texture2d(&Texture2DDesc {
                usage: USAGE_STAGING,
                bind_flags: 0,
                cpu_access_flags: CPU_ACCESS_READ,
                ..desc
            })?);
        }
        Ok(Surface {
            desc,
            texture,
            view,
            target,
            staging,
            background: None,
            snapshot: None,
            palette,
            cpu_needs_upload: true,
            cpu_needs_readback: false,
            palette_needs_upload: true,
            gpu_dirty: Clip::default(),
        })
    }

    /// Unbinds the render target; binding a bound render target as a shader resource would silently null the input.
    fn unbind_target(&mut self) {
        self.context.om_unbind_render_targets();
        self.bound_target = null_mut();
        self.compositor.invalidate_renderer_bindings();
    }

    /// Records the queued draws layer by layer: first the background copies of the layer's blended draws, then its
    /// draws, grouped into as few calls as possible. Must run before anything else reads or writes the queued resources.
    fn flush(&mut self) {
        if self.queue.is_empty() {
            self.queue.clear();
            return;
        }
        let ranges = self.queue.sort();
        let mut draws = Vec::with_capacity(self.queue.len());
        for (start, end) in ranges {
            match self.queue.copies(start, end) {
                Copies::None => {}
                Copies::Each => {
                    for queued in self.queue.ordered(start, end).filter(|q| !q.background.is_null()) {
                        copy_region(&self.context, queued.background, queued.texture, queued.copy);
                    }
                }
                Copies::Merged { background, texture, bounds } => copy_region(&self.context, background, texture, bounds),
            }
            draws.clear();
            draws.extend(self.queue.ordered(start, end).map(|q| &q.draw));
            self.compositor.record(&self.context, &draws, true);
        }
        drop(draws);
        self.bound_target = self.queue.clear();
    }

    /// Uploads the CPU pixels / palette the GPU copy lacks. Queued draws may read or write the textures; they were
    /// submitted before the upload. The caller has checked that `image` holds its rows.
    fn upload(&mut self, surface: &mut Surface, image: &DecodedImage, counters: &mut FrameCounters) -> Result<(), Error> {
        let palette = surface.palette.as_ref().filter(|_| surface.palette_needs_upload && !image.palette.is_empty());
        if surface.cpu_needs_upload || palette.is_some() {
            self.flush();
        }
        if surface.cpu_needs_upload {
            let started = ticks();
            let (pixels, pitch) = as_bgra(image)?;
            // SAFETY: `pixels` holds `height` rows of `pitch` bytes of the texture's size and format.
            unsafe { self.context.update_subresource(surface.texture.as_raw(), None, pixels.as_ptr().cast(), pitch) };
            counters.uploads += 1;
            counters.transfer_bytes += pitch as u64 * image.height as u64;
            counters.upload_ticks += ticks() - started;
            surface.cpu_needs_upload = false;
            surface.cpu_needs_readback = false;
            surface.gpu_dirty = Clip::default();
        }
        if let Some(palette) = palette {
            if image.palette.len() != 1024 {
                return Err(Error::InvalidArg);
            }
            // SAFETY: 256 BGRA entries for the 256x1 palette texture.
            unsafe { self.context.update_subresource(palette.texture.as_raw(), None, image.palette.as_ptr().cast(), 1024) };
            surface.palette_needs_upload = false;
        }
        Ok(())
    }
}

/// The game's surfaces on the GPU, keyed by the game's texture address.
pub struct SurfaceRenderer {
    gpu: Option<Gpu>,
    init_failure_stage: &'static str,
    surfaces: HashMap<usize, Surface>,
    counters: FrameCounters,
    presentation: Presentation,
    /// Exact blending (the default) copies the target under translucent draws and reproduces the original integer
    /// formulas; otherwise hardware blend states combine the draws with the target without the copies.
    exact_blend: bool,
}

impl Default for SurfaceRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceRenderer {
    pub fn new() -> Self {
        Self { gpu: None, init_failure_stage: "", surfaces: HashMap::new(), counters: FrameCounters::default(),
            presentation: Presentation::new(), exact_blend: true }
    }

    /// Creates the device and the compositor once.
    pub fn initialize(&mut self) -> Result<(), Error> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let (device, context) = create_device().inspect_err(|_| {
            self.init_failure_stage = "creating the Direct3D 11 device (feature level 10_0 or higher)";
        })?;
        let compositor = Compositor::new(&device).inspect_err(|error| {
            self.init_failure_stage = if *error == Error::Win32(126) {
                "loading d3dcompiler_47/46/43.dll"
            } else {
                "compiling or creating the shaders"
            };
        })?;
        self.gpu = Some(Gpu { device, context, compositor, queue: Queue::new(), bound_target: null_mut() });
        Ok(())
    }

    /// Step of the last failed [`Self::initialize`], for the error message.
    pub fn init_failure_stage(&self) -> &'static str {
        self.init_failure_stage
    }

    /// Creates the textures of a new surface; a known one must keep its size and format.
    fn ensure_surface(&mut self, id: usize, image: &DecodedImage) -> Result<(), Error> {
        if let Some(surface) = self.surfaces.get(&id) {
            let desc = &surface.desc;
            let same = (desc.width, desc.height, desc.format) == (image.width, image.height, texture_format(image.format));
            return if same { Ok(()) } else { Err(Error::InvalidArg) };
        }
        let surface = self.gpu.as_ref().ok_or(Error::Fail)?.create_surface(image)?;
        self.surfaces.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        self.surfaces.insert(id, surface);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, source_id: usize, source: &DecodedImage, target_id: usize, target: &DecodedImage,
        source_rect: Rect, target_rect: Rect, clip: Clip, key: Option<u32>, blend: BlendMode, modulation_color: u32,
        sampling: Sampling) -> Result<(), Failure> {
        self.draw_impl(source_id, source, None, target_id, target, source_rect, target_rect, clip, key, blend,
            modulation_color, sampling, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_masked(&mut self, source_id: usize, source: &DecodedImage, mask_id: usize, mask: &DecodedImage,
        target_id: usize, target: &DecodedImage, source_rect: Rect, target_rect: Rect, clip: Clip, modulation_color: u32)
        -> Result<(), Failure> {
        self.draw_impl(source_id, source, Some((mask_id, mask)), target_id, target, source_rect, target_rect, clip, None,
            BlendMode::AlphaMask, modulation_color, Sampling::SglFixedPoint, false)
    }

    /// Opaque copy of a region of a surface onto the same surface, as from its pixels before the call (regions may
    /// overlap), without a CPU readback.
    pub fn copy_within(&mut self, id: usize, image: &DecodedImage, source_rect: Rect, target_rect: Rect, clip: Clip)
        -> Result<(), Failure> {
        self.draw_impl(id, image, None, id, image, source_rect, target_rect, clip, None, BlendMode::Opaque, 0xffff_ffff,
            Sampling::SglFixedPoint, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_impl(&mut self, source_id: usize, source: &DecodedImage, mask: Option<(usize, &DecodedImage)>,
        target_id: usize, target: &DecodedImage, source_rect: Rect, target_rect: Rect, clip: Clip, key: Option<u32>,
        blend: BlendMode, modulation_color: u32, sampling: Sampling, self_copy: bool) -> Result<(), Failure> {
        if !draw_valid(source_id, source, mask, target_id, target, key, blend, self_copy) {
            return Err(("argument validation", Error::InvalidArg));
        }
        self.initialize().map_err(|e| ("D3D11 initialization", e))?;
        self.ensure_surface(source_id, source).map_err(|e| ("source surface creation", e))?;
        if let Some((mask_id, mask)) = mask {
            self.ensure_surface(mask_id, mask).map_err(|e| ("mask surface creation", e))?;
        }
        self.ensure_surface(target_id, target).map_err(|e| ("destination surface creation", e))?;
        let Self { gpu, surfaces, counters, exact_blend, .. } = self;
        let gpu = gpu.as_mut().ok_or(("D3D11 initialization", Error::Fail))?;
        let missing = Error::Fail;
        let texture = |surfaces: &HashMap<usize, Surface>, id: usize| surfaces.get(&id).map_or(null_mut(), |s| s.texture.as_raw());
        let destination = texture(surfaces, target_id);
        // Queued draws belong to one target; recording them before switching keeps the GPU order intact.
        if !gpu.queue.target().is_null() && gpu.queue.target() != destination {
            gpu.flush();
        }
        // The last recorded draw leaves its target bound. Unbind it only when this draw reads it; re-binding per draw
        // costs driver time. A self-copy reads its snapshot, not the bound target.
        if !self_copy
            && !gpu.bound_target.is_null()
            && (gpu.bound_target == texture(surfaces, source_id)
                || mask.is_some_and(|(id, _)| gpu.bound_target == texture(surfaces, id)))
        {
            gpu.unbind_target();
        }
        let surface = surfaces.get_mut(&source_id).ok_or(("source texture upload", missing))?;
        gpu.upload(surface, source, counters).map_err(|e| ("source texture upload", e))?;
        if let Some((mask_id, mask)) = mask {
            let surface = surfaces.get_mut(&mask_id).ok_or(("mask texture upload", missing))?;
            gpu.upload(surface, mask, counters).map_err(|e| ("mask texture upload", e))?;
        }
        let dst = surfaces.get_mut(&target_id).ok_or(("destination texture upload", missing))?;
        gpu.upload(dst, target, counters).map_err(|e| ("destination texture upload", e))?;

        let (width, height) = (coordinate(target.width), coordinate(target.height));
        let written = written(target_rect, clip, width, height);
        let writes = !is_empty(written);
        // Only exact blending reads the target through a background copy; hardware blending reads it in place.
        let copies_background = blend != BlendMode::Opaque && *exact_blend;
        if copies_background && dst.background.is_none() {
            dst.background = Some(gpu.readable(&dst.desc).map_err(|e| ("alpha background allocation", e))?);
        }
        if self_copy {
            // The draw reads a snapshot of its source pixels taken after the queued draws, which may write them.
            if dst.snapshot.is_none() {
                dst.snapshot = Some(gpu.readable(&dst.desc).map_err(|e| ("self-copy snapshot allocation", e))?);
            }
            gpu.flush();
            let read = snapshot_region(source_rect, width, height);
            if let (false, Some(snapshot)) = (is_empty(read), &dst.snapshot) {
                copy_region(&gpu.context, snapshot.texture.as_raw(), dst.texture.as_raw(), read);
            }
        }

        let shared = &*surfaces;
        let (Some(src), Some(dst)) = (shared.get(&source_id), shared.get(&target_id)) else {
            return Err(("compositor draw", missing));
        };
        let mask_view = match mask {
            Some((id, _)) => Some(&shared.get(&id).ok_or(("compositor draw", missing))?.view),
            None => None,
        };
        let source_view = if self_copy { dst.snapshot.as_ref().map(|s| &s.view) } else { Some(&src.view) };
        let (Some(source_view), Some(target_view)) = (source_view, dst.target.as_ref()) else {
            return Err(("compositor draw", Error::InvalidArg));
        };
        let indexed = source.format == ImageFormat::Indexed8;
        let views = Views {
            target: target_view,
            source: source_view,
            palette: if indexed { src.palette.as_ref().map(|p| &p.view) } else { None },
            mask: mask_view,
            background: if copies_background { dst.background.as_ref().map(|b| &b.view) } else { None },
        };
        let draw = Draw {
            target_width: target.width,
            target_height: target.height,
            source_rect,
            destination_rect: target_rect,
            clip,
            color_key: key,
            sampling,
            modulation_color,
            blend,
            inputs: Inputs::default(),
        };
        let renderer_source = RendererSource { width: source.width, height: source.height, format: texture_format(source.format) };
        let prepared = gpu.compositor.prepare(&gpu.context, views, draw, Some(renderer_source))?;
        counters.draws += 1;
        if let Some(mut draw) = prepared {
            draw.clip_in_shader = clip_in_shader(target_rect, written, sampling, width, height);
            let background = match &dst.background {
                Some(background) if copies_background && writes => background.texture.as_raw(),
                _ => null_mut(),
            };
            let layer = if writes {
                gpu.queue.assign_layer(dst.desc.width, dst.desc.height, written).map_err(|e| ("compositor draw", e))?
            } else {
                0
            };
            let pending = Pending {
                draw,
                texture: dst.texture.as_raw(),
                background,
                copy: if background.is_null() { Clip::default() } else { written },
                written: if writes { written } else { Clip::default() },
                layer,
            };
            gpu.queue.push(pending).map_err(|e| ("compositor draw", e))?;
            if gpu.queue.len() >= QUEUE_LIMIT {
                gpu.flush();
            }
        }
        let Some(dst) = surfaces.get_mut(&target_id) else { return Ok(()) };
        if writes {
            dst.gpu_dirty = union(dst.gpu_dirty, written);
        }
        dst.cpu_needs_upload = false;
        dst.cpu_needs_readback = true;
        Ok(())
    }

    /// Applies the city water effect ([`WaterDraw`]) to distinct tiles of a BGRA surface on the GPU. Like any draw, this
    /// leaves the CPU pixels of the tiles stale. `heights` starts at the height byte of pixel (area.left, area.top).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_water(&mut self, id: usize, image: &DecodedImage, tiles: &[Clip], area: Clip, heights: &[u8],
        height_pitch: u32, limit_width: u32, limit_height: u32) -> Result<(), Error> {
        if !water_args_valid(id, image, tiles.len(), heights.len(), area, (limit_width, limit_height)) {
            return Err(Error::InvalidArg);
        }
        self.initialize()?;
        self.ensure_surface(id, image)?;
        let Self { gpu, surfaces, counters, .. } = self;
        let gpu = gpu.as_mut().ok_or(Error::Fail)?;
        let surface = surfaces.get_mut(&id).ok_or(Error::Fail)?;
        if surface.target.is_none() {
            return Err(Error::InvalidArg);
        }
        if surface.background.is_none() {
            surface.background = Some(gpu.readable(&surface.desc)?);
        }
        // Queued draws, which may write or read this surface, come before the effect.
        gpu.flush();
        gpu.upload(surface, image, counters)?;
        let read = water_read(area, limit_width, limit_height, image.width, image.height).ok_or(Error::InvalidArg)?;
        let (Some(target), Some(background)) = (&surface.target, &surface.background) else {
            return Err(Error::InvalidArg);
        };
        copy_region(&gpu.context, background.texture.as_raw(), surface.texture.as_raw(), read);
        let draw = WaterDraw {
            target,
            source: &background.view,
            tiles,
            area: WaterArea {
                target_width: image.width,
                target_height: image.height,
                tile_count: 0,
                area,
                height_pitch,
                limit_width: limit_width.min(image.width),
                limit_height: limit_height.min(image.height),
            },
            heights,
        };
        gpu.compositor.draw_water(&gpu.context, &draw)?;
        gpu.bound_target = surface.texture.as_raw();
        counters.draws += 1;
        surface.gpu_dirty = union(surface.gpu_dirty, area);
        surface.cpu_needs_upload = false;
        surface.cpu_needs_readback = true;
        Ok(())
    }

    /// Copies the GPU-written pixels of a surface back to its BGRA / BGR image.
    pub fn synchronize_to_cpu(&mut self, id: usize, image: &mut DecodedImage) -> Result<(), Error> {
        if id == 0 {
            return Err(Error::InvalidArg);
        }
        let Self { gpu, surfaces, counters, .. } = self;
        let Some(surface) = surfaces.get_mut(&id) else { return Ok(()) };
        if !surface.cpu_needs_readback || surface.cpu_needs_upload {
            return Ok(());
        }
        let gpu = gpu.as_mut().ok_or(Error::InvalidArg)?;
        if gpu.queue.target() == surface.texture.as_raw() {
            gpu.flush();
        }
        let Some(staging) = surface.staging.as_ref().map(Texture2D::as_raw) else { return Err(Error::InvalidArg) };
        if !matches!(image.format, ImageFormat::Bgra32 | ImageFormat::Bgr24) || !image_valid(image) {
            return Err(Error::InvalidArg);
        }
        let dirty = surface.gpu_dirty;
        if is_empty(dirty) || dirty.right > coordinate(image.width) || dirty.bottom > coordinate(image.height) {
            surface.cpu_needs_readback = false;
            surface.gpu_dirty = Clip::default();
            return Ok(());
        }
        let started = ticks();
        gpu.unbind_target();
        gpu.context.ps_set_shader_resources(0, &[null_mut(); 5]);
        copy_region(&gpu.context, staging, surface.texture.as_raw(), dirty);
        read_staging(&gpu.context, staging, image, dirty)?;
        counters.readbacks += 1;
        counters.transfer_bytes += (dirty.right - dirty.left) as u64 * 4 * (dirty.bottom - dirty.top) as u64;
        counters.readback_ticks += ticks() - started;
        surface.gpu_dirty = Clip::default();
        surface.cpu_needs_upload = false;
        surface.cpu_needs_readback = false;
        Ok(())
    }

    /// True when the GPU copy of a surface is newer than its CPU pixels, so CPU access would need a readback.
    pub fn gpu_holds_newer_pixels(&self, id: usize) -> bool {
        self.surfaces.get(&id).is_some_and(|s| s.cpu_needs_readback && !s.cpu_needs_upload)
    }

    /// Readback for CPU work confined to a known region of a GPU-current BGRA surface: copies the region's GPU-written
    /// pixels to the CPU without changing which copy is authoritative for the rest of the surface.
    pub fn synchronize_region_to_cpu(&mut self, id: usize, image: &mut DecodedImage, region: Clip) -> Result<(), Error> {
        let Self { gpu, surfaces, counters, .. } = self;
        let Some(surface) = surfaces.get_mut(&id) else { return Ok(()) };
        if !surface.cpu_needs_readback || surface.cpu_needs_upload {
            return Ok(());
        }
        let gpu = gpu.as_mut().ok_or(Error::InvalidArg)?;
        if gpu.queue.target() == surface.texture.as_raw() {
            gpu.flush();
        }
        let Some(staging) = surface.staging.as_ref().map(Texture2D::as_raw) else { return Err(Error::InvalidArg) };
        if image.format != ImageFormat::Bgra32 || !image_valid(image) {
            return Err(Error::InvalidArg);
        }
        let bounds = Clip { left: 0, top: 0, right: coordinate(image.width), bottom: coordinate(image.height) };
        let region = intersect(intersect(region, surface.gpu_dirty), bounds);
        if is_empty(region) {
            return Ok(());
        }
        let started = ticks();
        copy_region(&gpu.context, staging, surface.texture.as_raw(), region);
        read_staging(&gpu.context, staging, image, region)?;
        counters.readbacks += 1;
        counters.transfer_bytes += (region.right - region.left) as u64 * 4 * (region.bottom - region.top) as u64;
        counters.readback_ticks += ticks() - started;
        Ok(())
    }

    /// Upload for CPU work confined to a known region of a GPU-current BGRA surface: copies the region's CPU pixels to
    /// the GPU without changing which copy is authoritative for the rest of the surface.
    pub fn upload_region(&mut self, id: usize, image: &DecodedImage, region: Clip) -> Result<(), Error> {
        let Self { gpu, surfaces, counters, .. } = self;
        let Some(surface) = surfaces.get(&id) else { return Ok(()) };
        if surface.cpu_needs_upload {
            return Ok(());
        }
        let gpu = gpu.as_mut().ok_or(Error::InvalidArg)?;
        gpu.flush();
        if image.format != ImageFormat::Bgra32 || !image_valid(image) {
            return Err(Error::InvalidArg);
        }
        let bounds = Clip { left: 0, top: 0, right: coordinate(image.width), bottom: coordinate(image.height) };
        let region = intersect(region, bounds);
        if is_empty(region) {
            return Ok(());
        }
        let started = ticks();
        let offset = region.top as usize * image.pitch as usize + region.left as usize * 4;
        // SAFETY: the image holds its rows (checked), so the region's rows start at `offset` with `pitch` bytes each.
        unsafe {
            gpu.context.update_subresource(surface.texture.as_raw(), Some(&box3(region)),
                image.pixels[offset..].as_ptr().cast(), image.pitch)
        };
        counters.uploads += 1;
        counters.transfer_bytes += (region.right - region.left) as u64 * 4 * (region.bottom - region.top) as u64;
        counters.upload_ticks += ticks() - started;
        Ok(())
    }

    /// The CPU pixels changed: the next GPU use uploads them.
    pub fn mark_cpu_modified(&mut self, id: usize) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.cpu_needs_upload = true;
            surface.cpu_needs_readback = false;
            surface.gpu_dirty = Clip::default();
        }
    }

    pub fn mark_palette_modified(&mut self, id: usize) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.palette_needs_upload = true;
        }
    }

    /// Releases the textures of a surface the game freed.
    pub fn forget(&mut self, id: usize) {
        let Some(surface) = self.surfaces.get(&id) else { return };
        if let Some(gpu) = self.gpu.as_mut() {
            // Queued draws reference the views of this surface without holding them.
            gpu.flush();
            if gpu.bound_target == surface.texture.as_raw() {
                gpu.unbind_target();
            }
        }
        self.surfaces.remove(&id);
    }

    /// Queued draws were prepared for the current mode (blended ones carry a background copy or a blend state), so a
    /// change records them first.
    pub fn set_exact_blend(&mut self, exact: bool) {
        if exact == self.exact_blend {
            return;
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.flush();
        }
        self.exact_blend = exact;
    }

    /// Creates the device and the swap chain of `window` with the `high_res.ini` settings at `config` (exact blending
    /// included). `game_size` set: the game owns its layout; any valid size is accepted. The error carries the message
    /// for the user.
    pub fn open_screen(&mut self, window: *mut c_void, config: &Path, game_size: Option<DisplaySize>)
        -> Result<(), (Error, String)> {
        self.initialize().map_err(|e| (e, "Cannot initialize D3D11 device".to_owned()))?;
        let gpu = self.gpu.as_ref().ok_or((Error::Fail, "Cannot initialize D3D11 device".to_owned()))?;
        self.presentation.initialize_configured(&gpu.device, &gpu.context, window, config, game_size)?;
        self.set_exact_blend(self.presentation.exact_blend());
        Ok(())
    }

    pub fn set_screen_size(&mut self, size: DisplaySize) -> Result<(), Error> {
        self.presentation.set_render_size(size)
    }

    pub fn close_screen(&mut self) {
        self.presentation.close();
    }

    pub fn screen_size(&self) -> DisplaySize {
        self.presentation.render_size()
    }

    pub fn output_size(&self) -> DisplaySize {
        self.presentation.output_size()
    }

    pub fn display_mode(&self) -> DisplayMode {
        self.presentation.display_mode()
    }

    pub fn max_fps(&self) -> Option<u32> {
        self.presentation.max_fps()
    }

    /// Uploads the screen surface, scales it into the window and presents it with the renderer work since the last
    /// present.
    pub fn present(&mut self, id: usize, image: &DecodedImage) -> Result<(), Error> {
        if id == 0 || image.format != ImageFormat::Bgra32 || !image_valid(image) || !self.presentation.is_open() {
            return Err(Error::InvalidArg);
        }
        self.ensure_surface(id, image)?;
        let Self { gpu, surfaces, counters, presentation, .. } = self;
        let gpu = gpu.as_mut().ok_or(Error::Fail)?;
        let surface = surfaces.get_mut(&id).ok_or(Error::Fail)?;
        gpu.flush();
        gpu.unbind_target();
        gpu.context.ps_set_shader_resources(0, &[null_mut(); 5]);
        gpu.upload(surface, image, counters)?;
        let full = Rect { left: 0.0, top: 0.0, right: image.width as f32, bottom: image.height as f32 };
        presentation.draw(&mut gpu.compositor, &surface.view, full, full)?;
        presentation.present(&core::mem::take(counters))
    }

    /// Drops queued draws, the swap chain, all surfaces, the compositor and the device.
    pub fn shutdown(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.queue.clear();
            gpu.context.clear_state();
        }
        self.presentation.close();
        self.surfaces.clear();
        self.gpu = None;
    }
}

/// Maps a staging texture and copies `region` of it into the image.
fn read_staging(context: &Context, staging: *mut c_void, image: &mut DecodedImage, region: Clip) -> Result<(), Error> {
    let mapped = context.map(staging, MAP_READ)?;
    let row_pitch = mapped.row_pitch as usize;
    if mapped.data.is_null() || (row_pitch as u64) < image.width as u64 * 4 {
        context.unmap(staging);
        return Err(Error::InvalidArg);
    }
    // SAFETY: a mapped staging texture of the image's size holds `row_pitch`-byte rows up to the region's last pixel.
    let rows = unsafe { core::slice::from_raw_parts(mapped.data as *const u8, mapped_len(row_pitch, region)) };
    read_back(rows, row_pitch, image, region);
    context.unmap(staging);
    Ok(())
}
