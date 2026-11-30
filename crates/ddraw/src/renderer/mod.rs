//! Surface renderer (spec/ddraw.md §4): game surfaces as Direct3D 11 textures with CPU / GPU copies kept in step, and
//! draws queued in layers so that independent draws share instanced calls. This module holds the host-testable part
//! (argument checks, written regions, BGR conversion, readback copy, the layer queue); [`gpu`] owns the device,
//! textures and transfers (Windows x86).

#[cfg(all(windows, target_arch = "x86"))]
pub mod gpu;

use crate::compositor::{BlendMode, Clip, PreparedDraw, Rect, Sampling};
use crate::error::{zeroed, Error};
use crate::image::{DecodedImage, ImageFormat};
use core::ffi::c_void;
use core::ptr::null_mut;
use std::borrow::Cow;

/// Work of one frame, shown by the FPS overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCounters {
    pub draws: u32,
    pub readbacks: u32,
    pub uploads: u32,
    pub transfer_bytes: u64,
    /// `QueryPerformanceCounter` ticks spent in readbacks (including the GPU wait) and in uploads.
    pub readback_ticks: i64,
    pub upload_ticks: i64,
}

/// A queue holding this many draws is recorded before the next one.
pub const QUEUE_LIMIT: usize = 1024;
/// Side of a layer grid cell, pixels.
const CELL: i32 = 16;
/// Draws listed per cell; more set the cell to "more than listed".
const CELL_CAPACITY: usize = 6;

/// `u32` size as a non-negative `i32` coordinate.
pub fn coordinate(value: u32) -> i32 {
    value.min(i32::MAX as u32) as i32
}

pub fn is_empty(rect: Clip) -> bool {
    rect.left >= rect.right || rect.top >= rect.bottom
}

pub fn intersect(a: Clip, b: Clip) -> Clip {
    Clip { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) }
}

/// Bounding box of `dirty` and `area`; an empty `dirty` gives `area`.
pub fn union(dirty: Clip, area: Clip) -> Clip {
    if is_empty(dirty) {
        return area;
    }
    Clip {
        left: dirty.left.min(area.left),
        top: dirty.top.min(area.top),
        right: dirty.right.max(area.right),
        bottom: dirty.bottom.max(area.bottom),
    }
}

/// Rows of `pitch` bytes hold the whole image.
pub fn image_valid(image: &DecodedImage) -> bool {
    !image.pixels.is_empty()
        && image.pitch as u64 >= image.width as u64 * image.format.bytes_per_pixel() as u64
        && image.pitch as u64 * image.height as u64 <= image.pixels.len() as u64
}

/// Pixel coordinate of a float edge: rounded down (`up` = false) or up, clamped to `low..=high`.
pub fn bound(value: f32, low: i32, high: i32, up: bool) -> i32 {
    let rounded = if up { value.ceil() } else { value.floor() };
    (rounded.clamp(-1.0e9, 1.0e9) as i32).clamp(low, high)
}

/// Pixels a draw can write (for blended draws also the background pixels it reads): the destination rectangle within
/// the clip and the target.
pub fn written(destination: Rect, clip: Clip, width: i32, height: i32) -> Clip {
    Clip {
        left: bound(destination.left, 0, width, false).max(clip.left.clamp(0, width)),
        top: bound(destination.top, 0, height, false).max(clip.top.clamp(0, height)),
        right: bound(destination.right, 0, width, true).min(clip.right.clamp(0, width)),
        bottom: bound(destination.bottom, 0, height, true).min(clip.bottom.clamp(0, height)),
    }
}

/// Clipping in the pixel shader lets draws of different clips share a call; the quad is then shaded within the run's
/// common scissor, so it is used only where the quad is small or mostly visible (never for `PresentSharp`).
pub fn clip_in_shader(destination: Rect, written: Clip, sampling: Sampling, width: i32, height: i32) -> bool {
    if is_empty(written) || sampling == Sampling::PresentSharp {
        return false;
    }
    let quad = (bound(destination.right, 0, width, true) - bound(destination.left, 0, width, false)) as u64
        * (bound(destination.bottom, 0, height, true) - bound(destination.top, 0, height, false)) as u64;
    let visible = (written.right - written.left) as u64 * (written.bottom - written.top) as u64;
    quad <= (visible * 2).max(4096)
}

/// Source pixels a self-copy reads: the SGL samplers load texels in [floor(left), ceil(right)); one more texel covers
/// float rounding on the fractional path.
pub fn snapshot_region(source: Rect, width: i32, height: i32) -> Clip {
    Clip {
        left: bound(source.left, 0, width, false),
        top: bound(source.top, 0, height, false),
        right: (bound(source.right, 0, width, true) + 1).min(width),
        bottom: (bound(source.bottom, 0, height, true) + 1).min(height),
    }
}

/// Pixels the water effect reads: up to 128 pixels beyond the area, within the limit size.
pub fn water_read(area: Clip, limit_width: u32, limit_height: u32, width: u32, height: u32) -> Option<Clip> {
    const MARGIN: i32 = 128;
    let right = coordinate(limit_width.min(width)).min(area.right.saturating_add(MARGIN));
    let bottom = coordinate(limit_height.min(height)).min(area.bottom.saturating_add(MARGIN));
    let left = area.left.saturating_sub(MARGIN).max(0).min(right - 1);
    let top = area.top.saturating_sub(MARGIN).max(0).min(bottom - 1);
    let read = Clip { left, top, right, bottom };
    (left >= 0 && top >= 0 && !is_empty(read)).then_some(read)
}

/// Argument checks of a water draw on a BGRA surface.
pub fn water_args_valid(id: usize, image: &DecodedImage, tiles: usize, heights: usize, area: Clip, limit: (u32, u32))
    -> bool {
    id != 0
        && tiles != 0
        && heights != 0
        && limit.0 != 0
        && limit.1 != 0
        && image.format == ImageFormat::Bgra32
        && image_valid(image)
        && area.left >= 0
        && area.top >= 0
        && !is_empty(area)
        && area.right <= coordinate(image.width)
        && area.bottom <= coordinate(image.height)
}

/// Argument checks of a draw (surface ids are the game's texture addresses, never 0). A self-copy reads and writes one
/// surface; a mask is an indexed image of the source's layout and goes with the alpha mask blend only.
#[allow(clippy::too_many_arguments)]
pub fn draw_valid(source_id: usize, source: &DecodedImage, mask: Option<(usize, &DecodedImage)>, target_id: usize,
    target: &DecodedImage, key: Option<u32>, blend: BlendMode, self_copy: bool) -> bool {
    use ImageFormat::*;
    if source_id == 0 || target_id == 0 || (source_id == target_id) != self_copy {
        return false;
    }
    if mask.is_some_and(|(id, _)| id == 0 || id == target_id) || (blend == BlendMode::AlphaMask) != mask.is_some() {
        return false;
    }
    if !matches!(target.format, Bgra32 | Bgr24) || !image_valid(source) || !image_valid(target) {
        return false;
    }
    if source.format == Indexed8 && source.palette.len() != 1024 {
        return false;
    }
    if let Some((_, mask)) = mask {
        if source.format != Indexed8
            || mask.format != Indexed8
            || (mask.width, mask.height, mask.pitch) != (source.width, source.height, source.pitch)
            || (!mask.palette.is_empty() && mask.palette.len() != 1024)
            || !image_valid(mask)
        {
            return false;
        }
    }
    !(blend != BlendMode::Opaque && key.is_some() && !(source.format == Indexed8 && blend == BlendMode::Alpha))
}

/// Pixels to upload and their pitch: BGRA and indexed images as they are, BGR converted to BGRA with alpha 0xff.
pub fn as_bgra(image: &DecodedImage) -> Result<(Cow<'_, [u8]>, u32), Error> {
    if image.format != ImageFormat::Bgr24 {
        return Ok((Cow::Borrowed(&image.pixels), image.pitch));
    }
    if image.width > u32::MAX / 4
        || (image.pitch as u64) < image.width as u64 * 3
        || image.pitch as u64 * image.height as u64 > image.pixels.len() as u64
    {
        return Err(Error::InvalidArg);
    }
    let mut converted = zeroed(image.width as u64 * image.height as u64 * 4)?;
    let (width, pitch) = (image.width as usize, image.pitch as usize);
    if width != 0 {
        for (target, source) in converted.chunks_exact_mut(width * 4).zip(image.pixels.chunks(pitch)) {
            for (output, input) in target.chunks_exact_mut(4).zip(source.chunks_exact(3)) {
                output[..3].copy_from_slice(input);
                output[3] = 0xff;
            }
        }
    }
    Ok((Cow::Owned(converted), image.width * 4))
}

/// Copies `region` of mapped BGRA rows of `row_pitch` bytes into a BGRA or BGR image. The caller checks that the
/// region lies in the image, that `row_pitch` holds an image row, and that `mapped` reaches the region's last pixel.
pub fn read_back(mapped: &[u8], row_pitch: usize, image: &mut DecodedImage, region: Clip) {
    let (left, right, pitch) = (region.left as usize, region.right as usize, image.pitch as usize);
    let bgr = image.format == ImageFormat::Bgr24;
    for y in region.top as usize..region.bottom as usize {
        let input = &mapped[y * row_pitch + left * 4..y * row_pitch + right * 4];
        let row = &mut image.pixels[y * pitch..];
        if bgr {
            for (output, pixel) in row[left * 3..right * 3].chunks_exact_mut(3).zip(input.chunks_exact(4)) {
                output.copy_from_slice(&pixel[..3]);
            }
        } else {
            row[left * 4..right * 4].copy_from_slice(input);
        }
    }
}

/// Bytes of mapped rows up to the last pixel of `region`.
pub fn mapped_len(row_pitch: usize, region: Clip) -> usize {
    (region.bottom as usize - 1) * row_pitch + region.right as usize * 4
}

/// A queued draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pending {
    pub draw: PreparedDraw,
    /// Target texture.
    pub texture: *mut c_void,
    /// Copy texture of the target that `copy` is copied into before the draw (exact blending); null without one.
    pub background: *mut c_void,
    pub copy: Clip,
    /// Pixels the draw writes; empty when it writes none.
    pub written: Clip,
    pub layer: u32,
}

/// A 16x16-pixel cell of the queued target: one more than the highest layer of a queued draw touching it, and the
/// first queued draws touching it (`count` above the capacity: more than listed).
#[derive(Clone, Copy, Default)]
struct Cell {
    highest: u32,
    count: u16,
    draws: [u16; CELL_CAPACITY],
}

/// The background copies recorded before the draws of a layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copies {
    None,
    /// Each blended draw copies its own region.
    Each,
    /// Many blended draws share one copy of their bounding box: it holds the same pixels for each of them, because the
    /// layer's other draws are recorded after the copy.
    Merged { background: *mut c_void, texture: *mut c_void, bounds: Clip },
}

/// Draws to one target, queued in layers: a draw goes one layer above the highest queued draw it may overlap, so the
/// draws of a layer write disjoint pixels. Overlapping draws keep their order, and every pixel ends up as if the draws
/// had been recorded one at a time. A background copy taken at the start of a layer equals one taken right before its
/// draw because every earlier draw that writes the copied pixels lies in a lower layer.
pub struct Queue {
    pending: Vec<Pending>,
    /// Target texture of the queued draws; null when empty.
    target: *mut c_void,
    order: Vec<u32>,
    starts: Vec<u32>,
    grid: Vec<Cell>,
    cells: Vec<u32>,
    columns: u32,
    rows: u32,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            target: null_mut(),
            order: Vec::new(),
            starts: Vec::new(),
            grid: Vec::new(),
            cells: Vec::new(),
            columns: 0,
            rows: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn target(&self) -> *mut c_void {
        self.target
    }

    /// Layer of a draw that writes `written` (non-empty, inside the target) on a target of this size.
    pub fn assign_layer(&mut self, width: u32, height: u32, written: Clip) -> Result<u32, Error> {
        let columns = width.div_ceil(CELL as u32);
        let rows = height.div_ceil(CELL as u32);
        if (columns, rows) != (self.columns, self.rows) {
            // Only one target has queued draws, and the grid is cleared with every flush.
            let cells = columns as usize * rows as usize;
            self.grid.clear();
            self.cells.clear();
            self.columns = 0;
            self.rows = 0;
            self.grid.try_reserve_exact(cells).map_err(|_| Error::OutOfMemory)?;
            self.cells.try_reserve_exact(cells).map_err(|_| Error::OutOfMemory)?;
            self.grid.resize(cells, Cell::default());
            self.columns = columns;
            self.rows = rows;
        }
        let (first_column, last_column) = ((written.left / CELL) as usize, ((written.right - 1) / CELL) as usize);
        let (first_row, last_row) = ((written.top / CELL) as usize, ((written.bottom - 1) / CELL) as usize);
        let columns = columns as usize;
        // One above the highest queued draw this one overlaps: exactly for the draws listed in the cells, and through
        // the cell's highest layer where more draws touched a cell than it lists.
        let mut layer = 0;
        for row in first_row..=last_row {
            for cell in &self.grid[row * columns + first_column..=row * columns + last_column] {
                if cell.count as usize > CELL_CAPACITY {
                    layer = layer.max(cell.highest);
                    continue;
                }
                for &entry in &cell.draws[..cell.count as usize] {
                    let queued = &self.pending[entry as usize];
                    let other = queued.written;
                    if other.left < written.right
                        && written.left < other.right
                        && other.top < written.bottom
                        && written.top < other.bottom
                    {
                        layer = layer.max(queued.layer + 1);
                    }
                }
            }
        }
        let index = self.pending.len() as u16;
        for row in first_row..=last_row {
            for column in first_column..=last_column {
                let cell_index = row * columns + column;
                let cell = &mut self.grid[cell_index];
                if cell.highest == 0 {
                    self.cells.push(cell_index as u32);
                }
                cell.highest = cell.highest.max(layer + 1);
                if (cell.count as usize) < CELL_CAPACITY {
                    cell.draws[cell.count as usize] = index;
                    cell.count += 1;
                } else {
                    cell.count = CELL_CAPACITY as u16 + 1;
                }
            }
        }
        Ok(layer)
    }

    pub fn push(&mut self, pending: Pending) -> Result<(), Error> {
        if self.pending.capacity() == 0 {
            self.pending.try_reserve(QUEUE_LIMIT).map_err(|_| Error::OutOfMemory)?;
            self.order.try_reserve(QUEUE_LIMIT).map_err(|_| Error::OutOfMemory)?;
            self.starts.try_reserve(QUEUE_LIMIT + 1).map_err(|_| Error::OutOfMemory)?;
        }
        self.pending.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        self.target = pending.texture;
        self.pending.push(pending);
        Ok(())
    }

    /// Orders the draws by layer (a counting sort: a layer is below the queue length), and within a layer by pipeline
    /// inputs so that draws sharing them are neighbours (draws of one layer write disjoint pixels, so their order is
    /// free). Returns the `(start, end)` ranges of [`Self::ordered`] per layer.
    pub fn sort(&mut self) -> Vec<(usize, usize)> {
        let Self { pending, order, starts, .. } = self;
        let layers = pending.iter().map(|p| p.layer + 1).max().unwrap_or(0) as usize;
        starts.clear();
        starts.resize(layers + 1, 0);
        for queued in pending.iter() {
            starts[queued.layer as usize + 1] += 1;
        }
        for layer in 0..layers {
            starts[layer + 1] += starts[layer];
        }
        let mut ranges = Vec::with_capacity(layers);
        for layer in 0..layers {
            if starts[layer] < starts[layer + 1] {
                ranges.push((starts[layer] as usize, starts[layer + 1] as usize));
            }
        }
        order.clear();
        order.resize(pending.len(), 0);
        for (index, queued) in pending.iter().enumerate() {
            let slot = &mut starts[queued.layer as usize];
            order[*slot as usize] = index as u32;
            *slot += 1;
        }
        for &(start, end) in &ranges {
            order[start..end].sort_unstable_by_key(|&index| {
                let draw = &pending[index as usize].draw;
                let clip = draw.clip;
                (
                    draw.pixel_shader as usize,
                    draw.blend_state as usize,
                    draw.blend_factor,
                    draw.resources.map(|r| r as usize),
                    draw.clip_in_shader,
                    (clip.left, clip.top, clip.right, clip.bottom),
                    index,
                )
            });
        }
        ranges
    }

    /// Queued draws of `start..end` in [`Self::sort`] order.
    pub fn ordered(&self, start: usize, end: usize) -> impl Iterator<Item = &Pending> + '_ {
        self.order[start..end].iter().map(move |&index| &self.pending[index as usize])
    }

    /// Background copies of the layer `start..end`: one merged copy for 16 or more blended draws.
    pub fn copies(&self, start: usize, end: usize) -> Copies {
        let mut blended = 0;
        let mut background = null_mut();
        let mut bounds = Clip { left: i32::MAX, top: i32::MAX, right: i32::MIN, bottom: i32::MIN };
        for queued in self.ordered(start, end).filter(|q| !q.background.is_null()) {
            blended += 1;
            background = queued.background;
            bounds = union(bounds, queued.copy);
        }
        match blended {
            0 => Copies::None,
            1..=15 => Copies::Each,
            _ => Copies::Merged { background, texture: self.pending[self.order[start] as usize].texture, bounds },
        }
    }

    /// Empties the queue and its grid; returns the target the draws were queued for.
    pub fn clear(&mut self) -> *mut c_void {
        for &cell in &self.cells {
            self.grid[cell as usize] = Cell::default();
        }
        self.cells.clear();
        self.pending.clear();
        core::mem::replace(&mut self.target, null_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::Geometry;

    fn clip(left: i32, top: i32, right: i32, bottom: i32) -> Clip {
        Clip { left, top, right, bottom }
    }

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect { left, top, right, bottom }
    }

    fn image(format: ImageFormat, width: u32, height: u32) -> DecodedImage {
        let pitch = width * format.bytes_per_pixel();
        let palette = if format == ImageFormat::Indexed8 { vec![0; 1024] } else { Vec::new() };
        DecodedImage { width, height, pitch, format, pixels: vec![0; (pitch * height) as usize], palette }
    }

    fn prepared(shader: usize) -> PreparedDraw {
        PreparedDraw {
            target: null_mut(),
            target_width: 64,
            target_height: 64,
            clip: clip(0, 0, 64, 64),
            pixel_shader: shader as *mut c_void,
            blend_state: null_mut(),
            blend_factor: 0xff,
            resources: [null_mut(); 5],
            geometry: Geometry::default(),
            clip_in_shader: false,
        }
    }

    fn queue_draw(queue: &mut Queue, shader: usize, written: Clip, background: bool) -> u32 {
        let layer = queue.assign_layer(64, 64, written).unwrap();
        let background = if background { 0x100 as *mut c_void } else { null_mut() };
        let pending = Pending { draw: prepared(shader), texture: 0x200 as *mut c_void, background, copy: written, written, layer };
        queue.push(pending).unwrap();
        layer
    }

    #[test]
    fn regions() {
        assert_eq!(bound(2.5, 0, 10, false), 2);
        assert_eq!(bound(2.5, 0, 10, true), 3);
        assert_eq!(bound(-4.0, 0, 10, false), 0);
        assert_eq!(bound(f32::INFINITY, 0, 10, true), 10);
        assert_eq!(written(rect(-5.0, 2.2, 30.5, 8.0), clip(1, 0, 20, 100), 25, 6), clip(1, 2, 20, 6));
        assert!(is_empty(written(rect(0.0, 0.0, 4.0, 4.0), clip(5, 0, 9, 9), 16, 16)));
        assert_eq!(union(Clip::default(), clip(1, 2, 3, 4)), clip(1, 2, 3, 4));
        assert_eq!(union(clip(0, 5, 2, 6), clip(1, 2, 3, 4)), clip(0, 2, 3, 6));
        assert_eq!(intersect(clip(0, 0, 10, 10), clip(5, -3, 20, 4)), clip(5, 0, 10, 4));
        assert_eq!(snapshot_region(rect(1.5, 0.0, 3.2, 2.0), 4, 8), clip(1, 0, 4, 3));
        assert_eq!(coordinate(u32::MAX), i32::MAX);
    }

    #[test]
    fn shader_clipping_choice() {
        let full = rect(0.0, 0.0, 100.0, 100.0);
        assert!(clip_in_shader(full, clip(0, 0, 100, 60), Sampling::SglFixedPoint, 200, 200));
        assert!(!clip_in_shader(full, clip(0, 0, 100, 40), Sampling::SglFixedPoint, 200, 200));
        assert!(!clip_in_shader(full, clip(0, 0, 100, 60), Sampling::PresentSharp, 200, 200));
        assert!(!clip_in_shader(full, Clip::default(), Sampling::Center, 200, 200));
        // Small quads always qualify.
        assert!(clip_in_shader(rect(0.0, 0.0, 64.0, 64.0), clip(0, 0, 1, 1), Sampling::Center, 200, 200));
    }

    #[test]
    fn water_region() {
        assert_eq!(water_read(clip(10, 200, 50, 300), 640, 480, 800, 600), Some(clip(0, 72, 178, 428)));
        assert_eq!(water_read(clip(700, 10, 790, 20), 640, 480, 800, 600), Some(clip(572, 0, 640, 148)));
        assert_eq!(water_read(clip(0, 0, 1, 1), 0, 480, 800, 600), None);
        let surface = image(ImageFormat::Bgra32, 32, 16);
        assert!(water_args_valid(1, &surface, 1, 1, clip(0, 0, 32, 16), (32, 16)));
        assert!(!water_args_valid(1, &surface, 1, 1, clip(0, 0, 33, 16), (32, 16)));
        assert!(!water_args_valid(1, &surface, 0, 1, clip(0, 0, 8, 8), (32, 16)));
        assert!(!water_args_valid(1, &image(ImageFormat::Bgr24, 32, 16), 1, 1, clip(0, 0, 8, 8), (32, 16)));
    }

    #[test]
    fn draw_arguments() {
        use BlendMode::*;
        let (bgra, indexed, target) =
            (image(ImageFormat::Bgra32, 8, 8), image(ImageFormat::Indexed8, 8, 8), image(ImageFormat::Bgra32, 16, 16));
        assert!(draw_valid(1, &bgra, None, 2, &target, None, Opaque, false));
        assert!(!draw_valid(1, &bgra, None, 1, &target, None, Opaque, false));
        assert!(draw_valid(1, &target, None, 1, &target, None, Opaque, true));
        assert!(!draw_valid(0, &bgra, None, 2, &target, None, Opaque, false));
        assert!(!draw_valid(1, &target, None, 2, &indexed, None, Opaque, false));
        // Keys only with opaque draws and indexed alpha.
        assert!(draw_valid(1, &bgra, None, 2, &target, Some(0), Opaque, false));
        assert!(!draw_valid(1, &bgra, None, 2, &target, Some(0), Alpha, false));
        assert!(draw_valid(1, &indexed, None, 2, &target, Some(0), Alpha, false));
        // Masks: indexed, same layout, alpha mask blend only.
        let mask = image(ImageFormat::Indexed8, 8, 8);
        assert!(draw_valid(1, &indexed, Some((3, &mask)), 2, &target, None, AlphaMask, false));
        assert!(!draw_valid(1, &indexed, Some((3, &mask)), 2, &target, None, Alpha, false));
        assert!(!draw_valid(1, &indexed, None, 2, &target, None, AlphaMask, false));
        assert!(!draw_valid(1, &indexed, Some((2, &mask)), 2, &target, None, AlphaMask, false));
        assert!(!draw_valid(1, &indexed, Some((3, &image(ImageFormat::Indexed8, 8, 4))), 2, &target, None, AlphaMask, false));
        assert!(!draw_valid(1, &bgra, Some((3, &mask)), 2, &target, None, AlphaMask, false));
        let mut short = bgra.clone();
        short.pixels.truncate(10);
        assert!(!draw_valid(1, &short, None, 2, &target, None, Opaque, false));
        let mut no_palette = indexed.clone();
        no_palette.palette.clear();
        assert!(!draw_valid(1, &no_palette, None, 2, &target, None, Opaque, false));
    }

    #[test]
    fn bgr_conversion() {
        let image = DecodedImage {
            width: 2,
            height: 2,
            pitch: 8,
            format: ImageFormat::Bgr24,
            pixels: vec![1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0],
            palette: Vec::new(),
        };
        let (pixels, pitch) = as_bgra(&image).unwrap();
        assert_eq!(pitch, 8);
        assert_eq!(&*pixels, &[1, 2, 3, 0xff, 4, 5, 6, 0xff, 7, 8, 9, 0xff, 10, 11, 12, 0xff]);
        let bgra = DecodedImage { format: ImageFormat::Bgra32, ..image.clone() };
        assert!(matches!(as_bgra(&bgra).unwrap().0, Cow::Borrowed(_)));
        let short = DecodedImage { pitch: 5, ..image };
        assert_eq!(as_bgra(&short).err(), Some(Error::InvalidArg));
    }

    #[test]
    fn readback_copy() {
        let mapped: Vec<u8> = (0..48).collect();
        let mut bgra = image(ImageFormat::Bgra32, 2, 3);
        let region = clip(1, 1, 2, 3);
        read_back(&mapped[..mapped_len(16, region)], 16, &mut bgra, region);
        assert_eq!(bgra.pixels, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 21, 22, 23, 0, 0, 0, 0, 36, 37, 38, 39]);
        let mut bgr = image(ImageFormat::Bgr24, 2, 2);
        read_back(&mapped, 16, &mut bgr, clip(0, 1, 2, 2));
        assert_eq!(bgr.pixels, [0, 0, 0, 0, 0, 0, 16, 17, 18, 20, 21, 22]);
    }

    #[test]
    fn layers() {
        let mut queue = Queue::new();
        assert_eq!(queue_draw(&mut queue, 1, clip(0, 0, 10, 10), false), 0);
        // Same cell, no overlap.
        assert_eq!(queue_draw(&mut queue, 1, clip(10, 0, 16, 10), false), 0);
        assert_eq!(queue_draw(&mut queue, 1, clip(5, 5, 12, 12), false), 1);
        assert_eq!(queue_draw(&mut queue, 1, clip(11, 11, 20, 20), false), 2);
        assert_eq!(queue_draw(&mut queue, 1, clip(40, 40, 50, 50), false), 0);
        assert_eq!(queue.target(), 0x200 as *mut c_void);
        assert_eq!(queue.clear(), 0x200 as *mut c_void);
        assert!(queue.is_empty() && queue.target().is_null());
        assert_eq!(queue_draw(&mut queue, 1, clip(5, 5, 12, 12), false), 0);
    }

    #[test]
    fn full_cell() {
        let mut queue = Queue::new();
        // Six disjoint draws in one cell are listed; the seventh marks it full.
        for x in 0..7 {
            assert_eq!(queue_draw(&mut queue, 1, clip(x, 0, x + 1, 1), false), 0);
        }
        // A full cell puts any later draw touching it above its highest layer.
        assert_eq!(queue_draw(&mut queue, 1, clip(15, 15, 16, 16), false), 1);
        assert_eq!(queue_draw(&mut queue, 1, clip(16, 0, 17, 1), false), 0);
    }

    #[test]
    fn order_and_copies() {
        let mut queue = Queue::new();
        queue_draw(&mut queue, 3, clip(0, 0, 4, 4), false);
        queue_draw(&mut queue, 1, clip(2, 2, 6, 6), true);
        queue_draw(&mut queue, 2, clip(8, 0, 12, 4), false);
        queue_draw(&mut queue, 1, clip(20, 0, 24, 4), false);
        let ranges = queue.sort();
        assert_eq!(ranges, [(0, 3), (3, 4)]);
        let shaders: Vec<usize> = queue.ordered(0, 4).map(|p| p.draw.pixel_shader as usize).collect();
        assert_eq!(shaders, [1, 2, 3, 1]);
        assert_eq!(queue.copies(0, 3), Copies::None);
        assert_eq!(queue.copies(3, 4), Copies::Each);

        let mut queue = Queue::new();
        // One draw per cell: one layer.
        for index in 0..16 {
            let (x, y) = (index % 4 * 16, index / 4 * 16);
            assert_eq!(queue_draw(&mut queue, 1, clip(x, y, x + 2, y + 3), true), 0);
        }
        assert_eq!(queue.sort(), [(0, 16)]);
        let merged = Copies::Merged { background: 0x100 as *mut c_void, texture: 0x200 as *mut c_void, bounds: clip(0, 0, 50, 51) };
        assert_eq!(queue.copies(0, 16), merged);
    }
}
