//! Decoded images: layout, normalisation to 8-bit indexed / 32-bit BGRA, and the AIM decoder library
//! (spec/ddraw.md §4).
//!
//! The AIM call itself is Windows x86 only ([`aim`]); reading its result ([`classify`]) and [`normalize`] are
//! host-testable.

use crate::error::{zeroed, Error};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFormat {
    #[default]
    Bgra32,
    Indexed8,
    Bgr24,
}

impl ImageFormat {
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Indexed8 => 1,
            Self::Bgr24 => 3,
            Self::Bgra32 => 4,
        }
    }
}

/// Rows of `pitch` bytes; `palette` is 256 BGRA entries (1024 bytes) for decoded [`ImageFormat::Indexed8`] pixels.
/// `pixels` is empty for a header-only inspection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub format: ImageFormat,
    pub pixels: Vec<u8>,
    pub palette: Vec<u8>,
}

/// What a successful AIM call produced, read from its `AIM_IMAGE` fields: 0 pixels, 1 palette, 2 width, 3 height,
/// 4 bytes per pixel, 5 format, 6 pitch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Decoded pixels in a format the renderer does not take: `AIM_CONVERT_RAW` to 32-bit BGRA.
    Convert { width: u32, height: u32 },
    /// Inspection only: size, aligned pitch and format, no pixels.
    Header(DecodedImage),
    /// Decoded pixels to copy (`height` rows of `pitch` bytes; the 1024-byte palette for `Indexed8`).
    Copy { width: u32, height: u32, pitch: u32, format: ImageFormat },
    /// [`Error::NotImpl`].
    Unsupported,
}

/// Reads AIM's result fields (see [`Layout`]); `pixels` = decode, not inspect.
pub fn classify(fields: &[u32; 23], pixels: bool) -> Layout {
    let [data, palette, width, height, bpp, format, pitch, ..] = *fields;
    let bgra = bpp == 4 && format == 4;
    let indexed = bpp == 1 && format == 1 && (!pixels || palette != 0);
    let bgr24 = bpp == 3 && format == 6;
    let known = bgra || indexed || bgr24;
    let valid_size = width != 0 && height != 0 && width <= 65535 && height <= 65535;
    if pixels && data != 0 && valid_size && !known {
        return Layout::Convert { width, height };
    }
    if !pixels && valid_size {
        let format = if format == 1 { ImageFormat::Indexed8 } else { ImageFormat::Bgra32 };
        let pitch = (width * format.bytes_per_pixel() + 3) & !3;
        return Layout::Header(DecodedImage { width, height, pitch, format, ..Default::default() });
    }
    if !pixels
        || data == 0
        || !valid_size
        || !known
        || u64::from(pitch) < u64::from(width) * u64::from(bpp)
        || u64::from(pitch) * u64::from(height) > usize::MAX as u64
    {
        return Layout::Unsupported;
    }
    let format = if indexed {
        ImageFormat::Indexed8
    } else if bgr24 {
        ImageFormat::Bgr24
    } else {
        ImageFormat::Bgra32
    };
    Layout::Copy { width, height, pitch, format }
}

/// `Indexed8` rows to a 4-byte aligned pitch; `Bgr24` to `Bgra32` with opaque alpha; `Bgra32` unchanged. A
/// header-only image (no pixels) gets the new pitch and format only.
pub fn normalize(image: &mut DecodedImage) -> Result<(), Error> {
    let filled = !image.pixels.is_empty();
    let source_pitch = image.pitch as usize;
    let short = filled && u64::from(image.pitch) * u64::from(image.height) > image.pixels.len() as u64;
    let (width, height) = (image.width as usize, image.height as usize);
    // After the checks below, every source row `y < height` holds `pitch` bytes.
    match image.format {
        ImageFormat::Bgra32 => Ok(()),
        ImageFormat::Indexed8 => {
            if image.width == 0 || image.height == 0 || image.width > u32::MAX - 3 || image.pitch < image.width || short {
                return Err(Error::InvalidArg);
            }
            let pitch = (image.width + 3) & !3;
            let size = u64::from(pitch) * u64::from(image.height);
            if size > usize::MAX as u64 {
                return Err(Error::OutOfMemory);
            }
            if filled && image.pitch != pitch {
                let mut aligned = zeroed(size)?;
                for (y, target) in aligned.chunks_exact_mut(pitch as usize).enumerate() {
                    target[..width].copy_from_slice(&image.pixels[y * source_pitch..][..width]);
                }
                image.pixels = aligned;
            }
            image.pitch = pitch;
            Ok(())
        }
        ImageFormat::Bgr24 => {
            if image.width > u32::MAX / 4 || u64::from(image.pitch) < u64::from(image.width) * 3 || short {
                return Err(Error::InvalidArg);
            }
            let pitch = image.width * 4;
            let size = u64::from(pitch) * u64::from(image.height);
            if size > usize::MAX as u64 {
                return Err(Error::OutOfMemory);
            }
            if filled {
                let mut converted = zeroed(size)?;
                for y in 0..height {
                    let source = &image.pixels[y * source_pitch..][..width * 3];
                    let target = &mut converted[y * pitch as usize..][..width * 4];
                    for (bgr, bgra) in source.chunks_exact(3).zip(target.chunks_exact_mut(4)) {
                        bgra[..3].copy_from_slice(bgr);
                        bgra[3] = 0xff;
                    }
                }
                image.pixels = converted;
            }
            image.pitch = pitch;
            image.format = ImageFormat::Bgra32;
            Ok(())
        }
    }
}

/// `AIM.dll` (`AIM_INIT`, `AIM_CONVERT_MEMFILE`, `AIM_GETFILEFORMAT_FROMMEM`, `AIM_CONVERT_RAW`, `AIM_FREE`).
#[cfg(all(windows, target_arch = "x86"))]
pub mod aim {
    use super::{classify, DecodedImage, ImageFormat, Layout};
    use crate::error::{zeroed, Error};
    use pcore::ffi::{self, HMODULE};
    use std::cell::Cell;
    use std::ffi::{c_void, CStr};
    use std::path::Path;
    use std::sync::Mutex;

    type Image = [u32; 23];
    type Init = unsafe extern "C" fn(*mut Image);
    type Process = unsafe extern "C" fn(*mut Image, *const u8, *mut u8, i32) -> i32;
    type Convert = unsafe extern "C" fn(*mut Image) -> i32;

    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> HMODULE;
        fn FreeLibrary(module: HMODULE) -> i32;
        fn GetLastError() -> u32;
    }

    /// AIM keeps global state: one call at a time across all decoders.
    static AIM: Mutex<()> = Mutex::new(());

    thread_local! {
        static ACTIVE: Cell<bool> = const { Cell::new(false) };
    }

    /// True while this thread is inside an AIM call (the game's own file hooks then pass through).
    pub fn active() -> bool {
        ACTIVE.with(Cell::get)
    }

    fn inside<T>(call: impl FnOnce() -> T) -> T {
        ACTIVE.with(|a| a.set(true));
        let result = call();
        ACTIVE.with(|a| a.set(false));
        result
    }

    pub struct Decoder {
        library: HMODULE,
        init: Init,
        decode: Process,
        inspect: Process,
        convert: Convert,
        free: Init,
        last_layout: [u32; 3],
    }

    // SAFETY: the library handle and its entry points are process-wide; AIM calls are serialised by `AIM`.
    unsafe impl Send for Decoder {}

    impl Drop for Decoder {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.library) };
        }
    }

    impl Decoder {
        /// Loads AIM from an absolute path (its own folder first for its dependencies).
        pub fn load(path: &Path) -> Result<Self, Error> {
            if !path.is_absolute() {
                return Err(Error::InvalidArg);
            }
            let wide = pcore::wide(path.as_os_str());
            let library = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
            if library.is_null() {
                return Err(Error::Win32(unsafe { GetLastError() }));
            }
            let entry = |name: &[u8]| unsafe { ffi::GetProcAddress(library, name.as_ptr()) };
            let init = entry(b"?AIM_INIT@@YAXPAUAIM_IMAGE@@@Z\0");
            let decode = entry(b"?AIM_CONVERT_MEMFILE@@YAHPAUAIM_IMAGE@@PBDPAEJ@Z\0");
            let inspect = entry(b"?AIM_GETFILEFORMAT_FROMMEM@@YAHPAUAIM_GFXDEF@@PBDPAEJ@Z\0");
            let free = entry(b"?AIM_FREE@@YAXPAUAIM_IMAGE@@@Z\0");
            let convert = entry(b"?AIM_CONVERT_RAW@@YAHPAUAIM_IMAGE@@@Z\0");
            if [init, decode, inspect, free, convert].iter().any(|p| p.is_null()) {
                unsafe { FreeLibrary(library) };
                return Err(Error::Win32(127)); // ERROR_PROC_NOT_FOUND
            }
            // SAFETY: the exports have these signatures (spec/ddraw.md §4).
            unsafe {
                Ok(Self {
                    library,
                    init: std::mem::transmute::<_, Init>(init),
                    decode: std::mem::transmute::<_, Process>(decode),
                    inspect: std::mem::transmute::<_, Process>(inspect),
                    convert: std::mem::transmute::<_, Convert>(convert),
                    free: std::mem::transmute::<_, Init>(free),
                    last_layout: [0; 3],
                })
            }
        }

        /// Decodes `encoded` (a resource named `name`) to pixels.
        pub fn decode(&mut self, name: &CStr, encoded: &mut [u8]) -> Result<DecodedImage, Error> {
            self.process(name, encoded, true)
        }

        /// Size and format only, no pixels.
        pub fn inspect(&mut self, name: &CStr, encoded: &mut [u8]) -> Result<DecodedImage, Error> {
            self.process(name, encoded, false)
        }

        /// AIM's bytes per pixel, format and pitch of the last image, for failure messages.
        pub fn last_layout(&self) -> [u32; 3] {
            self.last_layout
        }

        fn process(&mut self, name: &CStr, encoded: &mut [u8], pixels: bool) -> Result<DecodedImage, Error> {
            if name.is_empty() || encoded.is_empty() || encoded.len() > i32::MAX as usize {
                return Err(Error::InvalidArg);
            }
            let _lock = AIM.lock().unwrap_or_else(|e| e.into_inner());
            let mut image: Image = [0; 23];
            let call = if pixels { self.decode } else { self.inspect };
            let result = unsafe {
                (self.init)(&mut image);
                inside(|| call(&mut image, name.as_ptr().cast(), encoded.as_mut_ptr(), encoded.len() as i32))
            };
            self.last_layout = [image[4], image[5], image[6]];
            let status = if result == 0 { Err(Error::Fail) } else { self.read(&mut image, pixels) };
            unsafe { (self.free)(&mut image) };
            status
        }

        fn read(&self, image: &mut Image, pixels: bool) -> Result<DecodedImage, Error> {
            match classify(image, pixels) {
                Layout::Unsupported => Err(Error::NotImpl),
                Layout::Header(header) => Ok(header),
                Layout::Copy { width, height, pitch, format } => {
                    let len = pitch as usize * height as usize;
                    let mut decoded = DecodedImage { width, height, pitch, format, ..Default::default() };
                    decoded.pixels = copy(image[0], len)?;
                    if format == ImageFormat::Indexed8 {
                        decoded.palette = copy(image[1], 1024)?;
                    }
                    Ok(decoded)
                }
                Layout::Convert { width, height } => {
                    // Fields 11 to 17 describe the destination: pixels, palette, width, height, bytes per pixel,
                    // format and pitch.
                    let pitch = width * 4;
                    let mut decoded = DecodedImage { width, height, pitch, ..Default::default() };
                    decoded.pixels = zeroed(u64::from(pitch) * u64::from(height))?;
                    let mut palette = [0u8; 1024];
                    image[11] = decoded.pixels.as_mut_ptr() as u32;
                    image[12] = palette.as_mut_ptr() as u32;
                    image[13..18].copy_from_slice(&[width, height, 4, 4, pitch]);
                    let converted = inside(|| unsafe { (self.convert)(image) });
                    image[11] = 0;
                    image[12] = 0;
                    if converted == 0 {
                        return Err(Error::NotImpl);
                    }
                    Ok(decoded)
                }
            }
        }
    }

    /// `len` bytes at AIM's buffer `address` (valid until `AIM_FREE`).
    fn copy(address: u32, len: usize) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(|_| Error::OutOfMemory)?;
        bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(address as *const u8, len) });
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(data: u32, palette: u32, size: (u32, u32), bpp: u32, format: u32, pitch: u32) -> [u32; 23] {
        let mut f = [0; 23];
        f[..7].copy_from_slice(&[data, palette, size.0, size.1, bpp, format, pitch]);
        f
    }

    #[test]
    fn bytes_per_pixel() {
        assert_eq!(ImageFormat::Indexed8.bytes_per_pixel(), 1);
        assert_eq!(ImageFormat::Bgr24.bytes_per_pixel(), 3);
        assert_eq!(ImageFormat::Bgra32.bytes_per_pixel(), 4);
    }

    #[test]
    fn classify_decoded() {
        let copy = |width, height, pitch, format| Layout::Copy { width, height, pitch, format };
        assert_eq!(classify(&fields(1, 0, (3, 2), 4, 4, 12), true), copy(3, 2, 12, ImageFormat::Bgra32));
        assert_eq!(classify(&fields(1, 2, (3, 2), 1, 1, 4), true), copy(3, 2, 4, ImageFormat::Indexed8));
        assert_eq!(classify(&fields(1, 0, (3, 2), 3, 6, 9), true), copy(3, 2, 9, ImageFormat::Bgr24));
        // Indexed without a palette, format 15: converted.
        assert_eq!(classify(&fields(1, 0, (3, 2), 1, 1, 4), true), Layout::Convert { width: 3, height: 2 });
        assert_eq!(classify(&fields(1, 0, (3, 2), 2, 15, 6), true), Layout::Convert { width: 3, height: 2 });
        // No pixels, bad size, short pitch.
        assert_eq!(classify(&fields(0, 0, (3, 2), 4, 4, 12), true), Layout::Unsupported);
        assert_eq!(classify(&fields(0, 0, (3, 2), 2, 15, 6), true), Layout::Unsupported);
        assert_eq!(classify(&fields(1, 0, (0, 2), 4, 4, 12), true), Layout::Unsupported);
        assert_eq!(classify(&fields(1, 0, (65536, 2), 2, 15, 6), true), Layout::Unsupported);
        assert_eq!(classify(&fields(1, 0, (3, 2), 4, 4, 11), true), Layout::Unsupported);
    }

    #[test]
    fn classify_inspected() {
        let header = |width, height, pitch, format| {
            Layout::Header(DecodedImage { width, height, pitch, format, ..Default::default() })
        };
        assert_eq!(classify(&fields(0, 0, (3, 2), 1, 1, 0), false), header(3, 2, 4, ImageFormat::Indexed8));
        assert_eq!(classify(&fields(0, 0, (3, 2), 3, 6, 0), false), header(3, 2, 12, ImageFormat::Bgra32));
        assert_eq!(classify(&fields(0, 0, (65535, 1), 4, 4, 0), false), header(65535, 1, 262140, ImageFormat::Bgra32));
        assert_eq!(classify(&fields(0, 0, (3, 0), 4, 4, 12), false), Layout::Unsupported);
    }

    #[test]
    fn normalize_indexed() {
        let mut image = DecodedImage {
            width: 3,
            height: 2,
            pitch: 5,
            format: ImageFormat::Indexed8,
            pixels: vec![1, 2, 3, 9, 9, 4, 5, 6, 9, 9],
            ..Default::default()
        };
        assert_eq!(normalize(&mut image), Ok(()));
        assert_eq!((image.pitch, image.pixels), (4, vec![1, 2, 3, 0, 4, 5, 6, 0]));

        let mut header = DecodedImage { width: 5, height: 2, pitch: 5, format: ImageFormat::Indexed8, ..Default::default() };
        assert_eq!(normalize(&mut header), Ok(()));
        assert_eq!((header.pitch, header.pixels.len()), (8, 0));

        let mut aligned = DecodedImage {
            width: 4,
            height: 1,
            pitch: 4,
            format: ImageFormat::Indexed8,
            pixels: vec![1, 2, 3, 4],
            ..Default::default()
        };
        assert_eq!(normalize(&mut aligned), Ok(()));
        assert_eq!(aligned.pixels, [1, 2, 3, 4]);

        for (width, height, pitch, len) in [(0, 1, 4, 4), (3, 0, 4, 0), (3, 1, 2, 2), (3, 2, 4, 7), (u32::MAX - 2, 1, u32::MAX, 0)] {
            let mut bad = DecodedImage { width, height, pitch, format: ImageFormat::Indexed8, pixels: vec![0; len], ..Default::default() };
            assert_eq!(normalize(&mut bad), Err(Error::InvalidArg), "{width}x{height} pitch {pitch} len {len}");
        }
    }

    #[test]
    fn normalize_bgr24() {
        let mut image = DecodedImage {
            width: 2,
            height: 2,
            pitch: 8,
            format: ImageFormat::Bgr24,
            pixels: vec![1, 2, 3, 4, 5, 6, 9, 9, 7, 8, 9, 10, 11, 12, 9, 9],
            ..Default::default()
        };
        assert_eq!(normalize(&mut image), Ok(()));
        assert_eq!(image.format, ImageFormat::Bgra32);
        assert_eq!(image.pitch, 8);
        assert_eq!(image.pixels, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);

        let mut short = DecodedImage { width: 2, height: 2, pitch: 6, format: ImageFormat::Bgr24, pixels: vec![0; 11], ..Default::default() };
        assert_eq!(normalize(&mut short), Err(Error::InvalidArg));
        let mut narrow = DecodedImage { width: 2, height: 1, pitch: 5, format: ImageFormat::Bgr24, ..Default::default() };
        assert_eq!(normalize(&mut narrow), Err(Error::InvalidArg));

        let mut bgra = DecodedImage { width: 1, height: 1, pitch: 4, pixels: vec![1, 2, 3, 4], ..Default::default() };
        assert_eq!(normalize(&mut bgra), Ok(()));
        assert_eq!(bgra.pixels, [1, 2, 3, 4]);
    }
}
