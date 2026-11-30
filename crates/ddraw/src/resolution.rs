//! Game resolution on the verified Patrician III executable (spec/ddraw.md §4): the four layout sizes and their
//! Options labels, the fast-forward map layout check, map asset / original map recognition, the sidebar / top bar
//! stretch, build identities and the instruction patch table. Host-testable; [`hook`] (Windows x86) applies the
//! patches and runs the hooks.

use crate::config::DisplaySize;
use crate::error::{zeroed, Error};
use crate::game;
use crate::image::DecodedImage;
use std::ffi::CStr;

#[cfg(all(windows, target_arch = "x86"))]
pub mod hook;

/// SHA-256 of the executable's `.rdata` raw data. The GOG, Steam and p3-lib modloader executables are one build (Steam
/// encrypts `.text` until startup, the modloader adds an import section); `.rdata` and the link time identify it.
pub const EXECUTABLE_RDATA_SHA256: [u8; 32] = [
    0x1f, 0x5b, 0x5a, 0xb4, 0xb9, 0x9f, 0x30, 0x44, 0x2a, 0x84, 0x75, 0xb9, 0x97, 0xe9, 0x2a, 0x2c, //
    0x26, 0x9a, 0x0d, 0xcf, 0x1a, 0xab, 0xad, 0x16, 0x46, 0xf8, 0x96, 0xd7, 0xe4, 0x2b, 0xc6, 0x5a,
];
/// `AIM.dll` link time; Steam's copy differs from GOG's in one header byte, so its `.text` identifies it.
pub const AIM_TIMESTAMP: u32 = 0x39d3_5554;
pub const AIM_TEXT_SHA256: [u8; 32] = [
    0xe7, 0xa3, 0xbc, 0x55, 0xa3, 0x12, 0xc3, 0x47, 0xfc, 0xf9, 0xaf, 0x09, 0xa2, 0xd6, 0xac, 0xec, //
    0x22, 0x7b, 0xe0, 0x5e, 0xff, 0x41, 0x97, 0x18, 0x60, 0x73, 0x06, 0xe0, 0xca, 0xa7, 0x4d, 0x8f,
];
/// `AIM.dll` call of its BMP decoder (RVA 0x3fd0), redirected for the fast-forward map.
pub const AIM_DECODE_CALL_RVA: usize = 0x2984;
pub const AIM_DECODE_CALL_ORIGINAL: [u8; 5] = [0xe8, 0x47, 0x16, 0, 0];
pub const AIM_DECODER_RVA: usize = 0x3fd0;

/// Target of the 5-byte relative call / jump `bytes` at address `site`.
pub fn call_target(site: usize, bytes: &[u8; 5]) -> usize {
    let displacement = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    site.wrapping_add(5).wrapping_add(displacement as usize)
}

/// One verified instruction range replaced by a 5-byte jump to a stub (which continues after the range) or a call.
pub struct Patch {
    pub rva: usize,
    pub original: &'static [u8],
    /// `e8` call (the range is one call) instead of an `e9` jump.
    pub call: bool,
    /// Only with the fast-forward map override.
    pub needs_map: bool,
}

const fn jump(rva: usize, original: &'static [u8]) -> Patch {
    Patch { rva, original, call: false, needs_map: false }
}

const fn call(rva: usize, original: &'static [u8], needs_map: bool) -> Patch {
    Patch { rva, original, call: true, needs_map }
}

/// Options screen size switch (800x600 / 1024x768 / 1280x1024 by colour depth index).
const OPTIONS_BYTES: [u8; 67] = [
    0x8a, 0x41, 0x1f, 0x84, 0xc0, 0x75, 0x12, 0xc7, 0x44, 0x24, 0x4c, 0x20, 0x03, 0, 0, 0xc7, //
    0x44, 0x24, 0x50, 0x58, 0x02, 0, 0, 0xeb, 0x2a, 0x3c, 0x01, 0x75, 0x12, 0xc7, 0x44, 0x24, //
    0x4c, 0, 0x04, 0, 0, 0xc7, 0x44, 0x24, 0x50, 0, 0x03, 0, 0, 0xeb, 0x14, 0x3c, 0x02, 0x75, //
    0x10, 0xc7, 0x44, 0x24, 0x4c, 0, 0x05, 0, 0, 0xc7, 0x44, 0x24, 0x50, 0, 0x04, 0, 0,
];
const SCENE_BEFORE_BYTES: [u8; 58] = [
    0x48, 0x74, 0x27, 0x48, 0x74, 0x12, 0xc7, 0x44, 0x24, 0x3c, 0x20, 0x03, 0, 0, 0xc7, 0x44, //
    0x24, 0x40, 0x58, 0x02, 0, 0, 0xeb, 0x22, 0xc7, 0x44, 0x24, 0x3c, 0, 0x05, 0, 0, 0xc7, 0x44, //
    0x24, 0x40, 0, 0x04, 0, 0, 0xeb, 0x10, 0xc7, 0x44, 0x24, 0x3c, 0, 0x04, 0, 0, 0xc7, 0x44, //
    0x24, 0x40, 0, 0x03, 0, 0,
];
const SCENE_AFTER_BYTES: [u8; 66] = [
    0x3b, 0xc3, 0x75, 0x12, 0xc7, 0x44, 0x24, 0x24, 0x20, 0x03, 0, 0, 0xc7, 0x44, 0x24, 0x28, //
    0x58, 0x02, 0, 0, 0xeb, 0x2c, 0x83, 0xf8, 0x01, 0x75, 0x12, 0xc7, 0x44, 0x24, 0x24, 0, 0x04, //
    0, 0, 0xc7, 0x44, 0x24, 0x28, 0, 0x03, 0, 0, 0xeb, 0x15, 0x83, 0xf8, 0x02, 0x75, 0x10, 0xc7, //
    0x44, 0x24, 0x24, 0, 0x05, 0, 0, 0xc7, 0x44, 0x24, 0x28, 0, 0x04, 0, 0,
];
/// `mov eax, [0x6dcce0]` (screen width).
const WIDTH_BYTES: [u8; 5] = [0xa1, 0xe0, 0xcc, 0x6d, 0];

/// Patches in the order [`hook`] pairs them with their entries.
pub const PATCHES: [Patch; 18] = [
    call(0x12c5, &[0xe8, 0xc6, 0x39, 0x0b, 0x00], true), // fast-forward map element layout
    jump(0x23bbd, &OPTIONS_BYTES),
    jump(0x32d1e, &SCENE_BEFORE_BYTES),
    jump(0x63fbb, &SCENE_AFTER_BYTES),
    jump(0x29ac0, &WIDTH_BYTES), // sidebar
    jump(0x29fe0, &WIDTH_BYTES), // top bar
    jump(0x5e6e0, &[0x89, 0x8d, 0xb8, 0x01, 0, 0]), // Options opened
    jump(0x5eec9, &[0x8b, 0x14, 0x8d, 0x38, 0xae, 0x69, 0]), // resolution label
    jump(0x5cf6e, &[0x89, 0x86, 0x64, 0x01, 0, 0]), // colour depth loaded
    call(0x29cc5, &[0xe8, 0xf7, 0x55, 0x22, 0x00], true), // accelMap.ini load
    call(0x5f271, &[0xe8, 0x3a, 0x86, 0x06, 0x00], false), // Options button hit test
    call(0x5f2ae, &[0xe8, 0x5d, 0x3a, 0xfa, 0xff], false), // resolution decrement
    call(0x5f2d0, &[0xe8, 0xeb, 0x39, 0xfa, 0xff], false), // resolution increment
    call(0x5f2dd, &[0xe8, 0xbe, 0x3a, 0xfa, 0xff], false), // colour depth decrement
    call(0x5f2ea, &[0xe8, 0x71, 0x3a, 0xfa, 0xff], false), // colour depth increment
    call(0x5f240, &[0xe8, 0x0b, 0x10, 0, 0], false),       // Escape
    call(0x600dd, &[0xe8, 0x6e, 0x01, 0, 0], false),       // Cancel
    call(0x601b9, &[0xe8, 0x52, 0xdd, 0xff, 0xff], false), // Apply
];
/// Code range holding every patch, made writable as one span.
pub const PATCH_START: usize = 0x1000;
pub const PATCH_END: usize = 0x63ffd;
/// The 1280-wide accelerated map layout used for every wider size: `jne` -> `jb`.
pub const MAP_WIDTH_BRANCH_RVA: usize = 0x29ae0;
pub const MAP_WIDTH_BRANCH_ORIGINAL: [u8; 6] = [0x0f, 0x85, 0xff, 0x01, 0, 0];
pub const MAP_WIDTH_BRANCH_REPLACEMENT: [u8; 6] = [0x0f, 0x82, 0xff, 0x01, 0, 0];

/// Result of the Options Apply button, from the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyResult {
    Applied,
    /// Applied for this session; `high_res.ini` not saved. Text empty = default message.
    AppliedNotSaved(String),
    /// Size kept. Text empty = default message.
    Failed(String),
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, //
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, //
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, //
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, //
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, //
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, //
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, //
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn compress(state: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (word, bytes) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes(bytes.try_into().unwrap());
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (k, w) in K.iter().zip(w) {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(choice).wrapping_add(*k).wrapping_add(w);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(s0.wrapping_add(majority)));
    }
    for (value, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *value = value.wrapping_add(add);
    }
}

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let full = data.len() / 64 * 64;
    let mut tail = data[full..].to_vec();
    tail.push(0x80);
    tail.resize(if tail.len() <= 56 { 56 } else { 120 }, 0);
    tail.extend_from_slice(&(data.len() as u64).wrapping_mul(8).to_be_bytes());
    for block in data[..full].chunks_exact(64).chain(tail.chunks_exact(64)) {
        compress(&mut state, block);
    }
    let mut digest = [0u8; 32];
    for (bytes, value) in digest.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&value.to_be_bytes());
    }
    digest
}

/// True when the PE file `bytes` has link time `timestamp` and its section `name` has SHA-256 `expected`.
pub fn section_matches(bytes: &[u8], timestamp: u32, name: &[u8], expected: &[u8; 32]) -> bool {
    game::section(bytes, timestamp, name).is_some_and(|section| sha256(section) == *expected)
}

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

    fn digest(hex: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (byte, pair) in out.iter_mut().zip(hex.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        out
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(sha256(b""), digest("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
        assert_eq!(sha256(b"abc"), digest("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            digest("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")
        );
        assert_eq!(
            sha256(&vec![b'a'; 1_000_000]),
            digest("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0")
        );
    }

    #[test]
    fn patch_table() {
        let mut ranges: Vec<_> = PATCHES.iter().map(|p| (p.rva, p.rva + p.original.len())).collect();
        ranges.push((MAP_WIDTH_BRANCH_RVA, MAP_WIDTH_BRANCH_RVA + MAP_WIDTH_BRANCH_ORIGINAL.len()));
        ranges.sort();
        assert!(ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0));
        assert!(ranges[0].0 >= PATCH_START);
        assert_eq!(ranges.last().unwrap().1, PATCH_END);
        for patch in &PATCHES {
            assert!(patch.original.len() >= 5);
            if patch.call {
                assert_eq!((patch.original[0], patch.original.len()), (0xe8, 5));
            }
            assert!(!patch.needs_map || patch.call);
        }
        assert_eq!(PATCHES.iter().filter(|p| p.needs_map).count(), 2);
    }

    #[test]
    fn call_targets() {
        let aim = 0x1000_0000;
        assert_eq!(call_target(aim + AIM_DECODE_CALL_RVA, &AIM_DECODE_CALL_ORIGINAL), aim + AIM_DECODER_RVA);
        assert_eq!(call_target(0x40_12c5, PATCHES[0].original.try_into().unwrap()), 0x4b_4c90);
        assert_eq!(call_target(0x45_f2ae, &[0xe8, 0x5d, 0x3a, 0xfa, 0xff]), 0x40_2d10);
    }

    #[test]
    fn verified_section() {
        let mut file = vec![0u8; 132];
        file[..2].copy_from_slice(b"MZ");
        file[0x3c] = 64;
        file[64..68].copy_from_slice(b"PE\0\0");
        file[68..70].copy_from_slice(&0x14cu16.to_le_bytes());
        file[70] = 1;
        file[72..76].copy_from_slice(&7u32.to_le_bytes());
        file[88..93].copy_from_slice(b".text");
        file[104] = 3;
        file[108] = 128;
        file[128..131].copy_from_slice(b"abc");
        let expected = digest("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(section_matches(&file, 7, b".text", &expected));
        assert!(!section_matches(&file, 8, b".text", &expected));
        assert!(!section_matches(&file, 7, b".rdata", &expected));
        file[129] = b'x';
        assert!(!section_matches(&file, 7, b".text", &expected));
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
