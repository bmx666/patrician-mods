//! Compositor (spec/ddraw.md §4): textured quads into a render target with the original SGL sampling and integer
//! blend formulas, the city water effect, and batching of draws into instanced calls. This module holds the
//! host-testable part (validation, per-draw constants, shader / blend choice, runs, water passes); [`gpu`] records them
//! with Direct3D 11 (Windows x86). Shaders: `compositor.hlsl`, `water.hlsl`.

#[cfg(all(windows, target_arch = "x86"))]
pub mod gpu;

use crate::error::Error;
use core::ffi::{c_void, CStr};

pub const SHADER: &str = include_str!("compositor.hlsl");
pub const WATER_SHADER: &str = include_str!("water.hlsl");

/// Colour key value for draws without a key. The game keys on magenta, so the value never collides with a real key.
pub const NO_COLOR_KEY: u32 = 0xffff_ffff;

/// Float rectangle (source texels / destination pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Rect {
    fn valid(self) -> bool {
        [self.left, self.top, self.right, self.bottom].iter().all(|v| v.is_finite())
            && self.left < self.right
            && self.top < self.bottom
    }
}

/// Integer clip rectangle (Win32 `RECT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Clip {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// `PresentSharp`: final output scaling. Nearest texel, blended only across the one output pixel that straddles a
/// texel edge, so non-integer scale factors keep even pixel widths without blurring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sampling {
    #[default]
    Center,
    SglFixedPoint,
    SglBilinear,
    PresentSharp,
}

/// `FillAlpha` reproduces `sgl_FillSolidRect`'s translucent fill: `(source * a >> 8) + (background * (255 - a) >> 8)`,
/// with `a` the modulation alpha. A blended draw given a background view (a copy of the target) reproduces these integer
/// formulas exactly; without one a hardware blend state combines it with the target, at most one step apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    Opaque,
    Alpha,
    Multiply,
    MultiplyModulated,
    Multiply2,
    Additive,
    AdditiveModulated,
    AlphaMask,
    FillAlpha,
}

/// Pixel shader entries of `compositor.hlsl`; the last ten output the source colour for a hardware blend state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shader {
    Pixel,
    Keyed,
    Alpha,
    Multiply,
    MultiplyModulated,
    Multiply2,
    FillAlpha,
    Additive,
    AdditiveModulated,
    Indexed,
    KeyedIndexed,
    AlphaIndexed,
    MultiplyIndexed,
    MultiplyModulatedIndexed,
    AdditiveIndexed,
    AdditiveModulatedIndexed,
    AlphaMaskedIndexed,
    PlainSource,
    PlainIndexedSource,
    TintedSource,
    KeyedTintedIndexedSource,
    TintedIndexedSource,
    RgbSource,
    RgbIndexedSource,
    TintedRgbSource,
    TintedRgbIndexedSource,
    MaskedSource,
}

impl Shader {
    pub const COUNT: usize = 27;

    /// Entry points by `Shader as usize`.
    pub const ENTRIES: [&'static CStr; Self::COUNT] = [
        c"pixel_main",
        c"keyed_pixel_main",
        c"alpha_pixel_main",
        c"multiply_pixel_main",
        c"multiply_modulated_pixel_main",
        c"multiply2_pixel_main",
        c"fill_alpha_pixel_main",
        c"additive_pixel_main",
        c"additive_modulated_pixel_main",
        c"indexed_main",
        c"keyed_indexed_main",
        c"alpha_indexed_main",
        c"multiply_indexed_main",
        c"multiply_modulated_indexed_main",
        c"additive_indexed_main",
        c"additive_modulated_indexed_main",
        c"alpha_masked_indexed_main",
        c"plain_source_main",
        c"plain_indexed_source_main",
        c"tinted_source_main",
        c"keyed_tinted_indexed_source_main",
        c"tinted_indexed_source_main",
        c"rgb_source_main",
        c"rgb_indexed_source_main",
        c"tinted_rgb_source_main",
        c"tinted_rgb_indexed_source_main",
        c"masked_source_main",
    ];

    pub fn entry(self) -> &'static CStr {
        Self::ENTRIES[self as usize]
    }
}

/// Hardware blend states, standing in for the background-copy shaders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareBlend {
    Alpha,
    Additive,
    Multiply,
    Multiply2,
    FillAlpha,
    AlphaMask,
}

impl HardwareBlend {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] =
        [Self::Alpha, Self::Additive, Self::Multiply, Self::Multiply2, Self::FillAlpha, Self::AlphaMask];
}

/// `D3D11_RENDER_TARGET_BLEND_DESC` values of a [`HardwareBlend`] (`D3D11_BLEND` / `D3D11_BLEND_OP` numbers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlendDesc {
    pub src: u32,
    pub dest: u32,
    pub src_alpha: u32,
    pub dest_alpha: u32,
    /// `D3D11_COLOR_WRITE_ENABLE` mask.
    pub write_mask: u8,
}

const ZERO: u32 = 1;
const ONE: u32 = 2;
const SRC_COLOR: u32 = 3;
const SRC_ALPHA: u32 = 5;
const INV_SRC_ALPHA: u32 = 6;
const DEST_ALPHA: u32 = 7;
const DEST_COLOR: u32 = 9;
const BLEND_FACTOR: u32 = 14;
const INV_BLEND_FACTOR: u32 = 15;

/// Fixed-function equations (all `ADD`, blending enabled); they may differ from the integer formulas by one step.
pub fn blend_desc(mode: HardwareBlend) -> BlendDesc {
    let desc = |src, dest, src_alpha, dest_alpha| BlendDesc { src, dest, src_alpha, dest_alpha, write_mask: 0xf };
    match mode {
        // Source and destination mixed by the source alpha in all four channels.
        HardwareBlend::Alpha => desc(SRC_ALPHA, INV_SRC_ALPHA, SRC_ALPHA, INV_SRC_ALPHA),
        // Saturated sum, alpha set by the source's 1.
        HardwareBlend::Additive => desc(ONE, ONE, ONE, ZERO),
        // Source times destination in all four channels.
        HardwareBlend::Multiply => desc(DEST_COLOR, ZERO, DEST_ALPHA, ZERO),
        // source * destination + destination * source, saturated.
        HardwareBlend::Multiply2 => desc(DEST_COLOR, SRC_COLOR, DEST_ALPHA, SRC_ALPHA),
        // Colour mixed by the draw's constant alpha (the blend factor), alpha set by the source's 1.
        HardwareBlend::FillAlpha => desc(BLEND_FACTOR, INV_BLEND_FACTOR, ONE, ZERO),
        // Colour mixed by the mask opacity; the target alpha is kept.
        HardwareBlend::AlphaMask => BlendDesc { write_mask: 0x7, ..desc(SRC_ALPHA, INV_SRC_ALPHA, SRC_ALPHA, INV_SRC_ALPHA) },
    }
}

/// Per-draw data, one instance of the vertex shader's `Instance` input.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C, align(16))]
pub struct Geometry {
    pub destination: [f32; 4],
    pub source_uv: [f32; 4],
    pub output_size: [f32; 2],
    pub source_origin: [f32; 2],
    pub color_key: u32,
    pub fixed_sampling: u32,
    pub fixed_origin: [u32; 2],
    pub fixed_step: [u32; 2],
    pub fractional_step: [f32; 2],
    pub modulation_color: [f32; 4],
    pub clip: [i32; 4],
}

const _: () = assert!(core::mem::size_of::<Geometry>() == 112);

/// A failed draw: the stage reported to the caller and its error.
pub type Failure = (&'static str, Error);

/// What a draw binds besides its source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    pub palette: bool,
    pub mask: bool,
    pub background: bool,
}

/// One draw request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Draw {
    pub target_width: u32,
    pub target_height: u32,
    pub source_rect: Rect,
    pub destination_rect: Rect,
    pub clip: Clip,
    pub color_key: Option<u32>,
    pub sampling: Sampling,
    pub modulation_color: u32,
    pub blend: BlendMode,
    pub inputs: Inputs,
}

/// Argument and mode checks before any view is looked at.
pub fn validate(draw: &Draw) -> Result<(), Failure> {
    let Draw { blend, inputs: Inputs { palette, mask, background }, color_key, .. } = *draw;
    if draw.target_width == 0 || draw.target_height == 0 || !draw.source_rect.valid() || !draw.destination_rect.valid() {
        return Err(("compositor invalid/null inputs or rectangles", Error::InvalidArg));
    }
    if blend == BlendMode::FillAlpha && palette {
        return Err(("fill blend requires a BGRA source", Error::InvalidArg));
    }
    // A blended draw with a background view reads the target's earlier pixels from it and reproduces the original
    // integer formulas; without one, a hardware blend state combines the draw with the target.
    use BlendMode::*;
    let indexed_blend = matches!(blend, Alpha | Multiply | MultiplyModulated | Additive | AdditiveModulated | AlphaMask);
    if (blend == Opaque && background)
        || (blend != Opaque && color_key.is_some() && !(palette && blend == Alpha))
        || (blend != Opaque && palette && !indexed_blend)
        || ((blend == AlphaMask) != mask)
        || (mask && !palette)
    {
        return Err(("incompatible blend, background, palette or color key", Error::InvalidArg));
    }
    Ok(())
}

/// The source texture size the draw samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSize {
    pub width: u32,
    pub height: u32,
}

/// A validated draw: constants, visible clip and pipeline choice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub geometry: Geometry,
    pub clip: Clip,
    pub shader: Shader,
    /// Hardware blend and its constant factor; `None` draws without blending (or blends in the shader).
    pub blend: Option<(HardwareBlend, u8)>,
}

/// Per-draw constants and pipeline choice of a [`validate`]d draw whose views were checked; `Ok(None)` when the clip
/// leaves nothing visible.
pub fn plan(draw: &Draw, source: SourceSize) -> Result<Option<Plan>, Failure> {
    let (s, d) = (draw.source_rect, draw.destination_rect);
    let Inputs { palette, mask, background } = draw.inputs;
    if s.left < 0.0 || s.top < 0.0 || s.right > source.width as f32 || s.bottom > source.height as f32 {
        return Err(("source rectangle outside texture", Error::InvalidArg));
    }
    let mut fixed_origin = [0u32; 2];
    let mut fixed_step = [0u32; 2];
    let mut fractional_step = [0f32; 2];
    let mut fixed_sampling = 0;
    let mut sample_origin = [s.left, s.top];
    match draw.sampling {
        Sampling::Center => {}
        Sampling::PresentSharp => {
            if palette || mask {
                return Err(("present sampling requires a BGRA source", Error::NotImpl));
            }
            fixed_sampling = 4;
        }
        Sampling::SglFixedPoint | Sampling::SglBilinear => {
            if [s.left, s.top, s.right, s.bottom].iter().any(|&v| !(0.0..=65535.0).contains(&v)) {
                return Err(("out-of-range SGL source rectangle", Error::InvalidArg));
            }
            let destination = [d.left, d.top, d.right, d.bottom];
            if destination.iter().any(|&v| !(-65535.0..=65535.0).contains(&v)) {
                return Err(("out-of-range SGL destination rectangle", Error::InvalidArg));
            }
            let fractional_destination = destination.iter().any(|v| v.floor() != *v);
            let (source_width, source_height) = (s.right - s.left, s.bottom - s.top);
            let (destination_width, destination_height) = (d.right - d.left, d.bottom - d.top);
            if [source_width, source_height, destination_width, destination_height].iter().any(|&v| v > 65535.0) {
                return Err(("SGL fixed rectangle extent out of range", Error::InvalidArg));
            }
            fixed_origin = [s.left.floor() as u32, s.top.floor() as u32];
            let fractional_source = [s.left, s.top, s.right, s.bottom].iter().any(|v| v.floor() != *v);
            let bilinear = draw.sampling == Sampling::SglBilinear;
            if bilinear && (palette || fractional_source || fractional_destination) {
                return Err(("SGL bilinear sampling requires integral BGRA rectangles", Error::NotImpl));
            }
            if fractional_source || fractional_destination {
                fixed_sampling = 2;
                fractional_step = [source_width / destination_width, source_height / destination_height];
            } else {
                fixed_sampling = 1;
                fixed_step = [
                    ((source_width as u32) << 16) / destination_width as u32,
                    ((source_height as u32) << 16) / destination_height as u32,
                ];
                if bilinear {
                    fixed_sampling = 3;
                    sample_origin = [
                        d.left.max(draw.clip.left as f32).max(0.0),
                        d.top.max(draw.clip.top as f32).max(0.0),
                    ];
                    for (axis, origin) in [d.left, d.top].into_iter().enumerate() {
                        let skipped = (sample_origin[axis] - origin) as u32;
                        fixed_origin[axis] = (fixed_origin[axis] << 16)
                            .wrapping_add(skipped.wrapping_mul(fixed_step[axis]))
                            .wrapping_add(fixed_step[axis] >> 1)
                            >> 1;
                        fixed_step[axis] >>= 1;
                    }
                }
            }
        }
    }
    let clip = Clip {
        left: draw.clip.left.max(0),
        top: draw.clip.top.max(0),
        right: draw.clip.right.min(draw.target_width as i32),
        bottom: draw.clip.bottom.min(draw.target_height as i32),
    };
    if clip.left >= clip.right || clip.top >= clip.bottom {
        return Ok(None);
    }
    let (width, height) = (source.width as f32, source.height as f32);
    let channel = |shift: u32| ((draw.modulation_color >> shift) & 0xff) as f32 / 255.0;
    let geometry = Geometry {
        destination: [d.left, d.top, d.right, d.bottom],
        source_uv: [s.left / width, s.top / height, s.right / width, s.bottom / height],
        output_size: [draw.target_width as f32, draw.target_height as f32],
        source_origin: sample_origin,
        color_key: draw.color_key.unwrap_or(NO_COLOR_KEY),
        fixed_sampling,
        fixed_origin,
        fixed_step,
        fractional_step,
        modulation_color: [channel(16), channel(8), channel(0), channel(24)],
        clip: [clip.left, clip.top, clip.right, clip.bottom],
    };
    let keyed = draw.color_key.is_some();
    use BlendMode::*;
    let mut shader = if mask {
        Shader::AlphaMaskedIndexed
    } else if palette {
        match draw.blend {
            MultiplyModulated => Shader::MultiplyModulatedIndexed,
            Multiply => Shader::MultiplyIndexed,
            AdditiveModulated => Shader::AdditiveModulatedIndexed,
            Additive => Shader::AdditiveIndexed,
            Alpha => Shader::AlphaIndexed,
            _ if keyed => Shader::KeyedIndexed,
            _ => Shader::Indexed,
        }
    } else {
        match draw.blend {
            Alpha => Shader::Alpha,
            MultiplyModulated => Shader::MultiplyModulated,
            Multiply => Shader::Multiply,
            Multiply2 => Shader::Multiply2,
            FillAlpha => Shader::FillAlpha,
            AdditiveModulated => Shader::AdditiveModulated,
            Additive => Shader::Additive,
            _ if keyed => Shader::Keyed,
            _ => Shader::Pixel,
        }
    };
    let mut blend = None;
    if draw.blend != Opaque && !background {
        let indexed = |yes, no| if palette { yes } else { no };
        let (source_shader, state, factor) = match draw.blend {
            Alpha => (indexed(Shader::KeyedTintedIndexedSource, Shader::TintedSource), HardwareBlend::Alpha, 0xff),
            Multiply => (indexed(Shader::PlainIndexedSource, Shader::PlainSource), HardwareBlend::Multiply, 0xff),
            MultiplyModulated => (indexed(Shader::TintedIndexedSource, Shader::TintedSource), HardwareBlend::Multiply, 0xff),
            Multiply2 => (Shader::PlainSource, HardwareBlend::Multiply2, 0xff),
            Additive => (indexed(Shader::RgbIndexedSource, Shader::RgbSource), HardwareBlend::Additive, 0xff),
            AdditiveModulated => {
                (indexed(Shader::TintedRgbIndexedSource, Shader::TintedRgbSource), HardwareBlend::Additive, 0xff)
            }
            FillAlpha => (Shader::RgbSource, HardwareBlend::FillAlpha, (draw.modulation_color >> 24) as u8),
            AlphaMask | Opaque => (Shader::MaskedSource, HardwareBlend::AlphaMask, 0xff),
        };
        shader = source_shader;
        blend = Some((state, factor));
    }
    Ok(Some(Plan { geometry, clip, shader, blend }))
}

/// A planned draw with its pipeline objects resolved, recorded later in order. The handles are not referenced; the
/// caller keeps them alive until the draw is recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedDraw {
    pub target: *mut c_void,
    pub target_width: u32,
    pub target_height: u32,
    pub clip: Clip,
    pub pixel_shader: *mut c_void,
    /// Null for draws without hardware blending; `blend_factor` is the constant alpha of a translucent fill.
    pub blend_state: *mut c_void,
    pub blend_factor: u8,
    /// t0 source (BGRA), t1 indices, t2 palette, t3 background, t4 mask.
    pub resources: [*mut c_void; 5],
    pub geometry: Geometry,
    /// The pixel shader also keeps the draw inside its clip, so the draw may share one call with draws of other clips
    /// under their common bounding box. Set only where the quad is not much larger than its visible part, and never for
    /// draws that take derivatives (`PresentSharp`), whose neighbouring pixels must not be discarded.
    pub clip_in_shader: bool,
}

fn same_run(first: &PreparedDraw, next: &PreparedDraw) -> bool {
    next.target == first.target
        && (next.target_width, next.target_height) == (first.target_width, first.target_height)
        && next.pixel_shader == first.pixel_shader
        && next.blend_state == first.blend_state
        && next.blend_factor == first.blend_factor
        // A run of draws without clip_in_shader shares one clip as its scissor, so they never discard.
        && ((next.clip_in_shader && first.clip_in_shader)
            || (!next.clip_in_shader && !first.clip_in_shader && next.clip == first.clip))
        && next.resources == first.resources
}

/// Runs of neighbouring draws that become one instanced call: `(start, end, scissor)` with the bounding box of their
/// clips.
pub fn runs(draws: &[&PreparedDraw]) -> Vec<(usize, usize, Clip)> {
    let mut result = Vec::new();
    let mut start = 0;
    while start < draws.len() {
        let first = draws[start];
        let mut scissor = first.clip;
        let mut end = start + 1;
        while end < draws.len() && same_run(first, draws[end]) {
            let clip = draws[end].clip;
            scissor = Clip {
                left: scissor.left.min(clip.left),
                top: scissor.top.min(clip.top),
                right: scissor.right.max(clip.right),
                bottom: scissor.bottom.max(clip.bottom),
            };
            end += 1;
        }
        result.push((start, end, scissor));
        start = end;
    }
    result
}

/// New instance buffer capacity for `count` draws (doubling from 4096), or `None` when the current one fits.
pub fn grown_capacity(current: u32, count: u32, minimum: u32) -> Option<u32> {
    if count <= current {
        return None;
    }
    let mut capacity = current.max(minimum);
    while capacity < count {
        capacity = capacity.checked_mul(2)?;
    }
    Some(capacity)
}

/// The city water effect of the game for a list of tiles. For every target pixel (x, y) with h the height byte of that
/// pixel, dx = h(x + 1, y) - h(x, y) and dy = h(x, y + 1) - h(x, y), the colour channels become those of the pixel
/// (x + 2 * (dx / 4), y + dy / 2) minus dy, saturated to 0..255, with C integer division and the read position clamped
/// to the limit size; the target alpha is kept. Like the original, which works in place tile by tile and row by row,
/// a read of a pixel written earlier in that order sees the written value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaterArea {
    pub target_width: u32,
    pub target_height: u32,
    pub tile_count: u32,
    /// Written pixels, surface coordinates.
    pub area: Clip,
    /// Height rows; columns `area.left..=area.right` and rows `area.top..=area.bottom` are read.
    pub height_pitch: u32,
    pub limit_width: u32,
    pub limit_height: u32,
}

/// Argument checks of a water draw (views and buffers checked by the caller).
pub fn water_valid(water: &WaterArea) -> bool {
    let (width, height) = (water.area.right - water.area.left, water.area.bottom - water.area.top);
    water.tile_count != 0
        && water.tile_count <= 1 << 20
        && water.limit_width != 0
        && water.limit_height != 0
        && water.target_width != 0
        && water.target_height != 0
        && water.target_width <= 0xffff
        && water.target_height <= 0xffff
        && water.area.left >= 0
        && water.area.top >= 0
        && width > 0
        && height > 0
        && water.area.right <= water.target_width as i32
        && water.area.bottom <= water.target_height as i32
        && water.height_pitch > width as u32
}

/// Pixels written by the tiles (sum of their areas, as unsigned products).
pub fn water_pixels(tiles: &[Clip]) -> u64 {
    tiles.iter().fold(0u64, |sum, tile| {
        let width = (tile.right - tile.left) as i64 as u64;
        let height = (tile.bottom - tile.top) as i64 as u64;
        sum.wrapping_add(width.wrapping_mul(height))
    })
}

/// Pointer-jumping passes: a chain of n functions is resolved after ceil(log2(n)) jumps; no chain is longer than the
/// written pixels.
pub fn water_jumps(pixels: u64) -> u32 {
    let mut passes = 0;
    let mut reach = 1u64;
    while reach < pixels {
        reach = reach.saturating_mul(2);
        passes += 1;
    }
    passes
}

/// Working texture size covering `needed` (rounded up to 256, never shrinking below `current`).
pub fn water_texture_size(current: u32, needed: u32) -> u32 {
    current.max((needed + 255) & !255)
}

/// Constant buffer `Water` of `water.hlsl`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct WaterConstants {
    pub area: [i32; 4],
    pub limit: [i32; 4],
    pub output: [i32; 4],
}

const _: () = assert!(core::mem::size_of::<WaterConstants>() == 48);

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect { left, top, right, bottom }
    }

    fn draw(source: Rect, destination: Rect) -> Draw {
        Draw {
            target_width: 8,
            target_height: 8,
            source_rect: source,
            destination_rect: destination,
            clip: Clip { left: 0, top: 0, right: 8, bottom: 8 },
            color_key: None,
            sampling: Sampling::Center,
            modulation_color: 0xffff_ffff,
            blend: BlendMode::Opaque,
            inputs: Inputs::default(),
        }
    }

    const SIZE: SourceSize = SourceSize { width: 2, height: 2 };

    #[test]
    fn validation() {
        let base = draw(rect(0.0, 0.0, 2.0, 2.0), rect(0.0, 0.0, 4.0, 4.0));
        assert_eq!(validate(&base), Ok(()));
        let invalid = |d: Draw| validate(&d).unwrap_err().1;
        assert_eq!(invalid(Draw { target_width: 0, ..base }), Error::InvalidArg);
        assert_eq!(invalid(Draw { source_rect: rect(1.0, 0.0, 1.0, 2.0), ..base }), Error::InvalidArg);
        assert_eq!(invalid(Draw { destination_rect: rect(0.0, 0.0, f32::NAN, 2.0), ..base }), Error::InvalidArg);
        let palette = Inputs { palette: true, ..Inputs::default() };
        let stage = |d: Draw| validate(&d).unwrap_err().0;
        assert_eq!(stage(Draw { blend: BlendMode::FillAlpha, inputs: palette, ..base }), "fill blend requires a BGRA source");
        let incompatible = "incompatible blend, background, palette or color key";
        assert_eq!(stage(Draw { inputs: Inputs { background: true, ..palette }, ..base }), incompatible);
        assert_eq!(stage(Draw { blend: BlendMode::Additive, color_key: Some(0xff00ff), ..base }), incompatible);
        assert_eq!(validate(&Draw { blend: BlendMode::Alpha, color_key: Some(0xff00ff), inputs: palette, ..base }), Ok(()));
        assert_eq!(stage(Draw { blend: BlendMode::Multiply2, inputs: palette, ..base }), incompatible);
        assert_eq!(stage(Draw { blend: BlendMode::AlphaMask, inputs: palette, ..base }), incompatible);
        let masked = Inputs { palette: true, mask: true, background: true };
        assert_eq!(validate(&Draw { blend: BlendMode::AlphaMask, inputs: masked, ..base }), Ok(()));
        assert_eq!(stage(Draw { blend: BlendMode::AlphaMask, inputs: Inputs { palette: false, ..masked }, ..base }), incompatible);
    }

    #[test]
    fn plain_geometry() {
        let d = Draw { modulation_color: 0x80ff_0000, ..draw(rect(0.0, 0.0, 2.0, 2.0), rect(1.0, 2.0, 5.0, 6.0)) };
        let plan = plan(&d, SIZE).unwrap().unwrap();
        assert_eq!(plan.shader, Shader::Pixel);
        assert_eq!(plan.blend, None);
        let g = plan.geometry;
        assert_eq!(g.destination, [1.0, 2.0, 5.0, 6.0]);
        assert_eq!(g.source_uv, [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(g.output_size, [8.0, 8.0]);
        assert_eq!(g.color_key, NO_COLOR_KEY);
        assert_eq!(g.fixed_sampling, 0);
        assert_eq!(g.modulation_color, [1.0, 0.0, 0.0, 128.0 / 255.0]);
        assert_eq!(g.clip, [0, 0, 8, 8]);
        assert_eq!(super::plan(&draw(rect(0.0, 0.0, 3.0, 2.0), rect(0.0, 0.0, 1.0, 1.0)), SIZE).unwrap_err().0,
            "source rectangle outside texture");
    }

    #[test]
    fn clip_limits() {
        let d = Draw { clip: Clip { left: -4, top: 2, right: 20, bottom: 5 }, ..draw(rect(0.0, 0.0, 2.0, 2.0), rect(0.0, 0.0, 8.0, 8.0)) };
        assert_eq!(plan(&d, SIZE).unwrap().unwrap().clip, Clip { left: 0, top: 2, right: 8, bottom: 5 });
        let hidden = Draw { clip: Clip { left: 8, top: 0, right: 12, bottom: 8 }, ..d };
        assert_eq!(plan(&hidden, SIZE), Ok(None));
    }

    #[test]
    fn sgl_sampling() {
        let fixed = Draw { sampling: Sampling::SglFixedPoint, ..draw(rect(0.0, 0.0, 2.0, 2.0), rect(0.0, 0.0, 3.0, 4.0)) };
        let g = plan(&fixed, SIZE).unwrap().unwrap().geometry;
        assert_eq!(g.fixed_sampling, 1);
        assert_eq!(g.fixed_step, [(2 << 16) / 3, (2 << 16) / 4]);
        assert_eq!(g.fixed_origin, [0, 0]);

        let fractional = Draw { destination_rect: rect(0.5, 0.0, 4.5, 4.0), ..fixed };
        let g = plan(&fractional, SIZE).unwrap().unwrap().geometry;
        assert_eq!(g.fixed_sampling, 2);
        assert_eq!(g.fractional_step, [0.5, 0.5]);

        let bilinear = Draw {
            sampling: Sampling::SglBilinear,
            destination_rect: rect(-2.0, 1.0, 6.0, 9.0),
            clip: Clip { left: 1, top: 0, right: 8, bottom: 8 },
            ..fixed
        };
        let g = plan(&bilinear, SIZE).unwrap().unwrap().geometry;
        assert_eq!(g.fixed_sampling, 3);
        assert_eq!(g.source_origin, [1.0, 1.0]);
        let step = (2u32 << 16) / 8;
        assert_eq!(g.fixed_step, [step >> 1, step >> 1]);
        assert_eq!(g.fixed_origin, [(3 * step + (step >> 1)) >> 1, (step >> 1) >> 1]);

        let fractional_bilinear = Draw { destination_rect: rect(0.5, 0.0, 4.5, 4.0), ..bilinear };
        assert_eq!(plan(&fractional_bilinear, SIZE).unwrap_err().1, Error::NotImpl);
        let far = Draw { destination_rect: rect(-70000.0, 0.0, 4.0, 4.0), ..fixed };
        assert_eq!(plan(&far, SIZE).unwrap_err().0, "out-of-range SGL destination rectangle");
        let present = Draw { sampling: Sampling::PresentSharp, ..fixed };
        assert_eq!(plan(&present, SIZE).unwrap().unwrap().geometry.fixed_sampling, 4);
        let indexed = Draw { inputs: Inputs { palette: true, ..Inputs::default() }, ..present };
        assert_eq!(plan(&indexed, SIZE).unwrap_err().1, Error::NotImpl);
    }

    #[test]
    fn shader_and_blend_choice() {
        let base = draw(rect(0.0, 0.0, 2.0, 2.0), rect(0.0, 0.0, 2.0, 2.0));
        let choose = |blend, palette, background, key: Option<u32>| {
            let d = Draw { blend, color_key: key, inputs: Inputs { palette, mask: false, background }, ..base };
            let p = plan(&d, SIZE).unwrap().unwrap();
            (p.shader, p.blend)
        };
        assert_eq!(choose(BlendMode::Opaque, false, false, Some(1)), (Shader::Keyed, None));
        assert_eq!(choose(BlendMode::Opaque, true, false, Some(1)), (Shader::KeyedIndexed, None));
        assert_eq!(choose(BlendMode::Opaque, true, false, None), (Shader::Indexed, None));
        assert_eq!(choose(BlendMode::Alpha, false, true, None), (Shader::Alpha, None));
        assert_eq!(choose(BlendMode::Multiply2, false, true, None), (Shader::Multiply2, None));
        assert_eq!(choose(BlendMode::AdditiveModulated, true, true, None), (Shader::AdditiveModulatedIndexed, None));
        assert_eq!(
            choose(BlendMode::Alpha, true, false, Some(1)),
            (Shader::KeyedTintedIndexedSource, Some((HardwareBlend::Alpha, 0xff)))
        );
        assert_eq!(choose(BlendMode::Multiply, false, false, None), (Shader::PlainSource, Some((HardwareBlend::Multiply, 0xff))));
        assert_eq!(choose(BlendMode::Additive, true, false, None), (Shader::RgbIndexedSource, Some((HardwareBlend::Additive, 0xff))));
        let fill = Draw { blend: BlendMode::FillAlpha, modulation_color: 0x4000_0000, ..base };
        let p = plan(&fill, SIZE).unwrap().unwrap();
        assert_eq!((p.shader, p.blend), (Shader::RgbSource, Some((HardwareBlend::FillAlpha, 0x40))));
        let masked = Draw { blend: BlendMode::AlphaMask, inputs: Inputs { palette: true, mask: true, background: false }, ..base };
        let p = plan(&masked, SIZE).unwrap().unwrap();
        assert_eq!((p.shader, p.blend), (Shader::MaskedSource, Some((HardwareBlend::AlphaMask, 0xff))));
        let masked_copy = Draw { inputs: Inputs { background: true, ..masked.inputs }, ..masked };
        assert_eq!(plan(&masked_copy, SIZE).unwrap().unwrap().shader, Shader::AlphaMaskedIndexed);
        assert_eq!(Shader::MaskedSource.entry().to_bytes(), b"masked_source_main");
        assert_eq!(Shader::AlphaMaskedIndexed.entry().to_bytes(), b"alpha_masked_indexed_main");
    }

    #[test]
    fn blend_descs() {
        assert_eq!(blend_desc(HardwareBlend::AlphaMask).write_mask, 0x7);
        assert_eq!(blend_desc(HardwareBlend::Alpha).write_mask, 0xf);
        assert_eq!(blend_desc(HardwareBlend::Additive), BlendDesc { src: 2, dest: 2, src_alpha: 2, dest_alpha: 1, write_mask: 0xf });
        assert_eq!(blend_desc(HardwareBlend::FillAlpha).src, 14);
    }

    fn prepared(target: usize, clip: Clip, clip_in_shader: bool) -> PreparedDraw {
        PreparedDraw {
            target: target as *mut c_void,
            target_width: 8,
            target_height: 8,
            clip,
            pixel_shader: core::ptr::null_mut(),
            blend_state: core::ptr::null_mut(),
            blend_factor: 0xff,
            resources: [core::ptr::null_mut(); 5],
            geometry: Geometry::default(),
            clip_in_shader,
        }
    }

    #[test]
    fn draw_runs() {
        let a = Clip { left: 0, top: 0, right: 2, bottom: 2 };
        let b = Clip { left: 4, top: 1, right: 6, bottom: 8 };
        let draws = [
            prepared(1, a, true),
            prepared(1, b, true),
            prepared(1, a, false),
            prepared(1, a, false),
            prepared(1, b, false),
            prepared(2, b, false),
        ];
        let refs: Vec<&PreparedDraw> = draws.iter().collect();
        assert_eq!(
            runs(&refs),
            vec![(0, 2, Clip { left: 0, top: 0, right: 6, bottom: 8 }), (2, 4, a), (4, 5, b), (5, 6, b)]
        );
        assert_eq!(grown_capacity(0, 10, 4096), Some(4096));
        assert_eq!(grown_capacity(4096, 9000, 4096), Some(16384));
        assert_eq!(grown_capacity(4096, 4096, 4096), None);
    }

    #[test]
    fn water() {
        let area = WaterArea {
            target_width: 64,
            target_height: 64,
            tile_count: 2,
            area: Clip { left: 8, top: 8, right: 24, bottom: 16 },
            height_pitch: 17,
            limit_width: 64,
            limit_height: 64,
        };
        assert!(water_valid(&area));
        assert!(!water_valid(&WaterArea { height_pitch: 16, ..area }));
        assert!(!water_valid(&WaterArea { area: Clip { right: 65, ..area.area }, ..area }));
        assert!(!water_valid(&WaterArea { tile_count: 0, ..area }));
        let tiles = [Clip { left: 8, top: 8, right: 16, bottom: 16 }, Clip { left: 16, top: 8, right: 24, bottom: 16 }];
        assert_eq!(water_pixels(&tiles), 128);
        assert_eq!(water_jumps(128), 7);
        assert_eq!(water_jumps(129), 8);
        assert_eq!(water_jumps(1), 0);
        assert_eq!(water_texture_size(0, 17), 256);
        assert_eq!(water_texture_size(512, 300), 512);
    }
}
