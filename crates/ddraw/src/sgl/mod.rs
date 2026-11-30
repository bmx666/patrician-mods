//! SGL core rules (`memory_texture.cpp`, spec/ddraw.md §4): the game-visible texture header, clipper region updates,
//! draw clips, line rasterisation, font metrics, fill / clear formulas, the blend choice of bitmap draws and the source
//! cuts. This module is host-testable; [`api`] holds the shared state and the `sgl_*` entry points, `city` the city
//! view bindings (bottom band patch, water effect) (Windows x86).

#[cfg(all(windows, target_arch = "x86"))]
pub mod api;
#[cfg(all(windows, target_arch = "x86"))]
mod city;

use crate::compositor::{BlendMode, Sampling};
use crate::image::ImageFormat;
use crate::screen::{PixelRect, ScreenTransform};
use std::collections::HashSet;

// --- texture header ------------------------------------------------------------------------------------------------

/// Bytes of the texture header the game reads; the texture handle is its address.
pub const HEADER_SIZE: usize = 0x48;
/// Colour key (RGB).
pub const KEY: usize = 0x08;
/// Pixel pointer (null until the pixels are decoded).
pub const PIXELS: usize = 0x18;
/// Palette pointer (indexed textures).
pub const PALETTE: usize = 0x1c;
pub const WIDTH: usize = 0x20;
pub const HEIGHT: usize = 0x22;
/// Bytes per pixel, stored twice (0x24, 0x25).
pub const BYTES_PER_PIXEL: usize = 0x24;
pub const PITCH: usize = 0x28;
pub const FLAGS: usize = 0x34;
/// Top byte of the flags: the blend byte of bitmap draws.
pub const BLEND: usize = 0x37;

/// Flags `sgl_ChangeTextureFlags` toggles.
pub const FLAG_TOGGLE_MASK: u32 = 0x0701_8197;
pub const FLAG_INDEXED: u32 = 0x20;
/// Created textures (pixels in memory from the start).
pub const FLAG_CREATED: u32 = 0x40;
/// `sgl_LoadMemoryTexture` flags that decode the pixels at once (otherwise only the header is read).
pub const LOAD_PIXELS: u32 = 0x0001_0040;

/// Flags with blend byte 1 when the blend byte is 0 and flag 1 is set.
pub fn default_blend(flags: u32) -> u32 {
    if flags >> 24 == 0 && flags & 1 != 0 {
        flags | 0x0100_0000
    } else {
        flags
    }
}

/// Colour flags 7: the texture is colour keyed.
pub fn keyed(flags: u32) -> bool {
    flags & 7 == 7
}

/// `sgl_ChangeTextureFlags`: the flags of [`FLAG_TOGGLE_MASK`] that differ from `requested` are toggled.
pub fn changed_flags(current: u32, requested: u32) -> u32 {
    default_blend(((current ^ requested) & FLAG_TOGGLE_MASK) ^ current)
}

/// Pitch of a created texture: 4-byte aligned rows.
pub fn created_pitch(width: u16, indexed: bool) -> u32 {
    (u32::from(width) * if indexed { 1 } else { 4 } + 3) & !3
}

/// Grey ramp palette of a created indexed texture (BGRA entries), the key entry transparent when keyed.
pub fn created_palette(key: u32, keyed: bool) -> Vec<u8> {
    let mut palette = Vec::with_capacity(1024);
    for i in 0..256u32 {
        let mut color = 0xff00_0000 | (i * 0x0001_0101);
        if keyed && color & 0x00ff_ffff == key {
            color &= 0x00ff_ffff;
        }
        palette.extend_from_slice(&color.to_le_bytes());
    }
    palette
}

// --- resource names ------------------------------------------------------------------------------------------------

/// The 1280x1024 fast-forward map.
pub fn is_fast_forward_map(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"images/Vollansichtskarte1280.bmp")
}

/// The city chrome (sidebar, top bar) resized with the screen.
pub fn is_game_chrome(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"images/HauptscreenE1280.bmp")
        || name.eq_ignore_ascii_case(b"images/HauptscreenA1280.bmp")
}

/// The fast-forward map banner; drawing it ends the fast-forward overlay.
pub fn is_banner(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"images/Banner_klein.tga")
}

/// The main menu background (any case, either slash), drawn only while no game runs.
pub fn is_main_menu_background(name: &[u8]) -> bool {
    const MAIN_MENU: &[u8] = b"images/options/hauptmenu.jpg";
    name.len() == MAIN_MENU.len()
        && name.iter().zip(MAIN_MENU).all(|(&c, &m)| if c == b'\\' { m == b'/' } else { c.to_ascii_lowercase() == m })
}

/// Menu layouts scaled into the render size instead of resizing the screen.
pub fn is_logical_layout_size(width: u32, height: u32) -> bool {
    matches!((width, height), (640, 480) | (800, 600))
}

/// Replacement map file in `renderer-assets\fast-forward-map` for a screen wider than 1280.
pub fn map_asset_file(width: u32) -> &'static str {
    match width {
        2560 => "Vollansichtskarte2560.bmp",
        1600 => "Vollansichtskarte1600.bmp",
        _ => "Vollansichtskarte1920.bmp",
    }
}

/// Bytes the fast-forward map pixels reserve: the 2560x1440 BGRA map, so its pixel pointer survives a size change.
pub const MAP_CAPACITY: usize = 2560 * 1440 * 4;

/// Bytes the chrome pixels reserve for the largest screen (sidebar 840 rows, top bar 2276 columns), so a resolution
/// change keeps the pixel pointer. None: not chrome.
pub fn chrome_capacity(name: &[u8], format: ImageFormat, pitch: u32) -> Option<usize> {
    if name.eq_ignore_ascii_case(b"images/HauptscreenE1280.bmp") {
        return Some(pitch as usize * 840);
    }
    name.eq_ignore_ascii_case(b"images/HauptscreenA1280.bmp")
        .then(|| ((2276 * format.bytes_per_pixel() as usize + 3) & !3) * 42)
}

// --- rectangles ----------------------------------------------------------------------------------------------------

pub fn nonempty(r: PixelRect) -> bool {
    r.left < r.right && r.top < r.bottom
}

/// Both non-empty and overlapping.
pub fn intersects(a: PixelRect, b: PixelRect) -> bool {
    nonempty(a) && nonempty(b) && a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// None: empty.
pub fn intersection(a: PixelRect, b: PixelRect) -> Option<PixelRect> {
    let r = PixelRect::new(a.left.max(b.left), a.top.max(b.top), a.right.min(b.right), a.bottom.min(b.bottom));
    nonempty(r).then_some(r)
}

/// Overlap test of the draw bounds filter (no emptiness check).
fn overlaps(region: PixelRect, within: PixelRect) -> bool {
    !(region.left >= within.right
        || region.right <= within.left
        || region.top >= within.bottom
        || region.bottom <= within.top)
}

/// The parts of `source` outside `cut`: above, below, left, right.
fn subtract(source: PixelRect, cut: PixelRect, output: &mut Vec<PixelRect>) {
    let mut push = |r: PixelRect| {
        if nonempty(r) {
            output.push(r);
        }
    };
    if !intersects(source, cut) {
        push(source);
        return;
    }
    let (left, top) = (source.left.max(cut.left), source.top.max(cut.top));
    let (right, bottom) = (source.right.min(cut.right), source.bottom.min(cut.bottom));
    push(PixelRect::new(source.left, source.top, source.right, top));
    push(PixelRect::new(source.left, bottom, source.right, source.bottom));
    push(PixelRect::new(source.left, top, left, bottom));
    push(PixelRect::new(right, top, source.right, bottom));
}

/// `RGN_OR` / `RGN_DIFF`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Union,
    Difference,
}

/// Scratch lists of clipper updates, kept to reuse their allocations.
#[derive(Default)]
pub struct Scratch {
    pieces: Vec<PixelRect>,
    remaining: Vec<PixelRect>,
}

/// A union appends the parts of the rectangle outside every existing rectangle, cut against them in list order; a
/// difference replaces each rectangle by its parts outside the cut. A rectangle inside an existing one leaves the list
/// unchanged, and existing rectangles that miss it are skipped (cutting by them keeps the pieces as they are). Returns
/// whether the list changed.
fn change_rectangles(rectangles: &mut Vec<PixelRect>, r: PixelRect, operation: Operation, s: &mut Scratch) -> bool {
    match operation {
        Operation::Union => {
            let covers =
                |e: &PixelRect| e.left <= r.left && e.top <= r.top && e.right >= r.right && e.bottom >= r.bottom;
            if rectangles.iter().any(covers) {
                return false;
            }
            s.pieces.clear();
            s.pieces.push(r);
            for &existing in rectangles.iter() {
                if !intersects(existing, r) {
                    continue;
                }
                s.remaining.clear();
                for &piece in &s.pieces {
                    subtract(piece, existing, &mut s.remaining);
                }
                std::mem::swap(&mut s.pieces, &mut s.remaining);
                if s.pieces.is_empty() {
                    return false;
                }
            }
            rectangles.extend_from_slice(&s.pieces);
            true
        }
        Operation::Difference => {
            s.remaining.clear();
            for &existing in rectangles.iter() {
                subtract(existing, r, &mut s.remaining);
            }
            std::mem::swap(rectangles, &mut s.remaining);
            true
        }
    }
}

/// Key of a rectangle whose edges fit 16 bits.
fn rectangle_key(r: PixelRect) -> Option<u64> {
    let fits = |v: i32| i16::try_from(v).is_ok();
    (fits(r.left) && fits(r.top) && fits(r.right) && fits(r.bottom)).then(|| {
        u64::from(r.left as u16)
            | u64::from(r.top as u16) << 16
            | u64::from(r.right as u16) << 32
            | u64::from(r.bottom as u16) << 48
    })
}

/// A clipper: the region as disjoint rectangles in insertion order.
#[derive(Debug, Default)]
pub struct Clipper {
    pub rectangles: Vec<PixelRect>,
    /// Rectangles added since the last change that can uncover pixels: the region still covers each of them.
    added: HashSet<u64>,
}

impl Clipper {
    /// Adds or removes a non-empty rectangle; true when the rectangles changed. The game adds the same few hundred
    /// rectangles thousands of times per frame, so a union with one already added returns at once.
    pub fn change(&mut self, r: PixelRect, operation: Operation, scratch: &mut Scratch) -> bool {
        let key = rectangle_key(r);
        if operation == Operation::Union && key.is_some_and(|k| self.added.contains(&k)) {
            return false;
        }
        let changed = change_rectangles(&mut self.rectangles, r, operation, scratch);
        match (operation, key) {
            (Operation::Union, Some(key)) => {
                self.added.insert(key);
            }
            (Operation::Union, None) => {}
            (Operation::Difference, _) => self.added.clear(),
        }
        changed
    }

    pub fn reset(&mut self) {
        self.rectangles.clear();
        self.added.clear();
    }

    /// `sgl_CopyClipper`.
    pub fn assign(&mut self, rectangles: &[PixelRect]) {
        self.rectangles.clear();
        self.rectangles.extend_from_slice(rectangles);
        self.added.clear();
    }

    /// Bounding box of the non-empty rectangles; empty (all 0) without any.
    pub fn bounds(&self) -> PixelRect {
        let mut b = PixelRect::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for r in self.rectangles.iter().filter(|&&r| nonempty(r)) {
            b = PixelRect::new(b.left.min(r.left), b.top.min(r.top), b.right.max(r.right), b.bottom.max(r.bottom));
        }
        if nonempty(b) {
            b
        } else {
            PixelRect::default()
        }
    }
}

// --- draw clips ----------------------------------------------------------------------------------------------------

/// Logical clips of a draw onto a destination of `bounds`: the bounds (mode 0), the clip rectangle (1), the clipper
/// rectangles (2), also cut by the clip rectangle (3). Other modes leave nothing visible, as in the original.
pub fn draw_clips(mode: i32, clip: PixelRect, clipper: &[PixelRect], bounds: PixelRect, out: &mut Vec<PixelRect>) {
    out.clear();
    match mode {
        0 => {
            if nonempty(bounds) {
                out.push(bounds);
            }
        }
        1 => out.extend(intersection(clip, bounds)),
        2 | 3 => out.extend(clipper.iter().filter_map(|&r| {
            let r = if mode == 3 { intersection(r, clip)? } else { r };
            intersection(r, bounds)
        })),
        _ => {}
    }
}

/// A logical clip in output pixels; unmapped (`transform` None) when the destination is no screen surface.
pub fn map_clip(clip: PixelRect, transform: Option<&ScreenTransform>) -> Option<PixelRect> {
    match transform {
        Some(t) => t.map_clip(clip),
        None => nonempty(clip).then_some(clip),
    }
}

/// What the mapped clipper rectangles of [`ClipperCache`] depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheKey {
    pub clipper: usize,
    pub version: u64,
    pub destination: usize,
    pub width: u32,
    pub height: u32,
    pub screen: bool,
    pub logical_width: i32,
    pub logical_height: i32,
}

/// The game changes the clip rectangle between most sprites while the clipper rectangles stay fixed for a whole redraw
/// pass. The clipper rectangles are therefore clipped to the destination and mapped once per clipper state; a draw
/// then only intersects them with its clip rectangle. Mapping rounds every edge monotonically, so mapping the parts and
/// intersecting the results equals mapping the logical intersection when that is non-empty.
#[derive(Default)]
pub struct ClipperCache {
    key: Option<CacheKey>,
    logical: Vec<PixelRect>,
    mapped: Vec<PixelRect>,
}

impl ClipperCache {
    /// Output clips of a draw (see [`draw_clips`]); `within` (the draw's logical bounding box) skips clipper
    /// rectangles outside it.
    #[allow(clippy::too_many_arguments)]
    pub fn clips(&mut self, key: CacheKey, mode: i32, clip: PixelRect, clipper: &[PixelRect], bounds: PixelRect,
        transform: Option<&ScreenTransform>, within: Option<PixelRect>, out: &mut Vec<PixelRect>) {
        out.clear();
        if mode == 0 || mode == 1 {
            let visible = if mode == 1 { intersection(bounds, clip) } else { nonempty(bounds).then_some(bounds) };
            out.extend(visible.and_then(|v| map_clip(v, transform)));
            return;
        }
        if mode != 2 && mode != 3 {
            return;
        }
        if self.key != Some(key) {
            self.logical.clear();
            self.mapped.clear();
            for &r in clipper {
                if let Some(c) = intersection(r, bounds) {
                    self.logical.push(c);
                    self.mapped.push(map_clip(c, transform).unwrap_or_default());
                }
            }
            self.key = Some(key);
        }
        let (mut limit, mut mapped_limit) = (bounds, PixelRect::default());
        if mode == 3 {
            let Some(l) = intersection(bounds, clip) else { return };
            let Some(m) = map_clip(l, transform) else { return };
            (limit, mapped_limit) = (l, m);
        }
        for (&region, &mapped) in self.logical.iter().zip(&self.mapped) {
            if within.is_some_and(|w| !overlaps(region, w)) {
                continue;
            }
            if mode == 2 {
                if nonempty(mapped) {
                    out.push(mapped);
                }
                continue;
            }
            if intersection(region, limit).is_some() {
                out.extend(intersection(mapped, mapped_limit));
            }
        }
    }
}

/// Logical pixels by which draw bounds are widened before testing them against clips: covers the outward rounding of
/// mapped clips, including screens where one logical pixel maps to less than one output pixel.
pub fn clip_margin(screen: bool, logical: (u32, u32), target: (u32, u32)) -> i32 {
    if !screen {
        return 1;
    }
    if target.0 == 0 || target.1 == 0 {
        return 1 << 20;
    }
    2 + (logical.0 / target.0).max(logical.1 / target.1) as i32
}

/// True when a draw at (`dx`, `dy`) of `dw` x `dh` cannot touch any clip. Conservative: the visible area is the
/// bounding box of the clips (`clipper_bounds` for modes 2 and 3), and the draw is widened by `margin`.
#[allow(clippy::too_many_arguments)]
pub fn outside_clip(mode: i32, clip: PixelRect, clipper_bounds: PixelRect, bounds: PixelRect, margin: i32, dx: i32,
    dy: i32, dw: i32, dh: i32) -> bool {
    if !(0..=3).contains(&mode) {
        return false;
    }
    let mut visible = bounds;
    if mode == 1 || mode == 3 {
        let Some(v) = intersection(visible, clip) else { return true };
        visible = v;
    }
    if mode == 2 || mode == 3 {
        let Some(v) = intersection(visible, clipper_bounds) else { return true };
        visible = v;
    }
    if !nonempty(visible) {
        return true;
    }
    let (dx, dy, dw, dh, margin) = (i64::from(dx), i64::from(dy), i64::from(dw), i64::from(dh), i64::from(margin));
    dx + dw + margin <= i64::from(visible.left)
        || dx - margin >= i64::from(visible.right)
        || dy + dh + margin <= i64::from(visible.top)
        || dy - margin >= i64::from(visible.bottom)
}

// --- lines ---------------------------------------------------------------------------------------------------------

/// `sgl_DrawLine` (the original's rasterizer): the end points rounded (ties to even), the line walked from its left
/// end point along the major axis in 32-bit fixed point (minor step `floor(minor * 2^32 / major)`, accumulator from one
/// half), both end points included. Drawn once per logical clip: a pixel that reaches the clip's entry row (column) at
/// an exact half is left out of that clip. Each run of pixels in one row (one column for steep lines) goes to
/// `fill(x, y, width, height, clip)`. Non-finite end points or ones beyond ±2^24 draw nothing.
pub fn line_runs(x1: f32, y1: f32, x2: f32, y2: f32, clips: &[PixelRect],
    mut fill: impl FnMut(i32, i32, i32, i32, PixelRect)) {
    const LIMIT: f32 = (1 << 24) as f32;
    if [x1, y1, x2, y2].iter().any(|v| !v.is_finite() || *v < -LIMIT || *v > LIMIT) {
        return;
    }
    let round = |v: f32| v.round_ties_even() as i64;
    let (mut start_x, mut start_y, mut end_x, mut end_y) = (round(x1), round(y1), round(x2), round(y2));
    if end_x < start_x {
        (start_x, end_x) = (end_x, start_x);
        (start_y, end_y) = (end_y, start_y);
    }
    let (dx, dy) = (end_x - start_x, end_y - start_y);
    let steep = dy.abs() > dx;
    let (major, minor) = if steep { (dy.abs(), dx) } else { (dx, dy.abs()) };
    let major_step = if steep && dy < 0 { -1 } else { 1 };
    let minor_step = if !steep && dy < 0 { -1 } else { 1 };
    let (major_start, minor_start) = if steep { (start_y, start_x) } else { (start_x, start_y) };
    let fraction_step = if major != 0 { ((minor as u64) << 32) / major as u64 } else { 0 };
    for &clip in clips {
        let (l, t, r, b) = (i64::from(clip.left), i64::from(clip.top), i64::from(clip.right), i64::from(clip.bottom));
        let (major_low, major_high) = if steep { (t, b - 1) } else { (l, r - 1) };
        let (minor_low, minor_high) = if steep { (l, r - 1) } else { (t, b - 1) };
        // Steps whose major coordinate lies in the clip.
        let first = 0.max(if major_step > 0 { major_low - major_start } else { major_start - major_high });
        let last = major.min(if major_step > 0 { major_high - major_start } else { major_start - major_low });
        // Distance from the start to the entry row (column) when the start lies before it on the minor axis.
        let entry = if minor_step > 0 { minor_low - minor_start } else { minor_start - minor_high };
        let mut run: Option<(i64, i64, i64, i64)> = None;
        let mut flush = |run: &mut Option<(i64, i64, i64, i64)>| {
            if let Some((left, top, right, bottom)) = run.take() {
                fill(left as i32, top as i32, (right - left + 1) as i32, (bottom - top + 1) as i32, clip);
            }
        };
        for step in first..=last {
            let position = (step as u64).wrapping_mul(fraction_step).wrapping_add(1 << 31);
            let offset = (position >> 32) as i64;
            let across = minor_start + offset * minor_step;
            if across < minor_low || across > minor_high || (offset == entry && step > first && position as u32 == 0) {
                flush(&mut run);
                continue;
            }
            let along = major_start + step * major_step;
            let (x, y) = if steep { (across, along) } else { (along, across) };
            match run {
                Some((left, top, right, bottom)) if (if steep { x == left } else { y == top }) => {
                    run = Some((left.min(x), top.min(y), right.max(x), bottom.max(y)));
                }
                _ => {
                    flush(&mut run);
                    run = Some((x, y, x, y));
                }
            }
        }
        flush(&mut run);
    }
}

// --- fonts ---------------------------------------------------------------------------------------------------------

/// Bytes of the font header the game reads: glyph width 4, glyph height 8, fixed width 0xc, glyph count 0x10, widths
/// pointer 0x14, kerning pointer 0x18, texture 0x1c, character -> glyph map 0x20..0x120, spacing 0x120, space width
/// 0x124. The handle is its address.
pub const FONT_HEADER_SIZE: usize = 0x128;
pub const FONT_GLYPH_COUNT: usize = 0x10;
pub const FONT_WIDTHS: usize = 0x14;
pub const FONT_KERNING: usize = 0x18;
pub const FONT_TEXTURE: usize = 0x1c;
pub const FONT_MAP: usize = 0x20;

/// Characters with no kerning: they keep their full advance on either side.
const UNKERNED: &[u8] = b"+-*/\\#~!\"\xa7$%%&/()= ";

pub struct Font {
    pub header: Box<[u8; FONT_HEADER_SIZE]>,
    pub widths: Vec<u8>,
    pub kerning: Vec<u8>,
}

/// Glyphs a font texture of `image_width` holds (at most 256); 0 = unusable glyph width.
pub fn glyph_limit(image_width: u32, glyph_width: i32) -> u32 {
    (image_width / glyph_width.max(1) as u32).min(256)
}

/// Font metrics of `sgl_MemoryFont_Create*` from the glyph row of a BGRA font texture (`pixels` rows of `pitch` bytes,
/// at least `glyph_height` rows, glyphs side by side `glyph_width` pixels apart). `characters`: the leading non-NUL
/// characters, at most [`glyph_limit`]. Advance = rightmost pixel with colour + spacing + 1 (`space_width` + 1 for an
/// empty glyph), or `fixed_width` when not negative; kerned fonts move each glyph pair together by the smallest gap of
/// their rows. The pointer fields of the header are left 0. Err: the original's unsupported case.
#[allow(clippy::too_many_arguments)]
pub fn build_font(characters: &[u8], pixels: &[u8], pitch: usize, glyph_width: i32, glyph_height: i32, spacing: i32,
    space_width: i32, kerned: bool, fixed_width: i32) -> Result<Font, &'static str> {
    let mut header = Box::new([0u8; FONT_HEADER_SIZE]);
    for (count, &c) in characters.iter().enumerate() {
        header[FONT_MAP + c as usize] = count as u8;
    }
    let glyph_count = header[FONT_MAP..FONT_MAP + 256].iter().map(|&g| u32::from(g) + 1).max().unwrap_or(1).max(1);
    let (count, gw, gh) = (glyph_count as usize, glyph_width as usize, glyph_height as usize);
    let row = |glyph: usize, y: usize| &pixels[y * pitch + glyph * gw * 4..];
    let mut widths = vec![0u8; count];
    for (i, width) in widths.iter_mut().enumerate() {
        if fixed_width >= 0 {
            *width = fixed_width as u8;
            continue;
        }
        let mut rightmost = 0;
        for y in 0..gh {
            for (x, pixel) in row(i, y)[..gw * 4].chunks_exact(4).enumerate() {
                if pixel[1].wrapping_add(pixel[2]).wrapping_add(pixel[3]) != 0 {
                    rightmost = rightmost.max(x as i32);
                }
            }
        }
        let advance = (spacing + rightmost) as u8;
        *width = ((if i32::from(advance) <= spacing { space_width } else { i32::from(advance) }) + 1) as u8;
    }
    let mut kerning = Vec::new();
    if kerned {
        let mut eligible = [true; 256];
        for &c in UNKERNED {
            eligible[header[FONT_MAP + c as usize] as usize] = false;
        }
        // Per glyph and row: first and last-from-the-right pixel with any byte set, within the advance.
        let mut edges = vec![0u8; count * gh * 2];
        for (i, &advance) in widths.iter().enumerate() {
            let width = advance.wrapping_sub(1);
            if i32::from(width) >= glyph_width {
                return Err("sgl_MemoryFont_CreateKerning glyph width");
            }
            for y in 0..gh {
                let (mut left, mut right) = (width, width);
                for (x, pixel) in row(i, y)[..(width as usize + 1) * 4].chunks_exact(4).enumerate() {
                    if pixel.iter().any(|&b| b != 0) {
                        left = left.min(x as u8);
                        right = right.min(width - x as u8);
                    }
                }
                let index = (i * gh + y) * 2;
                edges[index] = left;
                edges[index + 1] = right;
            }
        }
        kerning = vec![0u8; count * count];
        for a in 0..count {
            let width = widths[a].wrapping_sub(1);
            for b in 0..count {
                let mut advance = i32::from(width) + spacing;
                if eligible[a] && eligible[b] {
                    let mut overlap = width;
                    for y in 0..gh {
                        overlap = overlap.min(edges[(b * gh + y) * 2].wrapping_add(edges[(a * gh + y) * 2 + 1]));
                    }
                    advance = spacing - i32::from(overlap) + i32::from(width) + 1;
                }
                kerning[a * count + b] = advance as u8;
            }
        }
    }
    let mut put = |offset: usize, value: [u8; 4]| header[offset..offset + 4].copy_from_slice(&value);
    put(4, glyph_width.to_le_bytes());
    put(8, glyph_height.to_le_bytes());
    put(0xc, fixed_width.to_le_bytes());
    put(FONT_GLYPH_COUNT, glyph_count.to_le_bytes());
    put(0x120, spacing.to_le_bytes());
    put(0x124, space_width.to_le_bytes());
    Ok(Font { header, widths, kerning })
}

/// `sgl_StrLen`: width of `text` (no NUL) in a font of `map` (character -> glyph), `widths` and `kerning` (none for
/// unkerned fonts; `glyph_count` per row). A glyph followed by glyph 0 or the end uses its width.
pub fn text_width(map: &[u8], widths: &[u8], kerning: Option<&[u8]>, glyph_count: u32, text: &[u8]) -> i32 {
    let mut length = 0;
    for (i, &c) in text.iter().enumerate() {
        let glyph = map[c as usize] as usize;
        let next = map[text.get(i + 1).copied().unwrap_or(0) as usize] as usize;
        length += i32::from(match kerning {
            Some(kerning) if next != 0 => kerning[glyph * glyph_count as usize + next],
            _ => widths[glyph],
        });
    }
    length
}

// --- fills ---------------------------------------------------------------------------------------------------------

/// `sgl_ClearBuffer` pixel (3 or 4 bytes): an opaque colour replaces it, any other is blended by its alpha; alpha
/// 255.
pub fn clear_pixel(pixel: &mut [u8], color: u32) {
    let alpha = color >> 24;
    for (channel, value) in pixel.iter_mut().take(3).enumerate() {
        let c = (color >> (8 * channel)) & 0xff;
        *value = if alpha == 0xff { c } else { ((c * alpha) >> 8) + ((u32::from(*value) * (255 - alpha)) >> 8) } as u8;
    }
    if pixel.len() == 4 {
        pixel[3] = 0xff;
    }
}

/// `sgl_FillSolidRect` pixel (3 or 4 bytes) in the constant colour: blend mode 2 multiplies the colour channels and
/// the alpha, 3 adds the colour ignoring its alpha, others blend the colour by its alpha; alpha 255 except for mode 2.
pub fn fill_pixel(pixel: &mut [u8], color: u32, blend_mode: u8) {
    let alpha = color >> 24;
    let channel = |i: usize| (color >> (8 * i)) & 0xff;
    match blend_mode {
        2 => {
            for (i, value) in pixel.iter_mut().take(3).enumerate() {
                *value = ((u32::from(*value) * channel(i)) >> 8) as u8;
            }
            if pixel.len() == 4 {
                pixel[3] = ((u32::from(pixel[3]) * alpha) >> 8) as u8;
            }
            return;
        }
        3 => {
            for (i, value) in pixel.iter_mut().take(3).enumerate() {
                *value = (u32::from(*value) + channel(i)).min(255) as u8;
            }
        }
        _ if alpha == 0xff => {
            for (i, value) in pixel.iter_mut().take(3).enumerate() {
                *value = channel(i) as u8;
            }
        }
        _ => {
            for (i, value) in pixel.iter_mut().take(3).enumerate() {
                *value = (((channel(i) * alpha) >> 8) + ((u32::from(*value) * (255 - alpha)) >> 8)) as u8;
            }
        }
    }
    if pixel.len() == 4 {
        pixel[3] = 0xff;
    }
}

/// GPU fill of `sgl_FillSolidRect`: the 1x1 source pixel, its blend mode and modulation colour, reproducing
/// [`fill_pixel`].
pub fn fill_draw(color: u32, blend_mode: u8) -> ([u8; 4], BlendMode, u32) {
    let alpha = (color >> 24) as u8;
    let [b, g, r, _] = color.to_le_bytes();
    let pixel = [b, g, r, if blend_mode == 2 { alpha } else { 0xff }];
    let blend = match blend_mode {
        2 => BlendMode::Multiply,
        3 => BlendMode::Additive,
        _ if alpha == 0xff => BlendMode::Opaque,
        _ => BlendMode::FillAlpha,
    };
    let modulation = if blend == BlendMode::FillAlpha { u32::from(alpha) << 24 | 0x00ff_ffff } else { 0xffff_ffff };
    (pixel, blend, modulation)
}

// --- bitmap draws --------------------------------------------------------------------------------------------------

/// How a bitmap draw combines its source with the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawChoice {
    pub blend: BlendMode,
    pub sampling: Sampling,
    /// The source's colour key applies.
    pub key: bool,
}

/// The original library's behaviour, measured for every source format, colour flags, blend byte and constant colour:
/// blend byte 1 alpha-blends with source alpha times the constant colour when the colour flags are 3 or the colour is
/// not opaque white, and otherwise copies the source without colour-keyed pixels; 2 multiplies and 3 adds, both scaled
/// by the constant colour when its RGB is not white; 5 is a doubled multiply for BGRA sources. Every other blend byte
/// copies the source unchanged, ignoring the constant colour and the colour key. Texture flag 0x10 filters enlarged
/// BGRA sources bilinearly for copies without colour key and for the multiplying modes without a constant colour.
/// `flags`: the low flag byte; `enlarged`: destination at least the source size; `smooth_menu_text`: 800x600 menu text
/// on the screen.
#[allow(clippy::too_many_arguments)]
pub fn draw_choice(flags: u8, blend: u8, indexed: bool, keyed: bool, constant_color: u32, stretched: bool,
    enlarged: bool, smooth_menu_text: bool) -> DrawChoice {
    let white = constant_color & 0x00ff_ffff == 0x00ff_ffff;
    let alpha = blend == 1 && (flags & 7 == 3 || constant_color != 0xffff_ffff);
    let keyed_copy = blend == 1 && !alpha;
    let mode = match blend {
        2 if !white => BlendMode::MultiplyModulated,
        2 => BlendMode::Multiply,
        5 if !indexed => BlendMode::Multiply2,
        3 if !white => BlendMode::AdditiveModulated,
        3 => BlendMode::Additive,
        _ if alpha => BlendMode::Alpha,
        _ => BlendMode::Opaque,
    };
    let filtered = (mode == BlendMode::Opaque && !(keyed_copy && keyed))
        || mode == BlendMode::Multiply
        || mode == BlendMode::Multiply2;
    let sampling = if smooth_menu_text && !indexed && !keyed && mode == BlendMode::Alpha {
        Sampling::PresentSharp
    } else if !indexed && filtered && stretched && flags & 0x10 != 0 && enlarged {
        Sampling::SglBilinear
    } else {
        Sampling::SglFixedPoint
    };
    DrawChoice { blend: mode, sampling, key: keyed && (keyed_copy || (indexed && mode == BlendMode::Alpha)) }
}

/// Source and destination rectangles of a bitmap draw (`dw` x `dh` = destination size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub sx: i32,
    pub sy: i32,
    pub dx: i32,
    pub dy: i32,
    pub width: i32,
    pub height: i32,
    pub dw: i32,
    pub dh: i32,
}

impl Stretch {
    /// An empty or negative size draws nothing, as in the original. A negative source origin makes the original read
    /// before the pixels; the part inside the image is drawn, the destination moved and shortened in proportion.
    pub fn cut_origin(mut self) -> Option<Self> {
        if self.width <= 0 || self.height <= 0 || self.dw <= 0 || self.dh <= 0 {
            return None;
        }
        if self.sx < 0 {
            let cut = (-i64::from(self.sx) * i64::from(self.dw) / i64::from(self.width)) as i32;
            if -i64::from(self.sx) >= i64::from(self.width) {
                return None;
            }
            self.width += self.sx;
            self.dx += cut;
            self.dw -= cut;
            self.sx = 0;
        }
        if self.sy < 0 {
            let cut = (-i64::from(self.sy) * i64::from(self.dh) / i64::from(self.height)) as i32;
            if -i64::from(self.sy) >= i64::from(self.height) {
                return None;
            }
            self.height += self.sy;
            self.dy += cut;
            self.dh -= cut;
            self.sy = 0;
        }
        (self.dw > 0 && self.dh > 0).then_some(self)
    }

    /// A source rectangle beyond an image of `width` x `height` makes the original read after the pixels; the part
    /// inside is drawn, the destination shortened in proportion. Expects [`Self::cut_origin`] first.
    pub fn cut_to(mut self, width: u32, height: u32) -> Option<Self> {
        let (iw, ih) = (i64::from(width), i64::from(height));
        let (sx, sy) = (i64::from(self.sx), i64::from(self.sy));
        if sx + i64::from(self.width) <= iw && sy + i64::from(self.height) <= ih {
            return Some(self);
        }
        if sx >= iw || sy >= ih {
            return None;
        }
        let inside_width = i64::from(self.width).min(iw - sx);
        let inside_height = i64::from(self.height).min(ih - sy);
        self.dw = (i64::from(self.dw) * inside_width / i64::from(self.width)) as i32;
        self.dh = (i64::from(self.dh) * inside_height / i64::from(self.height)) as i32;
        self.width = inside_width as i32;
        self.height = inside_height as i32;
        (self.dw != 0 && self.dh != 0).then_some(self)
    }
}

/// `sgl_Blt` copy: source / destination origins and the copied part relative to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlitArea {
    pub sx: i64,
    pub sy: i64,
    pub dx: i64,
    pub dy: i64,
    pub left: i64,
    pub top: i64,
    pub right: i64,
    pub bottom: i64,
}

/// The part of a `width` x `height` copy inside the source (`source` size) and the destination (`target` size). A
/// negative source origin is cut (the original reads before the pixels). None: nothing copied.
pub fn blit_area(sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32, source: (i64, i64), target: (i64, i64))
    -> Option<BlitArea> {
    let (mut sx, mut sy, mut dx, mut dy) = (i64::from(sx), i64::from(sy), i64::from(dx), i64::from(dy));
    let (mut width, mut height) = (i64::from(width), i64::from(height));
    if sx < 0 {
        dx -= sx;
        width += sx;
        sx = 0;
    }
    if sy < 0 {
        dy -= sy;
        height += sy;
        sy = 0;
    }
    if width <= 0 || height <= 0 {
        return None;
    }
    let (left, top) = (0.max(-dx), 0.max(-dy));
    let right = width.min(source.0 - sx).min(target.0 - dx);
    let bottom = height.min(source.1 - sy).min(target.1 - dy);
    (left < right && top < bottom).then_some(BlitArea { sx, sy, dx, dy, left, top, right, bottom })
}

// --- water effect --------------------------------------------------------------------------------------------------

/// Tiles of one water effect call: the 8x8 tiles at (`x` * 8 - `origin.0`, `y` * 8 - `origin.1`) clipped to `bounds`,
/// pushed with their grid keys; returns the bounding box of the written pixels (empty when none). `listed` ends false
/// when a tile is listed twice (the GPU pass needs every written pixel once).
pub fn water_tiles(list: impl Iterator<Item = (i16, i16)>, origin: (i32, i32), bounds: PixelRect,
    tiles: &mut Vec<PixelRect>, keys: &mut Vec<u32>, listed: &mut bool) -> PixelRect {
    tiles.clear();
    keys.clear();
    let mut written = PixelRect::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for (x, y) in list {
        let (left, top) = (i32::from(x) * 8 - origin.0, i32::from(y) * 8 - origin.1);
        let tile = PixelRect::new(left.max(bounds.left), top.max(bounds.top), (left + 8).min(bounds.right),
            (top + 8).min(bounds.bottom));
        if !nonempty(tile) {
            continue;
        }
        written = PixelRect::new(written.left.min(tile.left), written.top.min(tile.top), written.right.max(tile.right),
            written.bottom.max(tile.bottom));
        if *listed {
            tiles.push(tile);
            keys.push(u32::from(x as u16) | u32::from(y as u16) << 16);
        }
    }
    if *listed {
        keys.sort_unstable();
        *listed = keys.windows(2).all(|pair| pair[0] != pair[1]);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> PixelRect {
        PixelRect::new(left, top, right, bottom)
    }

    fn area(rects: &[PixelRect]) -> i64 {
        rects.iter().map(|r| i64::from(r.right - r.left) * i64::from(r.bottom - r.top)).sum()
    }

    #[test]
    fn header_flags() {
        assert_eq!(default_blend(1), 0x0100_0001);
        assert_eq!(default_blend(0x0200_0001), 0x0200_0001);
        assert_eq!(default_blend(2), 2);
        assert!(keyed(7) && keyed(0x0f) && !keyed(3));
        // Flags outside the toggle mask stay; toggled bits follow the request; blend byte 1 is added.
        assert_eq!(changed_flags(0x40, 0x01), 0x0100_0041);
        assert_eq!(changed_flags(0x0100_0041, 0x00), 0x40);
        assert_eq!(changed_flags(0x20, 0xffff_ffff), 0x0701_81b7);
        assert_eq!(created_pitch(3, true), 4);
        assert_eq!(created_pitch(3, false), 12);
        let palette = created_palette(0x80_8080, true);
        assert_eq!(&palette[..4], &[0, 0, 0, 0xff]);
        assert_eq!(&palette[0x80 * 4..0x81 * 4], &[0x80, 0x80, 0x80, 0]);
        assert_eq!(&palette[1020..], &[0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn names() {
        assert!(is_fast_forward_map(b"IMAGES/vollansichtskarte1280.BMP"));
        assert!(!is_fast_forward_map(b"images/Vollansichtskarte1920.bmp"));
        assert!(is_game_chrome(b"images/hauptscreene1280.bmp") && is_game_chrome(b"images/HauptscreenA1280.bmp"));
        assert!(is_banner(b"Images/Banner_Klein.tga"));
        assert!(is_main_menu_background(b"Images\\Options\\Hauptmenu.JPG"));
        assert!(!is_main_menu_background(b"images/options/hauptmenu.jp"));
        assert!(!is_main_menu_background(b"images\\options\\hauptmenu.jpg\0"));
        assert!(is_logical_layout_size(800, 600) && !is_logical_layout_size(1280, 1024));
        assert_eq!(map_asset_file(2560), "Vollansichtskarte2560.bmp");
        assert_eq!(map_asset_file(1680), "Vollansichtskarte1920.bmp");
        assert_eq!(chrome_capacity(b"images/HauptscreenE1280.bmp", ImageFormat::Indexed8, 284), Some(284 * 840));
        assert_eq!(chrome_capacity(b"images/HauptscreenA1280.bmp", ImageFormat::Bgra32, 0), Some(2276 * 4 * 42));
        assert_eq!(chrome_capacity(b"images/other.bmp", ImageFormat::Bgra32, 4), None);
    }

    #[test]
    fn clipper_union_and_difference() {
        let mut clipper = Clipper::default();
        let mut s = Scratch::default();
        assert!(clipper.change(r(0, 0, 10, 10), Operation::Union, &mut s));
        // Same rectangle again (remembered) and a rectangle inside: unchanged.
        assert!(!clipper.change(r(0, 0, 10, 10), Operation::Union, &mut s));
        assert!(!clipper.change(r(2, 2, 5, 5), Operation::Union, &mut s));
        // Overlap: only the part outside is appended.
        assert!(clipper.change(r(5, 5, 15, 15), Operation::Union, &mut s));
        assert_eq!(&clipper.rectangles[1..], &[r(5, 10, 15, 15), r(10, 5, 15, 10)]);
        assert_eq!(area(&clipper.rectangles), 100 + 25 + 50);
        assert_eq!(clipper.bounds(), r(0, 0, 15, 15));
        // Difference splits every rectangle around the cut and forgets the remembered unions.
        assert!(clipper.change(r(4, 4, 6, 6), Operation::Difference, &mut s));
        assert_eq!(area(&clipper.rectangles), 175 - 4);
        assert!(clipper.rectangles.iter().all(|&c| !intersects(c, r(4, 4, 6, 6))));
        assert!(clipper.change(r(0, 0, 10, 10), Operation::Union, &mut s));
        assert_eq!(area(&clipper.rectangles), 175);
        // Fully covered by several rectangles: unchanged.
        assert!(!clipper.change(r(8, 8, 12, 12), Operation::Union, &mut s));
        // Large coordinates are never remembered, but still deduplicated by coverage.
        assert!(clipper.change(r(40000, 0, 40010, 10), Operation::Union, &mut s));
        assert!(!clipper.change(r(40000, 0, 40010, 10), Operation::Union, &mut s));
        clipper.reset();
        assert!(clipper.rectangles.is_empty());
        assert_eq!(clipper.bounds(), PixelRect::default());
    }

    #[test]
    fn logical_draw_clips() {
        let clipper = [r(0, 0, 50, 50), r(60, 0, 700, 50), r(-10, 400, 20, 500)];
        let bounds = r(0, 0, 640, 480);
        let clip = r(10, 10, 100, 40);
        let mut out = Vec::new();
        draw_clips(0, clip, &clipper, bounds, &mut out);
        assert_eq!(out, [bounds]);
        draw_clips(1, clip, &clipper, bounds, &mut out);
        assert_eq!(out, [clip]);
        draw_clips(2, clip, &clipper, bounds, &mut out);
        assert_eq!(out, [r(0, 0, 50, 50), r(60, 0, 640, 50), r(0, 400, 20, 480)]);
        draw_clips(3, clip, &clipper, bounds, &mut out);
        assert_eq!(out, [r(10, 10, 50, 40), r(60, 10, 100, 40)]);
        draw_clips(4, clip, &clipper, bounds, &mut out);
        assert!(out.is_empty());
        draw_clips(1, r(700, 0, 800, 10), &clipper, bounds, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn cached_draw_clips() {
        let clipper = [r(0, 0, 50, 50), r(60, 0, 700, 50), r(0, 100, 640, 480)];
        let bounds = r(0, 0, 640, 480);
        let key = CacheKey {
            clipper: 1,
            version: 0,
            destination: 2,
            width: 1280,
            height: 960,
            screen: true,
            logical_width: 640,
            logical_height: 480,
        };
        let transform = ScreenTransform::new(640, 480, 1280, 960).unwrap();
        let mut cache = ClipperCache::default();
        let mut out = Vec::new();
        cache.clips(key, 2, r(0, 0, 0, 0), &clipper, bounds, Some(&transform), None, &mut out);
        assert_eq!(out, [r(0, 0, 100, 100), r(120, 0, 1280, 100), r(0, 200, 1280, 960)]);
        // The cache keeps its rectangles for the same key; the filter skips rectangles outside the draw.
        cache.clips(key, 2, r(0, 0, 0, 0), &[], bounds, Some(&transform), Some(r(0, 0, 10, 10)), &mut out);
        assert_eq!(out, [r(0, 0, 100, 100)]);
        // Mode 3 equals mapping the logical intersection.
        cache.clips(key, 3, r(40, 20, 70, 120), &clipper, bounds, Some(&transform), None, &mut out);
        assert_eq!(out, [r(80, 40, 100, 100), r(120, 40, 140, 100), r(80, 200, 140, 240)]);
        let mut logical = Vec::new();
        draw_clips(3, r(40, 20, 70, 120), &clipper, bounds, &mut logical);
        let mapped: Vec<_> = logical.iter().filter_map(|&c| map_clip(c, Some(&transform))).collect();
        assert_eq!(out, mapped);
        // A new key rebuilds; modes 0 / 1 map the bounds / clip rectangle.
        let unmapped = CacheKey { screen: false, ..key };
        cache.clips(unmapped, 2, r(0, 0, 0, 0), &clipper[..1], bounds, None, None, &mut out);
        assert_eq!(out, [r(0, 0, 50, 50)]);
        cache.clips(key, 0, r(0, 0, 0, 0), &clipper, bounds, Some(&transform), None, &mut out);
        assert_eq!(out, [r(0, 0, 1280, 960)]);
        cache.clips(key, 1, r(-5, -5, 10, 10), &clipper, bounds, Some(&transform), None, &mut out);
        assert_eq!(out, [r(0, 0, 20, 20)]);
        cache.clips(key, 3, r(650, 0, 700, 10), &clipper, bounds, Some(&transform), None, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn outside_clip_test() {
        let bounds = r(0, 0, 640, 480);
        assert_eq!(clip_margin(false, (640, 480), (1280, 960)), 1);
        assert_eq!(clip_margin(true, (640, 480), (320, 240)), 4);
        assert_eq!(clip_margin(true, (640, 480), (0, 240)), 1 << 20);
        // Mode 0: only the destination bounds; the margin widens the draw.
        assert!(!outside_clip(0, r(0, 0, 0, 0), PixelRect::default(), bounds, 1, 639, 0, 10, 10));
        assert!(outside_clip(0, r(0, 0, 0, 0), PixelRect::default(), bounds, 1, 641, 0, 10, 10));
        assert!(!outside_clip(0, r(0, 0, 0, 0), PixelRect::default(), bounds, 2, 641, 0, 10, 10));
        assert!(outside_clip(1, r(100, 100, 200, 200), PixelRect::default(), bounds, 1, 0, 0, 99, 99));
        assert!(!outside_clip(1, r(100, 100, 200, 200), PixelRect::default(), bounds, 1, 0, 0, 100, 100));
        assert!(outside_clip(2, r(0, 0, 0, 0), PixelRect::default(), bounds, 1, 0, 0, 10, 10));
        assert!(!outside_clip(3, r(0, 0, 50, 50), r(40, 40, 60, 60), bounds, 1, 45, 45, 1, 1));
        assert!(outside_clip(3, r(0, 0, 30, 30), r(40, 40, 60, 60), bounds, 1, 45, 45, 1, 1));
        // Modes outside 0..3 are left to the draw itself.
        assert!(!outside_clip(5, r(0, 0, 0, 0), PixelRect::default(), bounds, 1, 9999, 9999, 1, 1));
    }

    fn runs(x1: f32, y1: f32, x2: f32, y2: f32, clips: &[PixelRect]) -> Vec<(i32, i32, i32, i32)> {
        let mut out = Vec::new();
        line_runs(x1, y1, x2, y2, clips, |x, y, w, h, _| out.push((x, y, w, h)));
        out
    }

    #[test]
    fn lines() {
        let all = [r(-100, -100, 100, 100)];
        // Horizontal and vertical lines are one run, both end points included.
        assert_eq!(runs(0.0, 0.0, 4.0, 0.0, &all), [(0, 0, 5, 1)]);
        assert_eq!(runs(2.0, 5.0, 2.0, 1.0, &all), [(2, 1, 1, 5)]);
        // A point.
        assert_eq!(runs(3.4, 3.6, 3.4, 3.6, &all), [(3, 4, 1, 1)]);
        // Ties round to even.
        assert_eq!(runs(0.5, 2.5, 1.5, 2.5, &all), [(0, 2, 3, 1)]);
        // 45 degrees: one pixel per row.
        assert_eq!(runs(0.0, 0.0, 2.0, 2.0, &all), [(0, 0, 1, 1), (1, 1, 1, 1), (2, 2, 1, 1)]);
        // Shallow: exact halves round up (exact step), runs per row; drawn from the left end point.
        assert_eq!(runs(4.0, 1.0, 0.0, 0.0, &all), [(0, 0, 2, 1), (2, 1, 3, 1)]);
        // Steep and upwards: runs per column.
        assert_eq!(runs(0.0, 4.0, 1.0, 0.0, &all), [(0, 3, 1, 2), (1, 0, 1, 3)]);
        // Clipped per clip; the entry row at an exact half is left out of the second clip.
        assert_eq!(runs(0.0, 0.0, 4.0, 1.0, &[r(0, 0, 100, 1), r(0, 1, 100, 100)]), [(0, 0, 2, 1), (3, 1, 2, 1)]);
        assert_eq!(runs(0.0, 0.0, 9.0, 0.0, &[r(3, 0, 5, 1)]), [(3, 0, 2, 1)]);
        assert!(runs(f32::NAN, 0.0, 1.0, 1.0, &all).is_empty());
        assert!(runs(0.0, 0.0, 2.0e7, 1.0, &all).is_empty());
        assert!(runs(0.0, 0.0, 4.0, 0.0, &[]).is_empty());
    }

    /// Glyphs of `width` pixels in one row; `on(glyph, x, y)` sets a white pixel.
    fn glyphs(count: usize, width: usize, height: usize, on: impl Fn(usize, usize, usize) -> bool) -> (Vec<u8>, usize) {
        let pitch = count * width * 4;
        let mut pixels = vec![0u8; pitch * height];
        for g in 0..count {
            for y in 0..height {
                for x in 0..width {
                    if on(g, x, y) {
                        pixels[y * pitch + (g * width + x) * 4..][..4].copy_from_slice(&[0xff; 4]);
                    }
                }
            }
        }
        (pixels, pitch)
    }

    #[test]
    fn fonts() {
        assert_eq!(glyph_limit(80, 8), 10);
        assert_eq!(glyph_limit(8000, 8), 256);
        assert_eq!(glyph_limit(7, 8), 0);
        // Glyph 0 "A": pixels in columns 0..=2; glyph 1 "B": empty; glyph 2 " ": column 5.
        let (pixels, pitch) = glyphs(3, 8, 2, |g, x, _| (g == 0 && x <= 2) || (g == 2 && x == 5));
        let font = build_font(b"AB ", &pixels, pitch, 8, 2, 1, 3, false, -1).unwrap();
        assert_eq!(font.widths, [4, 4, 7]);
        assert!(font.kerning.is_empty());
        assert_eq!(font.header[FONT_MAP + b'A' as usize], 0);
        assert_eq!(font.header[FONT_MAP + b' ' as usize], 2);
        assert_eq!(&font.header[FONT_GLYPH_COUNT..FONT_GLYPH_COUNT + 4], &3u32.to_le_bytes());
        assert_eq!(&font.header[0x120..0x124], &1i32.to_le_bytes());
        let map = &font.header[FONT_MAP..FONT_MAP + 256];
        assert_eq!(text_width(map, &font.widths, None, 3, b"AB "), 15);
        assert_eq!(text_width(map, &font.widths, None, 3, b""), 0);
        let fixed = build_font(b"AB", &pixels, pitch, 8, 2, 1, 3, false, 6).unwrap();
        assert_eq!(fixed.widths, [6, 6]);
        // Kerned: P (row 0: x 0..=2, row 1: x 0) and Q (row 0: x 2, row 1: x 0..=2) fit together; glyph 0 (also every
        // unmapped character) and '/' are never kerned.
        let (pixels, pitch) = glyphs(4, 8, 2, |g, x, y| match g {
            1 => x <= 2 && (y == 0 || x == 0),
            2 => x <= 2 && (y == 1 || x == 2),
            3 => x == 0,
            _ => false,
        });
        let font = build_font(b"xPQ/", &pixels, pitch, 8, 2, 0, 3, true, -1).unwrap();
        assert_eq!(font.widths, [4, 3, 3, 4]);
        assert_eq!(font.kerning.len(), 16);
        assert_eq!(font.kerning[4 + 2], 1);
        assert_eq!(font.kerning[2 * 4 + 1], 3);
        assert_eq!(font.kerning[4 + 3], 2);
        assert_eq!(font.kerning[3 * 4 + 1], 3);
        assert_eq!(font.kerning[1], 3);
        let map = &font.header[FONT_MAP..FONT_MAP + 256];
        assert_eq!(text_width(map, &font.widths, Some(&font.kerning), 4, b"PQP"), 1 + 3 + 3);
        // Glyph 0 as the next glyph uses the width.
        assert_eq!(text_width(map, &font.widths, Some(&font.kerning), 4, b"Px"), 3 + 4);
        // A glyph wider than its cell is the original's unsupported case.
        assert!(build_font(b"xP", &pixels, pitch, 8, 2, 9, 3, true, -1).is_err());
    }

    #[test]
    fn fills() {
        let mut pixel = [10, 20, 30, 40];
        clear_pixel(&mut pixel, 0xff01_0203);
        assert_eq!(pixel, [3, 2, 1, 0xff]);
        let mut pixel = [200, 100, 0];
        clear_pixel(&mut pixel, 0x8000_0000 | 0x00_00ff);
        assert_eq!(pixel, [127 + 99, 49, 0]);
        let mut pixel = [100, 200, 50, 200];
        fill_pixel(&mut pixel, 0x8080_8080, 2);
        assert_eq!(pixel, [50, 100, 25, 100]);
        let mut pixel = [100, 200, 50, 7];
        fill_pixel(&mut pixel, 0x0010_2030, 3);
        assert_eq!(pixel, [148, 232, 66, 0xff]);
        let mut pixel = [1, 2, 3, 4];
        fill_pixel(&mut pixel, 0xff10_2030, 1);
        assert_eq!(pixel, [0x30, 0x20, 0x10, 0xff]);
        let mut pixel = [255, 0, 0];
        fill_pixel(&mut pixel, 0x4000_00ff, 0);
        assert_eq!(pixel, [63 + 190, 0, 0]);
        assert_eq!(fill_draw(0x8010_2030, 2), ([0x30, 0x20, 0x10, 0x80], BlendMode::Multiply, 0xffff_ffff));
        assert_eq!(fill_draw(0x8010_2030, 3), ([0x30, 0x20, 0x10, 0xff], BlendMode::Additive, 0xffff_ffff));
        assert_eq!(fill_draw(0xff10_2030, 1), ([0x30, 0x20, 0x10, 0xff], BlendMode::Opaque, 0xffff_ffff));
        assert_eq!(fill_draw(0x4010_2030, 1), ([0x30, 0x20, 0x10, 0xff], BlendMode::FillAlpha, 0x40ff_ffff));
    }

    #[test]
    fn draw_choices() {
        let choice =
            |flags, blend, indexed, keyed, color| draw_choice(flags, blend, indexed, keyed, color, false, false, false);
        // Blend byte 1: keyed copy with white, alpha with colour flags 3 or a non-white constant colour.
        assert_eq!(choice(7, 1, false, true, 0xffff_ffff),
            DrawChoice { blend: BlendMode::Opaque, sampling: Sampling::SglFixedPoint, key: true });
        assert_eq!(choice(3, 1, false, false, 0xffff_ffff).blend, BlendMode::Alpha);
        assert_eq!(choice(7, 1, false, true, 0x80ff_ffff),
            DrawChoice { blend: BlendMode::Alpha, sampling: Sampling::SglFixedPoint, key: false });
        assert!(choice(7, 1, true, true, 0x80ff_ffff).key);
        assert_eq!(choice(0, 2, false, false, 0xffff_ffff).blend, BlendMode::Multiply);
        assert_eq!(choice(0, 2, false, false, 0xff80_ffff).blend, BlendMode::MultiplyModulated);
        assert_eq!(choice(0, 3, false, false, 0x00ff_ffff).blend, BlendMode::Additive);
        assert_eq!(choice(0, 3, false, false, 0xffff_00ff).blend, BlendMode::AdditiveModulated);
        assert_eq!(choice(0, 5, false, false, 0xffff_ffff).blend, BlendMode::Multiply2);
        assert_eq!(choice(0, 5, true, false, 0xffff_ffff).blend, BlendMode::Opaque);
        assert_eq!(choice(7, 9, false, true, 0x1234_5678),
            DrawChoice { blend: BlendMode::Opaque, sampling: Sampling::SglFixedPoint, key: false });
        // Flag 0x10: bilinear for enlarged copies without key; menu text: sharp sampling for alpha draws.
        assert_eq!(draw_choice(0x10, 0, false, false, 0xffff_ffff, true, true, false).sampling, Sampling::SglBilinear);
        assert_eq!(draw_choice(0x10, 0, false, false, 0xffff_ffff, true, false, false).sampling,
            Sampling::SglFixedPoint);
        assert_eq!(draw_choice(0x17, 1, false, true, 0xffff_ffff, true, true, false).sampling,
            Sampling::SglFixedPoint);
        assert_eq!(draw_choice(3, 1, false, false, 0xffff_ffff, false, false, true).sampling, Sampling::PresentSharp);
        assert_eq!(draw_choice(3, 1, true, false, 0xffff_ffff, false, false, true).sampling, Sampling::SglFixedPoint);
    }

    #[test]
    fn stretch_cuts() {
        let s = |sx, sy, dx, dy, width, height, dw, dh| Stretch { sx, sy, dx, dy, width, height, dw, dh };
        assert_eq!(s(0, 0, 0, 0, 0, 1, 1, 1).cut_origin(), None);
        assert_eq!(s(-2, 0, 10, 0, 4, 4, 8, 4).cut_origin(), Some(s(0, 0, 14, 0, 2, 4, 4, 4)));
        assert_eq!(s(0, -1, 0, 10, 4, 4, 4, 4).cut_origin(), Some(s(0, 0, 0, 11, 4, 3, 4, 3)));
        assert_eq!(s(-4, 0, 0, 0, 4, 4, 4, 4).cut_origin(), None);
        assert_eq!(s(2, 0, 0, 0, 4, 4, 8, 8).cut_to(4, 4), Some(s(2, 0, 0, 0, 2, 4, 4, 8)));
        assert_eq!(s(0, 0, 0, 0, 4, 4, 4, 4).cut_to(4, 4), Some(s(0, 0, 0, 0, 4, 4, 4, 4)));
        assert_eq!(s(4, 0, 0, 0, 4, 4, 4, 4).cut_to(4, 4), None);
        assert_eq!(s(3, 0, 0, 0, 4, 4, 1, 4).cut_to(4, 4), None);
    }

    #[test]
    fn blit_areas() {
        let a = blit_area(-2, 0, 0, 0, 10, 10, (100, 100), (100, 100)).unwrap();
        assert_eq!((a.sx, a.dx, a.left, a.right, a.bottom), (0, 2, 0, 8, 10));
        let a = blit_area(0, 0, -3, 95, 10, 10, (100, 100), (100, 100)).unwrap();
        assert_eq!((a.left, a.top, a.right, a.bottom), (3, 0, 10, 5));
        let a = blit_area(95, 0, 0, 0, 10, 10, (100, 100), (100, 100)).unwrap();
        assert_eq!(a.right, 5);
        assert_eq!(blit_area(-10, 0, 0, 0, 10, 10, (100, 100), (100, 100)), None);
        assert_eq!(blit_area(0, 0, 100, 0, 10, 10, (100, 100), (100, 100)), None);
    }

    #[test]
    fn water_tile_list() {
        let (mut tiles, mut keys, mut listed) = (Vec::new(), Vec::new(), true);
        let written = water_tiles([(1, 1), (2, 1), (0, 0)].into_iter(), (4, 0), r(0, 0, 100, 12), &mut tiles, &mut keys,
            &mut listed);
        assert_eq!(tiles, [r(4, 8, 12, 12), r(12, 8, 20, 12), r(0, 0, 4, 8)]);
        assert_eq!(written, r(0, 0, 20, 12));
        assert!(listed);
        let written = water_tiles([(1, 1), (1, 1)].into_iter(), (0, 0), r(0, 0, 100, 100), &mut tiles, &mut keys,
            &mut listed);
        assert_eq!(written, r(8, 8, 16, 16));
        assert!(!listed);
        let mut listed = true;
        let written =
            water_tiles([(50, 50)].into_iter(), (0, 0), r(0, 0, 100, 100), &mut tiles, &mut keys, &mut listed);
        assert!(!nonempty(written) && tiles.is_empty() && listed);
    }
}
