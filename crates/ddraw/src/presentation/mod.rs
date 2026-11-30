//! Presentation (spec/ddraw.md §4): the game's screen surface scaled into the window through a swap chain, windowed /
//! borderless window placement, and the FPS overlay. This module holds the host-testable part (windowed client fit,
//! frame styles, window position, overlay statistics, text and pixels); [`gpu`] owns the swap chain and the window
//! (Windows x86).

#[cfg(all(windows, target_arch = "x86"))]
pub mod gpu;

use crate::compositor::Rect;
use crate::renderer::FrameCounters;

pub const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
pub const WS_MINIMIZEBOX: u32 = 0x0002_0000;
pub const WS_THICKFRAME: u32 = 0x0004_0000;
pub const WS_SYSMENU: u32 = 0x0008_0000;
pub const WS_CAPTION: u32 = 0x00c0_0000;
pub const WS_MAXIMIZE: u32 = 0x0100_0000;
pub const WS_MINIMIZE: u32 = 0x2000_0000;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_OVERLAPPEDWINDOW: u32 = WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;

/// Window frame bits owned by windowed presentation. The game strips caption and frame bits on every mode change; only
/// these bits are restored, so system state such as `WS_MAXIMIZE` or `WS_VISIBLE` is untouched.
pub const WINDOWED_FRAME_BITS: u32 = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_POPUP;
/// Smallest client area of a windowed window the user can resize to.
pub const MINIMUM_WINDOWED_CLIENT: (i32, i32) = (320, 240);

/// `style` with a normal resizable frame.
pub fn windowed_style(style: u32) -> u32 {
    (style & !WINDOWED_FRAME_BITS) | WS_OVERLAPPEDWINDOW
}

/// `style` without a frame, as a popup.
pub fn borderless_style(style: u32) -> u32 {
    (style & !WS_OVERLAPPEDWINDOW) | WS_POPUP
}

/// Client size for a windowed render size: the render size when it fits, otherwise the largest aspect-correct size
/// within the available client area. `None` when nothing fits.
pub fn fit_windowed_client(render_width: u32, render_height: u32, available_width: i32, available_height: i32)
    -> Option<(i32, i32)> {
    if render_width == 0 || render_height == 0 || available_width <= 0 || available_height <= 0 {
        return None;
    }
    if render_width <= available_width as u32 && render_height <= available_height as u32 {
        return Some((render_width as i32, render_height as i32));
    }
    let (width, height) = (render_width as i64, render_height as i64);
    let (available_w, available_h) = (available_width as i64, available_height as i64);
    if available_w * height <= available_h * width {
        Some((available_width, ((available_w * height / width) as i32).max(1)))
    } else {
        Some((((available_h * width / height) as i32).max(1), available_height))
    }
}

/// `std::clamp`: `low` when below it, otherwise `high` when above it.
fn clamp(value: i32, low: i32, high: i32) -> i32 {
    if value < low {
        low
    } else if high < value {
        high
    } else {
        value
    }
}

/// Top-left corner of a window of `size` in the work area (`left`, `top`, `right`, `bottom`): centred, or `prior`
/// clamped into the work area.
pub fn windowed_position(work: (i32, i32, i32, i32), size: (i32, i32), prior: Option<(i32, i32)>) -> (i32, i32) {
    let (left, top, right, bottom) = work;
    match prior {
        Some((x, y)) => (clamp(x, left, right - size.0), clamp(y, top, bottom - size.1)),
        None => (left + (right - left - size.0) / 2, top + (bottom - top - size.1) / 2),
    }
}

pub const MAX_CHARACTERS: usize = 80;
pub const GLYPH_WIDTH: u32 = 5;
pub const GLYPH_HEIGHT: u32 = 7;
pub const PADDING: u32 = 2;
pub const TEXTURE_WIDTH: u32 = PADDING * 2 + MAX_CHARACTERS as u32 * (GLYPH_WIDTH + 1);
pub const TEXTURE_HEIGHT: u32 = PADDING * 2 + GLYPH_HEIGHT;
pub const BACKGROUND: u32 = 0xff10_1010;
pub const FOREGROUND: u32 = 0xffff_ff00;
const IDLE_TEXT: &str = "-- fps";

/// 5x7 glyphs, the most significant of the five bits is the left column.
const GLYPHS: [(u8, [u8; GLYPH_HEIGHT as usize]); 22] = [
    (b'0', [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e]),
    (b'1', [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e]),
    (b'2', [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f]),
    (b'3', [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e]),
    (b'4', [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02]),
    (b'5', [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e]),
    (b'6', [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e]),
    (b'7', [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08]),
    (b'8', [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e]),
    (b'9', [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c]),
    (b'.', [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c]),
    (b'-', [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00]),
    (b'f', [0x06, 0x09, 0x08, 0x1c, 0x08, 0x08, 0x08]),
    (b'p', [0x00, 0x00, 0x1e, 0x11, 0x1e, 0x10, 0x10]),
    (b's', [0x00, 0x00, 0x0f, 0x10, 0x0e, 0x01, 0x1e]),
    (b'm', [0x00, 0x00, 0x1a, 0x15, 0x15, 0x11, 0x11]),
    (b'a', [0x00, 0x00, 0x0e, 0x01, 0x0f, 0x11, 0x0f]),
    (b'x', [0x00, 0x00, 0x11, 0x0a, 0x04, 0x0a, 0x11]),
    (b'd', [0x01, 0x01, 0x0d, 0x13, 0x11, 0x11, 0x0f]),
    (b'r', [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10]),
    (b'b', [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x1e]),
    (b'u', [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0d]),
];

fn glyph(character: u8) -> Option<&'static [u8; GLYPH_HEIGHT as usize]> {
    GLYPHS.iter().find(|(c, _)| *c == character).map(|(_, rows)| rows)
}

/// Frame statistics drawn into the top-left corner of the presented image: frames per second, average frame time and
/// the longest frame of the last half second, measured between presents, plus the renderer work per frame.
pub struct FpsOverlay {
    text: String,
    pixels: Vec<u32>,
    text_width: u32,
    pixels_dirty: bool,
    totals: FrameCounters,
    frequency: i64,
    previous: i64,
    window_start: i64,
    longest: i64,
    frames: u32,
}

impl Default for FpsOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl FpsOverlay {
    pub fn new() -> Self {
        Self {
            text: IDLE_TEXT.to_owned(),
            pixels: vec![BACKGROUND; (TEXTURE_WIDTH * TEXTURE_HEIGHT) as usize],
            text_width: 0,
            pixels_dirty: true,
            totals: FrameCounters::default(),
            frequency: 0,
            previous: 0,
            window_start: 0,
            longest: 0,
            frames: 0,
        }
    }

    pub fn reset(&mut self) {
        self.text.clear();
        self.text.push_str(IDLE_TEXT);
        self.pixels_dirty = true;
        self.previous = 0;
        self.window_start = 0;
        self.longest = 0;
        self.frames = 0;
        self.totals = FrameCounters::default();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// A present at tick `now` of a counter with `frequency` ticks per second; `counters` = the work of the frame it
    /// ends. The text changes every half second.
    pub fn frame_presented(&mut self, now: i64, frequency: i64, counters: &FrameCounters) {
        self.frequency = frequency;
        if self.previous != 0 {
            self.longest = self.longest.max(now - self.previous);
            self.frames += 1;
            let totals = &mut self.totals;
            totals.draws = totals.draws.wrapping_add(counters.draws);
            totals.readbacks = totals.readbacks.wrapping_add(counters.readbacks);
            totals.uploads = totals.uploads.wrapping_add(counters.uploads);
            totals.transfer_bytes = totals.transfer_bytes.wrapping_add(counters.transfer_bytes);
            totals.readback_ticks = totals.readback_ticks.wrapping_add(counters.readback_ticks);
            totals.upload_ticks = totals.upload_ticks.wrapping_add(counters.upload_ticks);
        } else {
            self.window_start = now;
        }
        self.previous = now;
        let elapsed = now - self.window_start;
        if self.frames != 0 && frequency != 0 && elapsed * 2 >= frequency {
            let seconds = elapsed as f64 / frequency as f64;
            let frames = self.frames as f64;
            self.update_text(frames / seconds, seconds * 1000.0 / frames, self.longest as f64 * 1000.0 / frequency as f64);
            self.window_start = now;
            self.longest = 0;
            self.frames = 0;
            self.totals = FrameCounters::default();
        }
    }

    fn update_text(&mut self, fps: f64, average_ms: f64, longest_ms: f64) {
        let frames = if self.frames != 0 { self.frames as f64 } else { 1.0 };
        let tick_ms = if self.frequency != 0 { 1000.0 / self.frequency as f64 / frames } else { 0.0 };
        let t = &self.totals;
        let mut text = format!(
            "{fps:.0} fps {average_ms:.1} ms max {longest_ms:.1} dr {:.0} rb {:.1} {:.1}ms up {:.1} {:.1}ms mb {:.1}",
            t.draws as f64 / frames,
            t.readbacks as f64 / frames,
            t.readback_ticks as f64 * tick_ms,
            t.uploads as f64 / frames,
            t.upload_ticks as f64 * tick_ms,
            t.transfer_bytes as f64 / frames / 1_048_576.0,
        );
        // ASCII only; the original's buffer holds MAX_CHARACTERS characters.
        text.truncate(MAX_CHARACTERS);
        self.text = text;
        self.pixels_dirty = true;
    }

    /// The next [`Self::pixels`] redraws the text (a new texture).
    pub fn invalidate(&mut self) {
        self.pixels_dirty = true;
    }

    /// The text as BGRA rows of [`TEXTURE_WIDTH`] pixels when it changed since the last call; `None` otherwise.
    pub fn pixels(&mut self) -> Option<&[u32]> {
        if !self.pixels_dirty {
            return None;
        }
        self.pixels.fill(BACKGROUND);
        let mut x = PADDING;
        for character in self.text.bytes() {
            if x + GLYPH_WIDTH > TEXTURE_WIDTH - PADDING {
                break;
            }
            if let Some(rows) = glyph(character) {
                for (row, bits) in rows.iter().enumerate() {
                    let start = (PADDING as usize + row) * TEXTURE_WIDTH as usize + x as usize;
                    for column in 0..GLYPH_WIDTH as usize {
                        if bits & (0x10 >> column) != 0 {
                            self.pixels[start + column] = FOREGROUND;
                        }
                    }
                }
            }
            x += GLYPH_WIDTH + 1;
        }
        self.text_width = TEXTURE_WIDTH.min(x - 1 + PADDING);
        self.pixels_dirty = false;
        Some(self.pixels.as_slice())
    }

    /// Width of the drawn text in texture pixels, valid after [`Self::pixels`].
    pub fn text_width(&self) -> u32 {
        self.text_width
    }
}

/// Where the overlay texture's text goes in a target of `target_height`: scaled by 2 or more (one step per 540 lines)
/// with a margin of four scaled pixels.
pub fn overlay_destination(text_width: u32, target_height: u32) -> Rect {
    let scale = (target_height / 540).max(2);
    let margin = (4 * scale) as f32;
    Rect {
        left: margin,
        top: margin,
        right: margin + (text_width * scale) as f32,
        bottom: margin + (TEXTURE_HEIGHT * scale) as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windowed_client_fits_work_area() {
        assert_eq!(fit_windowed_client(2560, 1440, 2554, 1361), Some((2419, 1361)));
        assert_eq!(fit_windowed_client(1920, 1080, 2554, 1361), Some((1920, 1080)));
        assert_eq!(fit_windowed_client(1920, 1080, 0, 1361), None);
        assert_eq!(fit_windowed_client(0, 1080, 2554, 1361), None);
        // Width-limited: 1280x1024 in 1000x2000 keeps the aspect.
        assert_eq!(fit_windowed_client(1280, 1024, 1000, 2000), Some((1000, 800)));
    }

    #[test]
    fn windowed_style_restores_the_frame() {
        // The original executable strips the frame on every mode change.
        let game = 0x1000_0000 | 0x0400_0000 | WS_SYSMENU | WS_MINIMIZEBOX | WS_POPUP;
        let style = windowed_style(game);
        assert_eq!(style & WS_CAPTION, WS_CAPTION);
        assert_ne!(style & WS_THICKFRAME, 0);
        assert_ne!(style & WS_MAXIMIZEBOX, 0);
        assert_eq!(style & WS_POPUP, 0);
        assert_eq!(style & 0x1400_0000, 0x1400_0000);
        assert_eq!(borderless_style(style), (style & !WS_OVERLAPPEDWINDOW) | WS_POPUP);
        assert_eq!(borderless_style(style) & WS_CAPTION, 0);
    }

    #[test]
    fn window_position_centres_or_clamps() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(windowed_position(work, (1296, 1063), None), (312, -11));
        assert_eq!(windowed_position(work, (800, 600), None), (560, 220));
        assert_eq!(windowed_position(work, (800, 600), Some((1500, -20))), (1120, 0));
        assert_eq!(windowed_position(work, (800, 600), Some((100, 200))), (100, 200));
    }

    #[test]
    fn fps_text_after_half_a_second() {
        let mut overlay = FpsOverlay::new();
        let frame = FrameCounters { draws: 3, uploads: 1, transfer_bytes: 1_048_576, ..FrameCounters::default() };
        overlay.frame_presented(1000, 1000, &frame);
        for tick in 1..50 {
            overlay.frame_presented(1000 + tick * 10, 1000, &frame);
            assert_eq!(overlay.text(), "-- fps");
        }
        overlay.frame_presented(1500, 1000, &frame);
        assert_eq!(overlay.text(), "100 fps 10.0 ms max 10.0 dr 3 rb 0.0 0.0ms up 1.0 0.0ms mb 1.0");
        overlay.reset();
        assert_eq!(overlay.text(), "-- fps");
    }

    #[test]
    fn fps_pixels_draw_glyphs_once() {
        let mut overlay = FpsOverlay::new();
        let pixels = overlay.pixels().unwrap().to_vec();
        let width = TEXTURE_WIDTH as usize;
        assert_eq!(pixels[0], BACKGROUND);
        // '-' fills row 3 of the first glyph.
        let row = (PADDING as usize + 3) * width;
        assert!(pixels[row + 2..row + 7].iter().all(|&p| p == FOREGROUND));
        assert_eq!(pixels[row + 7], BACKGROUND);
        assert_eq!(overlay.text_width(), 2 + 6 * 6 - 1 + 2);
        assert!(overlay.pixels().is_none());
        overlay.invalidate();
        assert!(overlay.pixels().is_some());
    }

    #[test]
    fn overlay_scales_with_target_height() {
        assert_eq!(overlay_destination(39, 1080), Rect { left: 8.0, top: 8.0, right: 86.0, bottom: 30.0 });
        assert_eq!(overlay_destination(39, 2160), Rect { left: 16.0, top: 16.0, right: 172.0, bottom: 60.0 });
        assert_eq!(overlay_destination(39, 480).left, 8.0);
    }
}
