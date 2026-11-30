//! Mapping of the game's logical screen onto an output (back buffer or window client), uniform scale, centred
//! (letterbox / pillarbox) (spec/ddraw.md §4).
//!
//! Pixel rule: an output pixel belongs to a mapped clip when its centre lies inside it, the rule the rasterizer applies
//! to the draws themselves. Adjacent logical clips map to adjacent pixel ranges without overlap or gap (translucent
//! draws split at a seam are blended once).

/// Rectangle in output coordinates (vertex positions).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// Pixel rectangle, right / bottom exclusive (Win32 `RECT` layout).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PixelRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }
}

/// Mouse point mapped from the client area back to the logical screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientPoint {
    /// Logical coordinates clamped to `[0, logical)` (kept for drag / release outside the picture).
    pub x: f32,
    pub y: f32,
    /// The point lies on the mapped picture (not on a border bar).
    pub inside: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScreenTransform {
    pub logical_width: u32,
    pub logical_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl ScreenTransform {
    /// None: a zero extent.
    pub fn new(logical_width: u32, logical_height: u32, output_width: u32, output_height: u32) -> Option<Self> {
        if logical_width == 0 || logical_height == 0 || output_width == 0 || output_height == 0 {
            return None;
        }
        let (lw, lh, ow, oh) = (logical_width as f64, logical_height as f64, output_width as f64, output_height as f64);
        let scale = (ow / lw).min(oh / lh);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        Some(Self {
            logical_width,
            logical_height,
            output_width,
            output_height,
            scale,
            offset_x: (ow - lw * scale) / 2.0,
            offset_y: (oh - lh * scale) / 2.0,
        })
    }

    /// Logical -> intermediate (render target) -> output, as one transform.
    pub fn composed(
        logical_width: u32,
        logical_height: u32,
        intermediate_width: u32,
        intermediate_height: u32,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        let first = Self::new(logical_width, logical_height, intermediate_width, intermediate_height)?;
        let second = Self::new(intermediate_width, intermediate_height, output_width, output_height)?;
        let scale = first.scale * second.scale;
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        Some(Self {
            logical_width,
            logical_height,
            output_width,
            output_height,
            scale,
            offset_x: second.offset_x + first.offset_x * second.scale,
            offset_y: second.offset_y + first.offset_y * second.scale,
        })
    }

    pub fn map(&self, r: Rect) -> Rect {
        Rect {
            left: (self.offset_x + r.left as f64 * self.scale) as f32,
            top: (self.offset_y + r.top as f64 * self.scale) as f32,
            right: (self.offset_x + r.right as f64 * self.scale) as f32,
            bottom: (self.offset_y + r.bottom as f64 * self.scale) as f32,
        }
    }

    /// Output pixels of a logical clip by the pixel rule, clamped to the output. None: empty.
    pub fn map_clip(&self, clip: PixelRect) -> Option<PixelRect> {
        let x = |v: i32| clamp_pixel(pixel_edge(self.offset_x + v as f64 * self.scale), self.output_width);
        let y = |v: i32| clamp_pixel(pixel_edge(self.offset_y + v as f64 * self.scale), self.output_height);
        let r = PixelRect::new(x(clip.left), y(clip.top), x(clip.right), y(clip.bottom));
        (r.left < r.right && r.top < r.bottom).then_some(r)
    }

    /// Output pixels outside the mapped logical screen (border bars) by the pixel rule of [`Self::map_clip`]: bars and
    /// picture cover the output exactly once. Returns the bars and their count (0 to 4).
    pub fn border_rectangles(&self) -> ([PixelRect; 4], usize) {
        let mut bars = [PixelRect::default(); 4];
        let Some(inner) = self.map_clip(PixelRect::new(0, 0, self.logical_width as i32, self.logical_height as i32))
        else {
            return (bars, 0);
        };
        let (w, h) = (self.output_width as i32, self.output_height as i32);
        let mut n = 0;
        let mut push = |r: PixelRect| {
            bars[n] = r;
            n += 1;
        };
        if inner.top > 0 {
            push(PixelRect::new(0, 0, w, inner.top));
        }
        if inner.bottom < h {
            push(PixelRect::new(0, inner.bottom, w, h));
        }
        if inner.left > 0 {
            push(PixelRect::new(0, inner.top, inner.left, inner.bottom));
        }
        if inner.right < w {
            push(PixelRect::new(inner.right, inner.top, w, inner.bottom));
        }
        (bars, n)
    }

    /// Output point -> logical point. None: outside the logical screen.
    pub fn inverse(&self, output_x: f32, output_y: f32) -> Option<(f32, f32)> {
        let x = (output_x as f64 - self.offset_x) / self.scale;
        let y = (output_y as f64 - self.offset_y) / self.scale;
        if x < 0.0 || y < 0.0 || x >= self.logical_width as f64 || y >= self.logical_height as f64 {
            return None;
        }
        Some((x as f32, y as f32))
    }

    /// Client pixel (of a client area of any size showing the output) -> logical point, sampled at the pixel centre.
    /// None: invalid transform, client size or coordinate.
    pub fn inverse_client_point(
        &self,
        client_x: f32,
        client_y: f32,
        client_width: u32,
        client_height: u32,
    ) -> Option<ClientPoint> {
        if self.logical_width == 0
            || self.logical_height == 0
            || self.output_width == 0
            || self.output_height == 0
            || self.scale <= 0.0
            || client_width == 0
            || client_height == 0
            || !client_x.is_finite()
            || !client_y.is_finite()
        {
            return None;
        }
        let (lw, lh) = (self.logical_width as f64, self.logical_height as f64);
        let output_x = (client_x as f64 + 0.5) * self.output_width as f64 / client_width as f64;
        let output_y = (client_y as f64 + 0.5) * self.output_height as f64 / client_height as f64;
        let inside = output_x >= self.offset_x
            && output_x < self.offset_x + lw * self.scale
            && output_y >= self.offset_y
            && output_y < self.offset_y + lh * self.scale;
        let mut x = ((output_x - self.offset_x) / self.scale).clamp(0.0, lw) as f32;
        let mut y = ((output_y - self.offset_y) / self.scale).clamp(0.0, lh) as f32;
        if x >= self.logical_width as f32 {
            x = (self.logical_width as f32).next_down();
        }
        if y >= self.logical_height as f32 {
            y = (self.logical_height as f32).next_down();
        }
        Some(ClientPoint { x, y, inside })
    }
}

/// First pixel whose centre lies at or beyond a mapped edge.
pub fn pixel_edge(coordinate: f64) -> f64 {
    (coordinate - 0.5).ceil()
}

fn clamp_pixel(coordinate: f64, extent: u32) -> i32 {
    coordinate.clamp(0.0, extent as f64) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    fn full(w: f32, h: f32) -> Rect {
        Rect { left: 0.0, top: 0.0, right: w, bottom: h }
    }

    #[test]
    fn logical_800x600_on_outputs() {
        for (w, h, scale, ox, oy) in [
            (1024, 768, 1.28, 0.0, 0.0),
            (1280, 1024, 1.6, 0.0, 32.0),
            (1600, 900, 1.5, 200.0, 0.0),
            (1920, 1080, 1.8, 240.0, 0.0),
            (2560, 1440, 2.4, 320.0, 0.0),
        ] {
            let t = ScreenTransform::new(800, 600, w, h).unwrap();
            assert!(near(t.scale, scale, 1e-6) && near(t.offset_x, ox, 1e-6) && near(t.offset_y, oy, 1e-6));
            let b = t.map(full(800.0, 600.0));
            assert!(near(b.left as f64, ox, 1e-4) && near(b.top as f64, oy, 1e-4));
            assert!(near(b.right as f64, ox + 800.0 * scale, 1e-4) && near(b.bottom as f64, oy + 600.0 * scale, 1e-4));
            let c = t.map_clip(PixelRect::new(0, 0, 800, 600)).unwrap();
            let expect = PixelRect::new(ox as i32, oy as i32, (ox + 800.0 * scale) as i32, (oy + 600.0 * scale) as i32);
            assert_eq!(c, expect);
            let (px, py) = ((ox + 400.0 * scale) as f32, (oy + 300.0 * scale) as f32);
            let (lx, ly) = t.inverse(px, py).unwrap();
            assert!((lx - 400.0).abs() <= 1e-4 && (ly - 300.0).abs() <= 1e-4);
            let p = t.inverse_client_point(2.0 * px - 0.5, 2.0 * py - 0.5, w * 2, h * 2).unwrap();
            assert!(p.inside && (p.x - 400.0).abs() <= 1e-4 && (p.y - 300.0).abs() <= 1e-4);
        }
    }

    #[test]
    fn render_sizes_on_qhd() {
        for (w, h, scale, ox, oy) in [
            (1024u32, 768u32, 1.875, 320.0, 0.0),
            (1280, 1024, 1.40625, 380.0, 0.0),
            (1600, 900, 1.6, 0.0, 0.0),
            (1920, 1080, 4.0 / 3.0, 0.0, 0.0),
            (2560, 1440, 1.0, 0.0, 0.0),
        ] {
            let t = ScreenTransform::new(w, h, 2560, 1440).unwrap();
            assert!(near(t.scale, scale, 1e-6) && near(t.offset_x, ox, 1e-6) && near(t.offset_y, oy, 1e-6));
            let v = t.map(full(w as f32, h as f32));
            assert!(near(v.left as f64, ox, 1e-4) && near(v.top as f64, oy, 1e-4));
            assert!(near(v.right as f64, ox + w as f64 * scale, 1e-4));
            assert!(near(v.bottom as f64, oy + h as f64 * scale, 1e-4));
            let cx = (ox + w as f64 * scale / 2.0) as f32;
            let cy = (oy + h as f64 * scale / 2.0) as f32;
            let (rx, ry) = t.inverse(cx, cy).unwrap();
            assert!((rx - w as f32 / 2.0).abs() <= 1e-4 && (ry - h as f32 / 2.0).abs() <= 1e-4);
        }
    }

    #[test]
    fn fractional_and_edges() {
        let t = ScreenTransform::new(800, 600, 1600, 900).unwrap();
        let f = t.map(Rect { left: 1.0, top: 1.0, right: 2.0, bottom: 2.0 });
        assert!((f.left - 201.5).abs() <= 1e-4);
        assert_eq!(t.map_clip(PixelRect::new(1, 1, 2, 2)), Some(PixelRect::new(201, 1, 203, 3)));
        assert_eq!(t.inverse(0.0, 450.0), None);
        let p = t.inverse_client_point(0.0, 450.0, 1600, 900).unwrap();
        assert!(!p.inside && p.x == 0.0 && (0.0..600.0).contains(&p.y));
        let p = t.inverse_client_point(1599.0, 450.0, 1600, 900).unwrap();
        assert!(!p.inside && (0.0..800.0).contains(&p.x));
        assert_eq!(t.inverse_client_point(1.0, 1.0, 0, 900), None);
        assert_eq!(ScreenTransform::new(0, 600, 1920, 1080), None);
        assert_eq!(ScreenTransform::new(800, 600, 0, 1080), None);
    }

    #[test]
    fn pillarbox_edges_on_qhd() {
        for (w, h, first, last) in [(1024u32, 768u32, 320.0f32, 2239.0f32), (1280, 1024, 380.0, 2179.0)] {
            let t = ScreenTransform::new(w, h, 2560, 1440).unwrap();
            let p = t.inverse_client_point(first - 1.0, 720.0, 2560, 1440).unwrap();
            assert!(!p.inside && p.x == 0.0);
            assert!(t.inverse_client_point(first, 720.0, 2560, 1440).unwrap().inside);
            assert!(t.inverse_client_point(last, 720.0, 2560, 1440).unwrap().inside);
            let p = t.inverse_client_point(last + 1.0, 720.0, 2560, 1440).unwrap();
            assert!(!p.inside && p.x >= 0.0 && p.x < w as f32);
        }
    }

    #[test]
    fn composed() {
        let t = ScreenTransform::composed(800, 600, 1280, 1024, 2560, 1440).unwrap();
        assert!(near(t.scale, 2.25, 1e-6) && near(t.offset_x, 380.0, 1e-6) && near(t.offset_y, 45.0, 1e-6));
        let r = t.map(Rect { left: 720.0, top: 120.0, right: 740.0, bottom: 140.0 });
        for (v, e) in [r.left, r.top, r.right, r.bottom].into_iter().zip([2000.0, 315.0, 2045.0, 360.0]) {
            assert!((v - e).abs() <= 1e-4);
        }
        let t = ScreenTransform::composed(800, 600, 1600, 900, 2560, 1440).unwrap();
        assert!(near(t.scale, 2.4, 1e-6) && near(t.offset_x, 320.0, 1e-6) && near(t.offset_y, 0.0, 1e-6));
        assert_eq!(ScreenTransform::composed(800, 600, 0, 900, 2560, 1440), None);
    }

    /// Clips sharing a logical edge share the mapped edge (options menu splits dirty regions at the pointer).
    #[test]
    fn adjacent_clips_share_edges() {
        let t = ScreenTransform::new(800, 600, 2560, 1440).unwrap();
        let a = t.map_clip(PixelRect::new(526, 242, 648, 265)).unwrap();
        let b = t.map_clip(PixelRect::new(648, 242, 729, 265)).unwrap();
        assert!(a.right == b.left && a.right == 1875);
        for edge in 1..600 {
            let a = t.map_clip(PixelRect::new(0, 0, edge, edge)).unwrap();
            let b = t.map_clip(PixelRect::new(edge, edge, 800, 600)).unwrap();
            assert!(a.right == b.left && a.bottom == b.top);
            let mapped = t.offset_x + edge as f64 * t.scale;
            assert!(a.right as f64 - 0.5 < mapped + 1e-9 && a.right as f64 + 0.5 >= mapped - 1e-9);
        }
    }

    /// Bars and picture cover every output pixel exactly once.
    #[test]
    fn borders_cover_once() {
        for (w, h, count) in
            [(2560u32, 1440u32, 2usize), (1920, 1080, 2), (1600, 900, 2), (1280, 1024, 2), (1366, 768, 2), (1600, 1200, 0)]
        {
            let t = ScreenTransform::new(800, 600, w, h).unwrap();
            let (bars, n) = t.border_rectangles();
            assert_eq!(n, count);
            let inner = t.map_clip(PixelRect::new(0, 0, 800, 600)).unwrap();
            let mut hits = vec![0u8; (w * h) as usize];
            let mut cover = |r: &PixelRect| {
                for y in r.top..r.bottom {
                    for x in r.left..r.right {
                        hits[y as usize * w as usize + x as usize] += 1;
                    }
                }
            };
            cover(&inner);
            for r in &bars[..n] {
                assert!(r.left >= 0 && r.top >= 0 && r.right <= w as i32 && r.bottom <= h as i32);
                assert!(r.left < r.right && r.top < r.bottom);
                cover(r);
            }
            assert!(hits.iter().all(|&v| v == 1));
        }
        let (bars, n) = ScreenTransform::new(800, 600, 2560, 1440).unwrap().border_rectangles();
        assert_eq!(n, 2);
        assert_eq!(bars[0], PixelRect::new(0, 0, 320, 1440));
        assert_eq!(bars[1], PixelRect::new(2240, 0, 2560, 1440));
    }
}
