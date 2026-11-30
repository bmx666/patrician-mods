//! Game resolution on the verified Patrician III executable (spec/ddraw.md §4): the four layout sizes and their
//! Options labels, the fast-forward map layout check, map asset / original map recognition and the sidebar / top bar
//! stretch. Host-testable; the executable patches and hooks come with the core.

use crate::config::DisplaySize;
use crate::error::{zeroed, Error};
use crate::image::DecodedImage;
use std::ffi::CStr;

/// Layout sizes in Options order; index 0 is the original size.
pub const SIZES: [DisplaySize; 4] = [
    DisplaySize { width: 1280, height: 1024 },
    DisplaySize { width: 1600, height: 900 },
    DisplaySize { width: 1920, height: 1080 },
    DisplaySize { width: 2560, height: 1440 },
];

/// Options resolution labels, by [`SIZES`] index.
pub const LABELS: [&CStr; 4] = [c"1280 x 1024", c"1600 x 900", c"1920 x 1080", c"2560 x 1440"];

/// Index of `size` in [`SIZES`]; 0 for any other size.
pub fn index(size: DisplaySize) -> usize {
    SIZES.iter().position(|&s| s == size).unwrap_or(0)
}

/// Fast-forward map position, size and frame size as the game stores them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapLayout {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub frame_width: u32,
    pub frame_height: u32,
}

/// True when the map fills `display` at the origin and its frame has the `source` image size.
pub fn map_layout_matches(state: MapLayout, display: DisplaySize, source: DisplaySize) -> bool {
    state.x == 0
        && state.y == 0
        && (state.width, state.height) == (display.width, display.height)
        && (state.frame_width, state.frame_height) == (source.width, source.height)
}

/// Largest fast-forward map asset file read.
pub const MAX_MAP_ASSET: u64 = 32 * 1024 * 1024;

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// A replacement fast-forward map (`renderer-assets\fast-forward-map\Vollansichtskarte<width>.bmp`): a BMP of 54 bytes
/// to [`MAX_MAP_ASSET`], `expected` size, 8, 24 or 32 bits, pixel offset inside the file.
pub fn map_asset_valid(bytes: &[u8], expected: DisplaySize) -> bool {
    if bytes.len() < 54 || bytes.len() as u64 > MAX_MAP_ASSET {
        return false;
    }
    let bits = u16::from_le_bytes([bytes[28], bytes[29]]);
    bytes.starts_with(b"BM")
        && u32_at(bytes, 14) >= 40
        && u32_at(bytes, 18) == expected.width
        && u32_at(bytes, 22) == expected.height
        && matches!(bits, 8 | 24 | 32)
        && (u32_at(bytes, 10) as usize) < bytes.len()
}

/// True for the game's 1280x1024 fast-forward map: a path ending in `images/Vollansichtskarte1280.bmp` (any case)
/// whose data is a BMP of that size.
pub fn is_original_map(path: &[u8], data: &[u8]) -> bool {
    const NAME: &[u8] = b"images/Vollansichtskarte1280.bmp";
    path.len() >= NAME.len()
        && path[path.len() - NAME.len()..].eq_ignore_ascii_case(NAME)
        && data.len() >= 54
        && data.starts_with(b"BM")
        && u32_at(data, 18) == 1280
        && u32_at(data, 22) == 1024
}

/// Rows / columns kept unscaled at each end of the stretched chrome.
const EDGE: u32 = 24;

/// Stretch index: `EDGE` items kept at each end, the middle scaled from `source` to `target` items.
fn stretched(position: u32, target: u32, source: u32) -> u32 {
    if position < EDGE {
        position
    } else if position >= target - EDGE {
        source - (target - position)
    } else {
        EDGE + (position - EDGE) * (source - 2 * EDGE) / (target - 2 * EDGE)
    }
}

/// The 1280-wide city chrome resized for `size`: sidebar `images/HauptscreenE1280.bmp` (284x424) to `height - 600`
/// rows, top bar `images/HauptscreenA1280.bmp` (996x42) to `width - 284` columns; sizes up to 1280 wide keep the
/// original. Other names are unchanged. An image without pixels gets the new size only. [`Error::NotImpl`] for
/// other original dimensions, [`Error::InvalidArg`] for a size or buffer the stretch cannot use.
pub fn adapt_chrome(name: &[u8], image: &mut DecodedImage, size: DisplaySize) -> Result<(), Error> {
    if name.eq_ignore_ascii_case(b"images/HauptscreenE1280.bmp") {
        if (image.width, image.height) != (284, 424) {
            return Err(Error::NotImpl);
        }
        let height = if size.width > 1280 { size.height.checked_sub(600).ok_or(Error::InvalidArg)? } else { 424 };
        if height <= 2 * EDGE {
            return Err(Error::InvalidArg);
        }
        if !image.pixels.is_empty() {
            let pitch = image.pitch as usize;
            if pitch == 0 {
                return Err(Error::InvalidArg);
            }
            let mut pixels = zeroed(pitch as u64 * height as u64)?;
            for (y, row) in pixels.chunks_exact_mut(pitch).enumerate() {
                let start = stretched(y as u32, height, image.height) as usize * pitch;
                row.copy_from_slice(image.pixels.get(start..start + pitch).ok_or(Error::InvalidArg)?);
            }
            image.pixels = pixels;
        }
        image.height = height;
        return Ok(());
    }
    if !name.eq_ignore_ascii_case(b"images/HauptscreenA1280.bmp") {
        return Ok(());
    }
    if (image.width, image.height) != (996, 42) {
        return Err(Error::NotImpl);
    }
    let width = if size.width > 1280 { size.width - 284 } else { 996 };
    let bpp = image.format.bytes_per_pixel();
    let pitch = width.checked_mul(bpp).and_then(|row| row.checked_add(3)).ok_or(Error::InvalidArg)? & !3;
    if !image.pixels.is_empty() {
        let (bpp, source_pitch) = (bpp as usize, image.pitch as usize);
        let mut pixels = zeroed(pitch as u64 * image.height as u64)?;
        for (y, row) in pixels.chunks_exact_mut(pitch as usize).enumerate() {
            let start = y * source_pitch;
            let source = image.pixels.get(start..start + image.width as usize * bpp).ok_or(Error::InvalidArg)?;
            for (x, pixel) in row[..width as usize * bpp].chunks_exact_mut(bpp).enumerate() {
                let from = stretched(x as u32, width, image.width) as usize * bpp;
                pixel.copy_from_slice(&source[from..from + bpp]);
            }
        }
        image.pixels = pixels;
    }
    image.width = width;
    image.pitch = pitch;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::ImageFormat;

    const fn size(width: u32, height: u32) -> DisplaySize {
        DisplaySize { width, height }
    }

    #[test]
    fn sizes_and_labels() {
        assert_eq!(index(size(1280, 1024)), 0);
        assert_eq!(index(size(1920, 1080)), 2);
        assert_eq!(index(size(2560, 1440)), 3);
        assert_eq!(index(size(800, 600)), 0);
        assert_eq!(LABELS[1].to_bytes(), b"1600 x 900");
    }

    #[test]
    fn fast_forward_map_layout() {
        let layout = |x, w, h, fw, fh| MapLayout { x, y: 0, width: w, height: h, frame_width: fw, frame_height: fh };
        let (original, hd_plus, full_hd, wide) = (size(1280, 1024), size(1600, 900), size(1920, 1080), size(2560, 1440));
        assert!(map_layout_matches(layout(0, 1280, 1024, 1280, 1024), original, original));
        assert!(map_layout_matches(layout(0, 1600, 900, 1600, 900), hd_plus, hd_plus));
        assert!(map_layout_matches(layout(0, 1920, 1080, 1920, 1080), full_hd, full_hd));
        assert!(map_layout_matches(layout(0, 2560, 1440, 2560, 1440), wide, wide));
        assert!(!map_layout_matches(layout(0, 2560, 1440, 1280, 1024), wide, wide));
        assert!(!map_layout_matches(layout(0, 2560, 1440, 2560, 1440), original, original));
        assert!(!map_layout_matches(layout(1, 2560, 1440, 2560, 1440), wide, wide));
    }

    fn bmp(width: u32, height: u32, bits: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 58];
        bytes[..2].copy_from_slice(b"BM");
        bytes[10] = 54;
        bytes[14] = 40;
        bytes[18..22].copy_from_slice(&width.to_le_bytes());
        bytes[22..26].copy_from_slice(&height.to_le_bytes());
        bytes[28..30].copy_from_slice(&bits.to_le_bytes());
        bytes
    }

    #[test]
    fn map_assets() {
        let full_hd = size(1920, 1080);
        assert!(map_asset_valid(&bmp(1920, 1080, 24), full_hd));
        assert!(map_asset_valid(&bmp(1920, 1080, 8), full_hd));
        assert!(!map_asset_valid(&bmp(1920, 1080, 16), full_hd));
        assert!(!map_asset_valid(&bmp(1920, 1024, 24), full_hd));
        assert!(!map_asset_valid(&bmp(1920, 1080, 24)[..53], full_hd));
        let mut offset = bmp(1920, 1080, 24);
        offset[10] = 58;
        assert!(!map_asset_valid(&offset, full_hd));
        let mut dib = bmp(1920, 1080, 24);
        dib[14] = 12;
        assert!(!map_asset_valid(&dib, full_hd));
    }

    #[test]
    fn original_map() {
        let map = bmp(1280, 1024, 8);
        assert!(is_original_map(b"./IMAGES/vollansichtskarte1280.BMP", &map));
        assert!(!is_original_map(b"images/Vollansichtskarte1920.bmp", &map));
        assert!(!is_original_map(b"images/Vollansichtskarte1280.bmp", &bmp(1920, 1080, 8)));
        assert!(!is_original_map(b"images/Vollansichtskarte1280.bmp", &map[..53]));
    }

    fn indexed(width: u32, height: u32, value: impl Fn(u32, u32) -> u8) -> DecodedImage {
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| value(x, y)).collect();
        DecodedImage { width, height, pitch: width, format: ImageFormat::Indexed8, pixels, ..Default::default() }
    }

    #[test]
    fn sidebar_stretched() {
        let name = b"images/HauptscreenE1280.bmp";
        let mut image = indexed(284, 424, |_, y| y as u8);
        adapt_chrome(name, &mut image, size(1600, 900)).unwrap();
        assert_eq!((image.width, image.height, image.pitch), (284, 300, 284));
        let row = |y: usize| image.pixels[y * 284];
        assert_eq!(row(23), 23);
        assert_eq!(row(24), 24);
        assert_eq!(row(100), (24 + 76 * 376 / 252) as u8);
        assert_eq!(row(276), (424 - 24) as u8);
        assert_eq!(row(299), (423 % 256) as u8);
        assert_eq!(image.pixels.len(), 284 * 300);

        let mut original = indexed(284, 424, |x, y| (x ^ y) as u8);
        let pixels = original.pixels.clone();
        adapt_chrome(b"IMAGES/hauptscreene1280.bmp", &mut original, size(1280, 1024)).unwrap();
        assert_eq!(original.pixels, pixels);

        let mut header = DecodedImage { width: 284, height: 424, pitch: 284, ..Default::default() };
        adapt_chrome(name, &mut header, size(2560, 1440)).unwrap();
        assert_eq!((header.height, header.pixels.len()), (840, 0));

        assert_eq!(adapt_chrome(name, &mut indexed(284, 423, |_, _| 0), size(1600, 900)), Err(Error::NotImpl));
        assert_eq!(adapt_chrome(name, &mut indexed(284, 424, |_, _| 0), size(1600, 640)), Err(Error::InvalidArg));
    }

    #[test]
    fn top_bar_stretched() {
        let name = b"images/HauptscreenA1280.bmp";
        let mut image = indexed(996, 42, |x, _| (x % 251) as u8);
        adapt_chrome(name, &mut image, size(1920, 1080)).unwrap();
        assert_eq!((image.width, image.height, image.pitch), (1636, 42, 1636));
        let column = |x: usize| image.pixels[41 * 1636 + x];
        assert_eq!(column(23), 23);
        assert_eq!(column(500), ((24 + 476 * 948 / 1588) % 251) as u8);
        assert_eq!(column(1635), (995 % 251) as u8);

        let mut bgra = DecodedImage {
            width: 996,
            height: 42,
            pitch: 996 * 4,
            pixels: (0..996 * 42).flat_map(|i: u32| (i % 996).to_le_bytes()).collect(),
            ..Default::default()
        };
        adapt_chrome(name, &mut bgra, size(1600, 900)).unwrap();
        assert_eq!((bgra.width, bgra.pitch), (1316, 1316 * 4));
        assert_eq!(&bgra.pixels[1315 * 4..1316 * 4], &995u32.to_le_bytes());

        let mut other = indexed(4, 4, |_, _| 9);
        adapt_chrome(b"images/other.bmp", &mut other, size(2560, 1440)).unwrap();
        assert_eq!((other.width, other.pixels.len()), (4, 16));
        assert_eq!(adapt_chrome(name, &mut indexed(995, 42, |_, _| 0), size(1920, 1080)), Err(Error::NotImpl));
    }
}
