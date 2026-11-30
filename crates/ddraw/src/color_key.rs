//! Colour key: the game's current transparent colour (`sgl_SetColorKey`) and its application to decoded pixels and
//! palettes (spec/ddraw.md §4).

use crate::image::{DecodedImage, ImageFormat};
use std::sync::atomic::{AtomicU32, Ordering};

static KEY: AtomicU32 = AtomicU32::new(0);

/// The current key as last set (`initialize` stores `0xff000000`).
pub fn get() -> u32 {
    KEY.load(Ordering::Relaxed)
}

/// Device creation state.
pub fn initialize() {
    KEY.store(0xff00_0000, Ordering::Relaxed);
}

/// `sgl_SetColorKey`: stores the RGB part of `value`, returns the previous key.
pub fn set(value: u32) -> u32 {
    KEY.swap(value & 0x00ff_ffff, Ordering::Relaxed)
}

/// Keyed `Bgra32` pixels: alpha 0 where the RGB equals `key`, 255 elsewhere. Other formats and unkeyed images are
/// unchanged.
pub fn apply(image: &mut DecodedImage, key: u32, keyed: bool) {
    if !keyed || image.format != ImageFormat::Bgra32 || image.pitch == 0 {
        return;
    }
    let width = image.width as usize * 4;
    for row in image.pixels.chunks_mut(image.pitch as usize).take(image.height as usize) {
        let len = width.min(row.len());
        for pixel in row[..len].chunks_exact_mut(4) {
            let rgb = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]);
            pixel[3] = if rgb == key { 0 } else { 0xff };
        }
    }
}

/// Keyed palette (256 BGRA entries): alpha 0 on entries whose RGB equals `key`; other entries unchanged.
pub fn apply_palette(palette: &mut [u8], key: u32, keyed: bool) {
    if !keyed || palette.len() < 1024 {
        return;
    }
    for entry in palette[..1024].chunks_exact_mut(4) {
        if u32::from_le_bytes([entry[0], entry[1], entry[2], 0]) == key {
            entry[3] = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_masks_and_returns_previous() {
        initialize();
        assert_eq!(set(0x12ab_cdef), 0xff00_0000);
        assert_eq!(get(), 0x00ab_cdef);
        assert_eq!(set(0x0000_ff00), 0x00ab_cdef);
        assert_eq!(set(0), 0x0000_ff00);
    }

    fn bgra(width: u32, height: u32, pitch: u32, pixels: Vec<u8>) -> DecodedImage {
        DecodedImage { width, height, pitch, pixels, ..Default::default() }
    }

    #[test]
    fn apply_to_pixels() {
        // Row 1: key (alpha 0x80), other colour (alpha 0); padding byte 9 untouched.
        let mut image = bgra(2, 1, 9, vec![0x56, 0x34, 0x12, 0x80, 1, 2, 3, 0, 9]);
        apply(&mut image, 0x12_3456, true);
        assert_eq!(image.pixels, [0x56, 0x34, 0x12, 0, 1, 2, 3, 0xff, 9]);

        let original = vec![0x56, 0x34, 0x12, 0x80];
        let mut unkeyed = bgra(1, 1, 4, original.clone());
        apply(&mut unkeyed, 0x12_3456, false);
        assert_eq!(unkeyed.pixels, original);

        let mut indexed = bgra(4, 1, 4, original.clone());
        indexed.format = ImageFormat::Indexed8;
        apply(&mut indexed, 0x12_3456, true);
        assert_eq!(indexed.pixels, original);

        // Rows past `height` untouched.
        let mut rows = bgra(1, 1, 4, vec![1, 2, 3, 4, 1, 2, 3, 4]);
        apply(&mut rows, 0, true);
        assert_eq!(rows.pixels, [1, 2, 3, 0xff, 1, 2, 3, 4]);
    }

    #[test]
    fn apply_to_palette() {
        let mut palette = vec![0u8; 1024];
        palette[..8].copy_from_slice(&[0x56, 0x34, 0x12, 0x80, 1, 2, 3, 0x40]);
        palette[1020..].copy_from_slice(&[0x56, 0x34, 0x12, 0xff]);
        let mut expected = palette.clone();
        expected[3] = 0;
        expected[1023] = 0;
        apply_palette(&mut palette, 0x12_3456, true);
        assert_eq!(palette, expected);

        let mut short = vec![0x56, 0x34, 0x12, 0x80];
        apply_palette(&mut short, 0x12_3456, true);
        assert_eq!(short[3], 0x80);
    }
}
