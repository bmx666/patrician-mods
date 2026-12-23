//! SGL state and entry points (`memory_texture.cpp`, `texture_info.cpp`, `archive_state.cpp`, spec/ddraw.md §4):
//! textures, render source / destination, clipping, fonts, drawing, the screen and the resolution change. One spin
//! lock guards the state: the game calls the draw and clip entry points tens of thousands of times per frame from one
//! thread, and under WOW64 a system lock costs more than the calls themselves. The DLL exports reach these entry
//! points through the export table (`shim.rs`).

// Entry points keep the exported `sgl_*` names.
#![allow(non_snake_case)]

use super::city::{self, Water};
use super::*;
use crate::archive::{self, library::Library};
use crate::color_key;
use crate::compositor::{BlendMode, Clip, Rect, Sampling};
use crate::config::{self, DisplayMode, DisplaySize};
use crate::error::{zeroed, Error};
use crate::game::{self, Executable};
use crate::image::{self, aim::Decoder, DecodedImage, ImageFormat};
use crate::legacy::RenderState;
use crate::mouse;
use crate::renderer::{gpu::SurfaceRenderer, image_valid};
use crate::resolution::{hook, ApplyResult, MAX_MAP_ASSET};
use crate::screen::{self, PixelRect, ScreenTransform};
use crate::window_binding;
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_void, CStr};
use core::ops::{Deref, DerefMut};
use core::ptr::null_mut;
use pcore::ffi::HMODULE;
use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::hash::{BuildHasherDefault, Hasher};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::*};
use std::time::Duration;

mod win {
    use core::ffi::c_void;
    use pcore::ffi::HMODULE;

    pub const MB_OK: u32 = 0;
    pub const MB_ICONERROR: u32 = 0x10;
    pub const MB_TASKMODAL: u32 = 0x2000;
    pub const MB_SETFOREGROUND: u32 = 0x1_0000;
    pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    pub const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OutputDebugStringA(text: *const u8);
        pub fn GetStdHandle(id: u32) -> *mut c_void;
        pub fn WriteFile(file: *mut c_void, data: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void)
            -> i32;
        pub fn ExitProcess(code: u32) -> !;
        pub fn GetModuleFileNameW(module: HMODULE, buffer: *mut u16, size: u32) -> u32;
        pub fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> HMODULE;
        pub fn FreeLibrary(module: HMODULE) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn MessageBoxA(window: *mut c_void, text: *const u8, caption: *const u8, flags: u32) -> i32;
        pub fn IsWindow(window: *mut c_void) -> i32;
    }
}

// --- reports -------------------------------------------------------------------------------------------------------

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

pub(super) fn debug(text: &str) {
    let text = cstring(text);
    // SAFETY: NUL-terminated.
    unsafe { win::OutputDebugStringA(text.as_ptr().cast()) };
}

/// Reports a call the renderer does not support and ends the process (exit code `ERROR_PROC_NOT_FOUND`), as for a
/// missing export: to standard error when there is one, else in a message box.
pub(crate) fn unimplemented(name: &str) -> ! {
    let line = format!("Unimplemented SGL export: {name}\n");
    debug(&line);
    // SAFETY: plain system calls on valid buffers.
    unsafe {
        let error = win::GetStdHandle(win::STD_ERROR_HANDLE);
        let mut written = 0;
        let reported = !error.is_null()
            && error as isize != -1
            && win::WriteFile(error, line.as_ptr(), line.len() as u32, &mut written, null_mut()) != 0;
        if !reported {
            let text = cstring(name);
            win::MessageBoxA(null_mut(), text.as_ptr().cast(), c"Unimplemented SGL export".as_ptr().cast(),
                win::MB_OK | win::MB_ICONERROR | win::MB_TASKMODAL);
        }
        win::ExitProcess(127)
    }
}

/// Also shown once in a message box: the game only reports a generic driver or SGL error, and under Wine the debug
/// output is not visible without extra logging.
fn report(stage: &str, detail: &str) {
    let name = game::renderer_name(game::executable());
    debug(&format!("{name}: {stage}: {detail}\n"));
    static SHOWN: AtomicBool = AtomicBool::new(false);
    if SHOWN.swap(true, Relaxed) {
        return;
    }
    let (text, caption) = (cstring(&format!("{stage}:\n{detail}")), cstring(name));
    // SAFETY: NUL-terminated strings.
    unsafe {
        win::MessageBoxA(null_mut(), text.as_ptr().cast(), caption.as_ptr().cast(),
            win::MB_OK | win::MB_ICONERROR | win::MB_TASKMODAL | win::MB_SETFOREGROUND)
    };
}

fn report_error(stage: &str, detail: &str, error: Error) {
    report(stage, &format!("{detail} (HRESULT 0x{:08X})", error.hresult() as u32));
}

// --- paths and libraries -------------------------------------------------------------------------------------------

fn module_path(module: HMODULE) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: writes at most `buffer.len()` characters.
    let length = unsafe { win::GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (length != 0 && length < buffer.len()).then(|| PathBuf::from(OsString::from_wide(&buffer[..length])))
}

/// The folder of the loaded `archiver.dll` (the game folder).
fn game_directory() -> Option<PathBuf> {
    let name = pcore::wide(OsStr::new("archiver.dll"));
    // SAFETY: NUL-terminated name.
    let archiver = unsafe { pcore::ffi::GetModuleHandleW(name.as_ptr()) };
    if archiver.is_null() {
        return None;
    }
    module_path(archiver)?.parent().map(PathBuf::from)
}

/// The loaded library `name` again by its path, or `name` next to the executable.
fn load_game_library(name: &str) -> HMODULE {
    let wide = pcore::wide(OsStr::new(name));
    // SAFETY: NUL-terminated name.
    let loaded = unsafe { pcore::ffi::GetModuleHandleW(wide.as_ptr()) };
    let Some(path) = module_path(loaded) else { return null_mut() };
    let path = if loaded.is_null() { path.with_file_name(name) } else { path };
    let path = pcore::wide(path.as_os_str());
    // SAFETY: NUL-terminated path.
    unsafe { win::LoadLibraryExW(path.as_ptr(), null_mut(), win::LOAD_WITH_ALTERED_SEARCH_PATH) }
}

static ARCHIVE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// `sgl_SetArchive`: the archive textures are read from; returns the previous one.
pub extern "C" fn sgl_SetArchive(archive: *mut c_void) -> *mut c_void {
    ARCHIVE.swap(archive, Relaxed)
}

// --- state ---------------------------------------------------------------------------------------------------------

/// Hash of texture, clipper and font addresses (and fill colours).
#[derive(Default)]
pub(super) struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.write_usize(value as usize);
    }

    fn write_usize(&mut self, value: usize) {
        let hash = (value as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = hash ^ (hash >> 29);
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<AddressHasher>>;

/// `sgl_LockTexture` output.
#[repr(C)]
pub struct LockOutput {
    pub pixels: *mut c_void,
    pub palette: *mut c_void,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    CpuPixels,
    GpuResource,
}

pub(super) struct Texture {
    header: [u8; HEADER_SIZE],
    pub(super) image: DecodedImage,
    name: CString,
    encoded: Vec<u8>,
    locked_palette: Vec<u8>,
    locks: u32,
    pub(super) external_locks: u32,
    external_write_pending: bool,
    pending_write: bool,
    initial_color_key_pending: bool,
    externally_modified: bool,
    key: u32,
    keyed: bool,
}

/// Header value of a buffer address; 0 for an empty buffer.
fn address(bytes: &[u8]) -> u32 {
    if bytes.is_empty() {
        0
    } else {
        bytes.as_ptr() as u32
    }
}

impl Texture {
    fn new() -> Box<Self> {
        Box::new(Self {
            header: [0; HEADER_SIZE],
            image: DecodedImage::default(),
            name: CString::default(),
            encoded: Vec::new(),
            locked_palette: Vec::new(),
            locks: 0,
            external_locks: 0,
            external_write_pending: false,
            pending_write: false,
            initial_color_key_pending: false,
            externally_modified: false,
            key: 0,
            keyed: false,
        })
    }

    /// The game's handle: the header address.
    fn handle(&self) -> usize {
        self.header.as_ptr() as usize
    }

    fn put(&mut self, offset: usize, bytes: &[u8]) {
        self.header[offset..offset + bytes.len()].copy_from_slice(bytes);
    }

    fn flags(&self) -> u32 {
        u32::from_le_bytes(self.header[FLAGS..FLAGS + 4].try_into().unwrap())
    }

    fn put_pointers(&mut self) {
        self.put(PIXELS, &address(&self.image.pixels).to_le_bytes());
        self.put(PALETTE, &address(&self.image.palette).to_le_bytes());
    }

    fn put_layout(&mut self) {
        let bpp = self.image.format.bytes_per_pixel() as u8;
        self.put(WIDTH, &(self.image.width as u16).to_le_bytes());
        self.put(HEIGHT, &(self.image.height as u16).to_le_bytes());
        self.put(BYTES_PER_PIXEL, &[bpp, bpp]);
        self.put(PITCH, &self.image.pitch.to_le_bytes());
    }
}

#[repr(C)]
pub struct Screen {
    offscreen: usize,
    display: usize,
}

pub(super) struct State {
    pub(super) textures: Map<usize, Box<Texture>>,
    render_source: usize,
    render_destination: usize,
    clip_rectangle: [i32; 4],
    /// The mode the game set, and the mode the draws use: the original treats negative modes like mode 2 and draws
    /// nothing in modes above 3.
    requested_clipping_mode: i32,
    clipping_mode: i32,
    /// Changes whenever the active clipper or its rectangles change; keys the cached clipper bounds and clips.
    clipper_version: u64,
    clippers: Map<usize, Box<Clipper>>,
    default_clipper: Box<Clipper>,
    /// Address of the active clipper (the default clipper's included).
    active_clipper: usize,
    scratch: Scratch,
    clipper_cache: ClipperCache,
    clipper_bounds: Option<(usize, u64, PixelRect)>,
    /// Clip list of the current draw, kept to reuse its allocation.
    clips: Vec<PixelRect>,
    constant_color: u32,
    blend_mode: u8,
    font: usize,
    text_mode: i32,
    fonts: Map<usize, Font>,
    pub(super) renderer: SurfaceRenderer,
    screen: Option<Box<Screen>>,
    config_path: PathBuf,
    logical_width: i32,
    logical_height: i32,
    constant_z: f32,
    fast_forward_overlay: bool,
    aim_library: HMODULE,
    archive_library: HMODULE,
    hardware_initialized: bool,
    /// One 1x1 source per fill colour, uploaded once: each upload ends the renderer's draw queue (about 1,300 fills
    /// per frame on a busy Hanse map).
    fill_sources: Map<u32, Box<DecodedImage>>,
    black: Box<DecodedImage>,
    pub(super) water: Water,
    /// Old SGL render state: stored and returned for the game, not used by the D3D11 renderer.
    render_state: RenderState,
}

fn pixel(bytes: [u8; 4]) -> Box<DecodedImage> {
    Box::new(DecodedImage {
        width: 1,
        height: 1,
        pitch: 4,
        format: ImageFormat::Bgra32,
        pixels: bytes.to_vec(),
        palette: Vec::new(),
    })
}

/// The active clipper of `clippers` / the default one.
fn active<'a>(clippers: &'a Map<usize, Box<Clipper>>, default: &'a Clipper, address: usize) -> &'a Clipper {
    clippers.get(&address).map_or(default, |c| &**c)
}

fn active_mut<'a>(clippers: &'a mut Map<usize, Box<Clipper>>, default: &'a mut Clipper, address: usize)
    -> &'a mut Clipper {
    match clippers.get_mut(&address) {
        Some(clipper) => clipper,
        None => default,
    }
}

fn clip(r: PixelRect) -> Clip {
    Clip { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn rect(r: screen::Rect) -> Rect {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn frect(left: f32, top: f32, right: f32, bottom: f32) -> screen::Rect {
    screen::Rect { left, top, right, bottom }
}

/// `rect` misses `clip` entirely.
fn misses(r: screen::Rect, clip: PixelRect) -> bool {
    r.left >= clip.right as f32
        || r.top >= clip.bottom as f32
        || r.right <= clip.left as f32
        || r.bottom <= clip.top as f32
}

impl State {
    fn new() -> Self {
        let default_clipper = Box::<Clipper>::default();
        let active_clipper = &*default_clipper as *const Clipper as usize;
        Self {
            textures: Map::default(),
            render_source: 0,
            render_destination: 0,
            clip_rectangle: [0; 4],
            requested_clipping_mode: 0,
            clipping_mode: 0,
            clipper_version: 0,
            clippers: Map::default(),
            default_clipper,
            active_clipper,
            scratch: Scratch::default(),
            clipper_cache: ClipperCache::default(),
            clipper_bounds: None,
            clips: Vec::new(),
            constant_color: 0,
            blend_mode: 1,
            font: 0,
            text_mode: 0,
            fonts: Map::default(),
            renderer: SurfaceRenderer::new(),
            screen: None,
            config_path: PathBuf::new(),
            logical_width: 640,
            logical_height: 480,
            constant_z: 0.0,
            fast_forward_overlay: false,
            aim_library: null_mut(),
            archive_library: null_mut(),
            hardware_initialized: false,
            fill_sources: Map::default(),
            black: pixel([0, 0, 0, 0xff]),
            water: Water::default(),
            render_state: RenderState::new(),
        }
    }

    fn default_address(&self) -> usize {
        &*self.default_clipper as *const Clipper as usize
    }

    fn rectangles(&self) -> &[PixelRect] {
        &active(&self.clippers, &self.default_clipper, self.active_clipper).rectangles
    }

    fn clip_rect(&self) -> PixelRect {
        let [left, top, right, bottom] = self.clip_rectangle;
        PixelRect::new(left, top, right, bottom)
    }

    fn logical(&self) -> (u32, u32) {
        (self.logical_width as u32, self.logical_height as u32)
    }

    fn is_screen(&self, handle: usize) -> bool {
        self.screen.as_ref().is_some_and(|s| handle == s.offscreen || handle == s.display)
    }

    /// The handles -1 / -4 (offscreen) and -3 (display) as their textures.
    fn screen_alias(&self, handle: usize) -> usize {
        let value = handle as i32;
        if value >= 0 {
            return handle;
        }
        let Some(screen) = &self.screen else { unimplemented("screen handle without screen") };
        match value {
            -1 | -4 => screen.offscreen,
            -3 => screen.display,
            _ => unimplemented("screen handle"),
        }
    }

    /// The screen textures as the handles the game uses for them.
    fn external_handle(&self, handle: usize) -> *mut c_void {
        match &self.screen {
            Some(s) if handle == s.offscreen => -4isize as *mut c_void,
            Some(s) if handle == s.display => -3isize as *mut c_void,
            _ => handle as *mut c_void,
        }
    }

    /// Logical bounds of a texture of `width` x `height`: the screen textures have the logical screen size.
    fn texture_bounds(&self, handle: usize, width: u32, height: u32) -> PixelRect {
        let dimension = |v: u32| v.min(i32::MAX as u32) as i32;
        let (width, height) = if self.is_screen(handle) { self.logical() } else { (width, height) };
        PixelRect::new(0, 0, dimension(width), dimension(height))
    }

    /// Logical -> pixel transform of a screen texture of `width` x `height`; None for other textures.
    fn screen_transform(&self, handle: usize, width: u32, height: u32) -> Option<ScreenTransform> {
        if !self.is_screen(handle) {
            return None;
        }
        let (lw, lh) = self.logical();
        let transform = ScreenTransform::new(lw, lh, width, height);
        Some(transform.unwrap_or_else(|| unimplemented("invalid SGL screen transform")))
    }

    /// Bounding box of the active clipper's rectangles, cached until the clipper or its rectangles change.
    fn active_clipper_bounds(&mut self) -> PixelRect {
        let key = (self.active_clipper, self.clipper_version);
        match self.clipper_bounds {
            Some((clipper, version, bounds)) if (clipper, version) == key => bounds,
            _ => {
                let bounds = active(&self.clippers, &self.default_clipper, self.active_clipper).bounds();
                self.clipper_bounds = Some((self.active_clipper, self.clipper_version, bounds));
                bounds
            }
        }
    }

    /// Output clips of a draw onto `target` ([`ClipperCache::clips`]).
    fn cached_draw_clips(&mut self, target: usize, width: u32, height: u32, transform: Option<&ScreenTransform>,
        within: Option<PixelRect>, out: &mut Vec<PixelRect>) {
        let key = CacheKey {
            clipper: self.active_clipper,
            version: self.clipper_version,
            destination: target,
            width,
            height,
            screen: transform.is_some(),
            logical_width: self.logical_width,
            logical_height: self.logical_height,
        };
        let bounds = self.texture_bounds(target, width, height);
        let (mode, clip_rect) = (self.clipping_mode, self.clip_rect());
        let rectangles = &active(&self.clippers, &self.default_clipper, self.active_clipper).rectangles;
        self.clipper_cache.clips(key, mode, clip_rect, rectangles, bounds, transform, within, out);
    }

    /// Logical clips of a draw onto `target` ([`draw_clips`]).
    fn logical_draw_clips(&self, target: usize, width: u32, height: u32, out: &mut Vec<PixelRect>) {
        let bounds = self.texture_bounds(target, width, height);
        draw_clips(self.clipping_mode, self.clip_rect(), self.rectangles(), bounds, out);
    }
}

/// The state behind the spin lock: one interlocked exchange uncontended; yielding, then sleeping while another thread
/// holds it longer (texture loading).
struct Shared {
    locked: AtomicBool,
    state: UnsafeCell<Option<State>>,
}

// SAFETY: the state is only reached through `lock`, which admits one thread at a time.
unsafe impl Sync for Shared {}

static SHARED: Shared = Shared { locked: AtomicBool::new(false), state: UnsafeCell::new(None) };

pub(super) struct Guard(());

impl Deref for Guard {
    type Target = State;
    fn deref(&self) -> &State {
        // SAFETY: the lock is held and the state was created by `lock`.
        unsafe { (*SHARED.state.get()).as_ref().unwrap_unchecked() }
    }
}

impl DerefMut for Guard {
    fn deref_mut(&mut self) -> &mut State {
        // SAFETY: as for `deref`; the guard is the only access.
        unsafe { (*SHARED.state.get()).as_mut().unwrap_unchecked() }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        SHARED.locked.store(false, Release);
    }
}

pub(super) fn lock() -> Guard {
    let mut attempt = 0u32;
    while SHARED.locked.swap(true, Acquire) {
        while SHARED.locked.load(Relaxed) {
            if attempt < 64 {
                core::hint::spin_loop();
            } else if attempt < 128 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            attempt += 1;
        }
        attempt += 1;
    }
    // SAFETY: the lock is held.
    let state = unsafe { &mut *SHARED.state.get() };
    if state.is_none() {
        *state = Some(State::new());
    }
    Guard(())
}

// --- texture loading -----------------------------------------------------------------------------------------------

/// Grows the capacity of `bytes` to `capacity`, so later contents up to that size keep their address.
fn reserve_to(bytes: &mut Vec<u8>, capacity: usize) {
    if !bytes.is_empty() && bytes.capacity() < capacity {
        bytes.reserve_exact(capacity - bytes.len());
    }
}

/// The city chrome resized for the screen (`size` None: the current size), its pixels reserved for the largest size.
fn adapt_chrome(name: &CStr, image: &mut DecodedImage, size: Option<DisplaySize>) {
    if hook::adapt_chrome(name.to_bytes(), image, size).is_err() {
        unimplemented("game resolution: unexpected original chrome image");
    }
    if hook::active() && !hook::owns_layout() {
        if let Some(capacity) = chrome_capacity(name.to_bytes(), image.format, image.pitch) {
            reserve_to(&mut image.pixels, capacity);
        }
    }
}

/// The fast-forward map for a screen wider than 1280 from `renderer-assets\fast-forward-map` (a patched executable
/// ships its own layout for every size): decoded (`pixels`) or inspected, at the screen size.
fn decode_wide_map(name: &CStr, decoder: &mut Decoder, size: DisplaySize, pixels: bool) -> Option<DecodedImage> {
    if hook::owns_layout() || !is_fast_forward_map(name.to_bytes()) || size.width <= 1280 {
        return None;
    }
    let path = game_directory()?.join("renderer-assets").join("fast-forward-map").join(map_asset_file(size.width));
    let length = std::fs::metadata(&path).ok()?.len();
    if length == 0 || length > MAX_MAP_ASSET || length > i32::MAX as u64 {
        return None;
    }
    let mut encoded = std::fs::read(&path).ok()?;
    if encoded.len() as u64 != length {
        return None;
    }
    let mut image = if pixels { decoder.decode(name, &mut encoded) } else { decoder.inspect(name, &mut encoded) }.ok()?;
    let expected = match (size.width == 2560, pixels) {
        (true, true) => ImageFormat::Bgr24,
        (true, false) => ImageFormat::Bgra32,
        (false, _) => ImageFormat::Indexed8,
    };
    if (image.width, image.height) != (size.width, size.height)
        || image.format != expected
        || (!image.palette.is_empty() && image.palette.len() != 1024)
    {
        return None;
    }
    let bpp = image.format.bytes_per_pixel();
    if pixels
        && (u64::from(image.pitch) < u64::from(size.width) * u64::from(bpp)
            || u64::from(image.pitch) * u64::from(size.height) > image.pixels.len() as u64)
    {
        return None;
    }
    if !pixels {
        image.pitch = (size.width * bpp + 3) & !3;
    }
    Some(image)
}

fn load_decoder(stage: &str) -> Decoder {
    let Some(directory) = game_directory() else { unimplemented(&format!("{stage} archiver")) };
    Decoder::load(&directory.join("AIM.dll")).unwrap_or_else(|_| unimplemented(&format!("{stage} dependencies")))
}

/// The pixels of a texture loaded header-only. Err: the original's failed lock.
fn decode_pixels(texture: &Texture) -> Result<DecodedImage, ()> {
    let mut decoder = load_decoder("sgl_LockTexture");
    let name = texture.name.as_c_str();
    let decoded = match decode_wide_map(name, &mut decoder, hook::current(), true) {
        Some(image) => Ok(image),
        None => decoder.decode(name, &mut texture.encoded.clone()),
    };
    let mut decoded = match decoded {
        Ok(image) => image,
        Err(Error::NotImpl) => {
            let [a, b, c] = decoder.last_layout();
            unimplemented(&format!("sgl_LockTexture format: resource={} layout={a},{b},{c}", name.to_string_lossy()))
        }
        Err(_) => return Err(()),
    };
    if image::normalize(&mut decoded).is_err() {
        unimplemented("sgl_LockTexture pixel format conversion");
    }
    if is_fast_forward_map(name.to_bytes()) {
        reserve_to(&mut decoded.pixels, MAP_CAPACITY);
        hook::set_map_source_size(DisplaySize { width: decoded.width, height: decoded.height });
    }
    adapt_chrome(name, &mut decoded, None);
    let image = &texture.image;
    let layout = |i: &DecodedImage| (i.width, i.height, i.pitch, i.format);
    if layout(&decoded) != layout(image) {
        unimplemented(&format!(
            "sgl_LockTexture metadata mismatch: resource={} expected={}x{} pitch={} format={:?}; decoded={}x{} \
             pitch={} format={:?}; bytes={} pixels={} palette={}",
            name.to_string_lossy(), image.width, image.height, image.pitch, image.format, decoded.width,
            decoded.height, decoded.pitch, decoded.format, texture.encoded.len(), decoded.pixels.len(),
            decoded.palette.len()
        ));
    }
    Ok(decoded)
}

/// Locks a texture: decodes header-only pixels, applies a pending initial colour key and reads GPU-written pixels back
/// when the CPU needs them (`external`, or a CPU read). `defer` leaves the readback to the caller (water effect).
#[allow(clippy::too_many_arguments)]
fn lock_texture(renderer: &mut SurfaceRenderer, texture: &mut Texture, output: Option<&mut LockOutput>, flags: i32,
    external: bool, intent: Intent, defer: bool) -> bool {
    let id = texture.handle();
    if texture.initial_color_key_pending {
        let synchronized = texture.keyed && texture.image.format == ImageFormat::Bgra32;
        if synchronized && renderer.synchronize_to_cpu(id, &mut texture.image).is_err() {
            return false;
        }
        color_key::apply(&mut texture.image, texture.key, texture.keyed);
        if synchronized {
            renderer.mark_cpu_modified(id);
        }
        texture.initial_color_key_pending = false;
    }
    if texture.image.pixels.is_empty() {
        let Ok(decoded) = decode_pixels(texture) else { return false };
        texture.image = decoded;
        if texture.image.format == ImageFormat::Indexed8 {
            color_key::apply_palette(&mut texture.image.palette, texture.key, texture.keyed);
        }
        color_key::apply(&mut texture.image, texture.key, texture.keyed);
    }
    if !defer
        && (external || (intent == Intent::CpuPixels && flags & 1 != 0))
        && renderer.synchronize_to_cpu(id, &mut texture.image).is_err()
    {
        return false;
    }
    if output.is_some() && !texture.image.palette.is_empty() && texture.locked_palette.is_empty() {
        if texture.locked_palette.try_reserve_exact(texture.image.palette.len()).is_err() {
            return false;
        }
        texture.locked_palette.extend_from_slice(&texture.image.palette);
    }
    texture.put_pointers();
    texture.pending_write |= flags & 2 != 0;
    texture.locks += 1;
    if let Some(output) = output {
        let image = &texture.image;
        let palette = if texture.locked_palette.is_empty() { null_mut() } else { texture.locked_palette.as_mut_ptr() };
        *output = LockOutput {
            pixels: texture.image.pixels.as_ptr() as *mut c_void,
            palette: palette.cast(),
            width: image.width,
            height: image.height,
            pitch: image.pitch,
        };
    }
    true
}

/// The last unlock after a write applies the colour key to the written pixels.
fn unlock_texture(renderer: &mut SurfaceRenderer, texture: &mut Texture) {
    texture.locks -= 1;
    if texture.locks != 0 || !texture.pending_write {
        return;
    }
    let id = texture.handle();
    let synchronized = texture.keyed && texture.image.format == ImageFormat::Bgra32;
    if synchronized && renderer.synchronize_to_cpu(id, &mut texture.image).is_err() {
        unimplemented("sgl_UnlockTexture D3D11 synchronization");
    }
    color_key::apply(&mut texture.image, texture.key, texture.keyed);
    if synchronized {
        renderer.mark_cpu_modified(id);
    }
    texture.pending_write = false;
}

fn register(texture: Box<Texture>) -> *mut c_void {
    let handle = texture.handle();
    lock().textures.insert(handle, texture);
    handle as *mut c_void
}

/// `sgl_LoadMemoryTexture`: a resource of the active archive; header only unless `flags` ask for the pixels
/// ([`LOAD_PIXELS`]). Null on a missing or undecodable resource.
///
/// # Safety
/// `name`: null or a NUL-terminated string.
pub unsafe extern "C" fn sgl_LoadMemoryTexture(name: *const c_char, flags: u32) -> *mut c_void {
    if name.is_null() || *name == 0 {
        return null_mut();
    }
    let name = CStr::from_ptr(name);
    let Some(directory) = game_directory() else { unimplemented("sgl_LoadMemoryTexture archiver") };
    let (Ok(archive), Ok(mut decoder)) =
        (Library::load(&directory.join("archiver.dll")), Decoder::load(&directory.join("AIM.dll")))
    else {
        unimplemented("sgl_LoadMemoryTexture dependencies")
    };
    let mut texture = Texture::new();
    if archive::read(&archive, ARCHIVE.load(Relaxed), name, &mut texture.encoded).is_err() {
        return null_mut();
    }
    texture.name = name.to_owned();
    let load_pixels = flags & LOAD_PIXELS != 0;
    let decoded = match decode_wide_map(name, &mut decoder, hook::current(), load_pixels) {
        Some(image) => Ok(image),
        None => {
            let mut input = texture.encoded.clone();
            if load_pixels { decoder.decode(name, &mut input) } else { decoder.inspect(name, &mut input) }
        }
    };
    let mut image = match decoded {
        Ok(image) => image,
        Err(error) => {
            let [a, b, c] = decoder.last_layout();
            let message = format!(
                "SGL texture load failed: AIM {}, resource={} flags=0x{flags:08x} bytes={} layout={a},{b},{c} \
                 hr=0x{:08x}\n",
                if load_pixels { "decode" } else { "inspect" },
                name.to_string_lossy(),
                texture.encoded.len(),
                error.hresult() as u32
            );
            debug(&message);
            if error == Error::NotImpl {
                unimplemented(&message);
            }
            return null_mut();
        }
    };
    if image::normalize(&mut image).is_err() {
        unimplemented("sgl_LoadMemoryTexture pixel format conversion");
    }
    if is_fast_forward_map(name.to_bytes()) {
        if load_pixels {
            reserve_to(&mut image.pixels, MAP_CAPACITY);
        }
        hook::set_map_source_size(DisplaySize { width: image.width, height: image.height });
    }
    adapt_chrome(name, &mut image, None);
    let indexed = image.format == ImageFormat::Indexed8;
    texture.key = color_key::get() & 0x00ff_ffff;
    texture.keyed = keyed(flags);
    texture.image = image;
    if load_pixels {
        let (pixels, palette) = (address(&texture.image.pixels), address(&texture.image.palette));
        texture.put(PIXELS, &pixels.to_le_bytes());
        if palette != 0 {
            texture.put(PALETTE, &palette.to_le_bytes());
        }
    }
    let key = texture.key;
    texture.put(KEY, &key.to_le_bytes());
    texture.put_layout();
    texture.put(FLAGS, &default_blend(flags | if indexed { FLAG_INDEXED } else { 0 }).to_le_bytes());
    register(texture)
}

/// A texture with zeroed pixels: 32-bit BGRA, or indexed with a grey palette (flag [`FLAG_INDEXED`]). None: out of
/// memory.
fn make_memory_texture(width: u16, height: u16, flags: u32) -> Option<Box<Texture>> {
    if width == 0 || height == 0 {
        unimplemented("sgl_CreateMemoryTexture dimensions");
    }
    let indexed = flags & FLAG_INDEXED != 0;
    let pitch = created_pitch(width, indexed);
    let mut texture = Texture::new();
    texture.key = color_key::get() & 0x00ff_ffff;
    texture.keyed = keyed(flags);
    texture.initial_color_key_pending = texture.keyed;
    texture.image = DecodedImage {
        width: width.into(),
        height: height.into(),
        pitch,
        format: if indexed { ImageFormat::Indexed8 } else { ImageFormat::Bgra32 },
        pixels: zeroed(u64::from(pitch) * u64::from(height)).ok()?,
        palette: if indexed { created_palette(texture.key, texture.keyed) } else { Vec::new() },
    };
    let key = texture.key;
    texture.put(KEY, &key.to_le_bytes());
    texture.put_pointers();
    texture.put_layout();
    texture.put(FLAGS, &default_blend(flags | FLAG_CREATED).to_le_bytes());
    Some(texture)
}

pub extern "C" fn sgl_CreateMemoryTexture(width: u16, height: u16, flags: u32) -> *mut c_void {
    make_memory_texture(width, height, flags).map_or(null_mut(), register)
}

// --- resolution change ---------------------------------------------------------------------------------------------

/// A texture's contents at the new screen size.
struct Replacement {
    handle: usize,
    image: DecodedImage,
    /// Chrome keeps its palette and flags.
    preserve_palette: bool,
}

/// Zeroed pixels of a screen texture at `size` (framebuffer pixels use the old layout and are redrawn). None: the
/// texture is locked by the game or not a full BGRA image.
fn resize_screen_texture(renderer: &mut SurfaceRenderer, texture: &mut Texture, size: DisplaySize,
    render_destination: usize) -> Option<DecodedImage> {
    let current = &texture.image;
    let expected_locks = u32::from(render_destination == texture.handle());
    if texture.external_locks != 0
        || texture.locks != expected_locks
        || current.format != ImageFormat::Bgra32
        || !image_valid(current)
    {
        return None;
    }
    renderer.synchronize_to_cpu(texture.handle(), &mut texture.image).ok()?;
    let pitch = u64::from(size.width) * 4;
    if pitch > u64::from(u32::MAX) {
        return None;
    }
    Some(DecodedImage {
        width: size.width,
        height: size.height,
        pitch: pitch as u32,
        format: ImageFormat::Bgra32,
        pixels: zeroed(pitch * u64::from(size.height)).ok()?,
        palette: Vec::new(),
    })
}

impl State {
    /// The fast-forward map and chrome decoded again for `size`, checked to fit their textures. None: one cannot be
    /// replaced (locked, modified by the game, or not decodable at the new size).
    fn stage_resolution_textures(&self, size: DisplaySize) -> Option<Vec<Replacement>> {
        let mut replacements = Vec::new();
        if hook::owns_layout() {
            return Some(replacements);
        }
        let replaced = |t: &Texture| is_game_chrome(t.name.to_bytes()) || is_fast_forward_map(t.name.to_bytes());
        if !self.textures.values().any(|t| replaced(t)) {
            return Some(replacements);
        }
        let mut decoder = Decoder::load(&game_directory()?.join("AIM.dll")).ok()?;
        for (&handle, texture) in &self.textures {
            let name = texture.name.as_c_str();
            let map = is_fast_forward_map(name.to_bytes());
            let chrome = is_game_chrome(name.to_bytes());
            if !map && !chrome {
                continue;
            }
            let busy = texture.external_locks != 0 || texture.locks != 0 || texture.pending_write;
            if busy || texture.externally_modified {
                return None;
            }
            let pixels = !texture.image.pixels.is_empty();
            let mut image = match map.then(|| decode_wide_map(name, &mut decoder, size, pixels)).flatten() {
                Some(image) => image,
                None => {
                    let mut encoded = texture.encoded.clone();
                    if pixels { decoder.decode(name, &mut encoded) } else { decoder.inspect(name, &mut encoded) }.ok()?
                }
            };
            image::normalize(&mut image).ok()?;
            if chrome {
                adapt_chrome(name, &mut image, Some(size));
            }
            if image.width > 0xffff || image.height > 0xffff {
                return None;
            }
            if !map && (image.format != texture.image.format || image.palette.len() != texture.image.palette.len()) {
                return None;
            }
            if pixels {
                let required = u64::from(image.pitch) * u64::from(image.height);
                if image.pixels.is_empty()
                    || required > image.pixels.len() as u64
                    || required > texture.image.pixels.capacity() as u64
                {
                    return None;
                }
                if image.format == ImageFormat::Indexed8 {
                    color_key::apply_palette(&mut image.palette, texture.key, texture.keyed);
                }
                color_key::apply(&mut image, texture.key, texture.keyed);
            } else if !image.pixels.is_empty() {
                return None;
            }
            if chrome {
                if image.palette.len() != texture.image.palette.len()
                    || (!texture.locked_palette.is_empty() && texture.locked_palette.len() != image.palette.len())
                {
                    return None;
                }
                if !texture.image.palette.is_empty() {
                    image.palette.clone_from(&texture.image.palette);
                }
            } else if !image.palette.is_empty() && image.palette.len() != 1024 {
                return None;
            }
            replacements.push(Replacement { handle, image, preserve_palette: chrome });
        }
        Some(replacements)
    }

    /// Copies the staged contents into the existing buffers (their addresses stay, the game keeps them).
    fn commit_resolution_textures(&mut self, replacements: Vec<Replacement>) {
        for Replacement { handle, image: source, preserve_palette } in replacements {
            let Some(texture) = self.textures.get_mut(&handle) else { continue };
            let target = &mut texture.image;
            if !target.pixels.is_empty() {
                target.pixels.clear();
                target.pixels.extend_from_slice(&source.pixels);
            }
            target.palette.clear();
            target.palette.extend_from_slice(&source.palette);
            if source.palette.is_empty() {
                texture.locked_palette.clear();
            } else if !texture.locked_palette.is_empty() {
                texture.locked_palette.clear();
                texture.locked_palette.extend_from_slice(&source.palette);
            }
            (target.width, target.height, target.pitch, target.format) =
                (source.width, source.height, source.pitch, source.format);
            if !preserve_palette && is_fast_forward_map(texture.name.to_bytes()) {
                hook::set_map_source_size(DisplaySize { width: target.width, height: target.height });
            }
            self.renderer.forget(handle);
            texture.put_pointers();
            texture.put_layout();
            if !preserve_palette {
                let indexed = if texture.image.format == ImageFormat::Indexed8 { FLAG_INDEXED } else { 0 };
                let flags = (texture.flags() & !FLAG_INDEXED) | indexed;
                texture.put(FLAGS, &flags.to_le_bytes());
            }
        }
    }

    /// New screen size: the screen textures, the fast-forward map and the chrome replaced, the swap chain resized, the
    /// game layout updated. False: unchanged.
    fn resize_screen(&mut self, size: DisplaySize) -> bool {
        let Some((offscreen, display)) = self.screen.as_ref().map(|s| (s.offscreen, s.display)) else { return false };
        let valid = if hook::owns_layout() { config::is_valid_size(size) } else { config::is_supported_size(size) };
        if !valid || !self.textures.contains_key(&offscreen) || !self.textures.contains_key(&display) {
            return false;
        }
        let same = [offscreen, display].iter().all(|h| {
            let image = &self.textures[h].image;
            (image.width, image.height) == (size.width, size.height)
        });
        if same {
            return self.renderer.set_screen_size(size).is_ok() && hook::update(size);
        }
        let destination = self.render_destination;
        let Self { textures, renderer, .. } = &mut *self;
        let mut resized = |handle: usize| {
            let texture = textures.get_mut(&handle)?;
            resize_screen_texture(renderer, texture, size, destination)
        };
        let Some(next_offscreen) = resized(offscreen) else { return false };
        let Some(next_display) = resized(display) else { return false };
        let Some(chrome) = self.stage_resolution_textures(size) else { return false };
        if self.renderer.set_screen_size(size).is_err() {
            return false;
        }
        self.commit_resolution_textures(chrome);
        for (handle, image) in [(offscreen, next_offscreen), (display, next_display)] {
            self.renderer.forget(handle);
            let texture = self.textures.get_mut(&handle).unwrap();
            let (pixels, pitch) = (address(&image.pixels), image.pitch);
            texture.image = image;
            texture.put(PIXELS, &pixels.to_le_bytes());
            texture.put(WIDTH, &(size.width as u16).to_le_bytes());
            texture.put(HEIGHT, &(size.height as u16).to_le_bytes());
            texture.put(PITCH, &pitch.to_le_bytes());
        }
        hook::update(size)
    }
}

/// The Options Apply button: the pending size applied and saved to `high_res.ini`.
fn apply_resolution() -> ApplyResult {
    let size = hook::pending();
    let (path, mode) = {
        let mut state = lock();
        if state.screen.is_none() {
            return ApplyResult::Failed("Cannot change resolution because the game screen is not active.".into());
        }
        if !state.resize_screen(size) {
            return ApplyResult::Failed(
                "The renderer could not prepare the selected resolution; the current size was kept.".into(),
            );
        }
        (state.config_path.clone(), state.renderer.display_mode())
    };
    match config::save(&path, size, mode) {
        Ok(()) => ApplyResult::Applied,
        Err(error) => ApplyResult::AppliedNotSaved(format!(
            "The resolution changed for this session, but high_res.ini could not be saved: {error}"
        )),
    }
}

// --- hardware and screen -------------------------------------------------------------------------------------------

pub extern "C" fn sgl_InitHardware() -> i32 {
    type Vendor = unsafe extern "C" fn(i32, i32) -> i32;
    let mut state = lock();
    if state.hardware_initialized {
        return 1;
    }
    let aim = load_game_library("AIM.dll");
    if aim.is_null() {
        report("initializing SGL hardware", "AIM.dll could not be loaded");
        return 0;
    }
    let archive = load_game_library("archiver.dll");
    // SAFETY: loaded modules; freed once on each failure path.
    unsafe {
        if archive.is_null() {
            win::FreeLibrary(aim);
            report("initializing SGL hardware", "archiver.dll could not be loaded");
            return 0;
        }
        let aim_vendor = pcore::ffi::GetProcAddress(aim, c"?AIM_SETVENDOR@@YAHHH@Z".as_ptr().cast());
        let archive_vendor = pcore::ffi::GetProcAddress(archive, c"arc_SetVendor".as_ptr().cast());
        if aim_vendor.is_null()
            || archive_vendor.is_null()
            || core::mem::transmute::<_, Vendor>(aim_vendor)(0, 0) == 0
            || core::mem::transmute::<_, Vendor>(archive_vendor)(0, 0) == 0
        {
            win::FreeLibrary(archive);
            win::FreeLibrary(aim);
            report("initializing SGL hardware", "AIM.dll or archiver.dll rejected the vendor call");
            return 0;
        }
        if let Err(error) = state.renderer.initialize() {
            win::FreeLibrary(archive);
            win::FreeLibrary(aim);
            report_error("initializing the Direct3D 11 renderer", state.renderer.init_failure_stage(), error);
            return 0;
        }
    }
    state.aim_library = aim;
    state.archive_library = archive;
    color_key::initialize();
    state.hardware_initialized = true;
    1
}

impl State {
    fn destroy_screen(&mut self) {
        let Some((offscreen, display)) = self.screen.as_ref().map(|s| (s.offscreen, s.display)) else { return };
        window_binding::hook::remove();
        mouse::hook::remove();
        if self.render_destination != 0 {
            match self.textures.get_mut(&self.render_destination) {
                Some(texture) if texture.locks == 1 => unlock_texture(&mut self.renderer, texture),
                _ => unimplemented("sgl_DestroyActiveScreen locked destination"),
            }
        }
        self.render_source = 0;
        self.render_destination = 0;
        self.renderer.forget(offscreen);
        self.renderer.forget(display);
        self.textures.remove(&offscreen);
        self.textures.remove(&display);
        self.renderer.close_screen();
        self.screen = None;
    }

    fn mouse_sizes(&self) -> mouse::Sizes {
        let render = self.renderer.screen_size();
        mouse::Sizes {
            logical_width: self.logical_width as u32,
            logical_height: self.logical_height as u32,
            render_width: render.width,
            render_height: render.height,
        }
    }
}

/// `sgl_InitScreen`: the swap chain of `window` and the offscreen / display textures at the render size; the mouse,
/// resolution, frame limiter, water and window bindings installed. `settings`: logical width, height (null: 640x480).
///
/// # Safety
/// `settings`: null or two readable values.
pub unsafe extern "C" fn sgl_InitScreen(window: *mut c_void, fullscreen: i32, _name: *const c_char,
    settings: *const u32) -> *mut c_void {
    city::verify_executable();
    city::patch_bottom_band();
    let requested = (!settings.is_null()).then(|| (*settings, *settings.add(1)));
    if window.is_null()
        || win::IsWindow(window) == 0
        || (fullscreen != 0 && fullscreen != 1)
        || requested.is_some_and(|(w, h)| w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32)
    {
        report("invalid SGL screen arguments", "window, fullscreen flag, or dimensions rejected");
        return null_mut();
    }
    let mut state = lock();
    if state.screen.is_some() {
        unimplemented("sgl_InitScreen multiple screens");
    }
    let previous = (state.logical_width, state.logical_height);
    let (logical_width, logical_height) = requested.map_or((640, 480), |(w, h)| (w as i32, h as i32));
    let Some(executable) = module_path(null_mut()) else {
        report("locating game executable", "GetModuleFileNameW failed or truncated the path");
        return null_mut();
    };
    let config_path = executable.with_file_name("high_res.ini");
    // A patched executable requests its own screen size (P2.CFG BREITE/HOEHE); render at that size.
    let game_size = hook::owns_layout().then(|| match requested {
        Some((w, h)) if !is_logical_layout_size(w, h) => DisplaySize { width: w, height: h },
        _ => DisplaySize::default(),
    });
    if let Err((error, message)) = state.renderer.open_screen(window, &config_path, game_size) {
        let detail = if message.is_empty() { "window or swap chain setup failed" } else { &message };
        report_error("opening D3D11 screen", detail, error);
        return null_mut();
    }
    state.config_path = config_path;
    let size = state.renderer.screen_size();
    let (Some(offscreen), Some(display)) = (
        make_memory_texture(size.width as u16, size.height as u16, 0),
        make_memory_texture(size.width as u16, size.height as u16, 0),
    ) else {
        report("allocating screen buffers", "could not create both render-size buffers");
        state.renderer.close_screen();
        return null_mut();
    };
    let screen = Box::new(Screen { offscreen: offscreen.handle(), display: display.handle() });
    let state = &mut *state;
    state.textures.insert(screen.offscreen, offscreen);
    state.textures.insert(screen.display, display);
    if let Some(texture) = state.textures.get_mut(&state.render_destination) {
        unlock_texture(&mut state.renderer, texture);
    }
    state.render_source = 0;
    state.render_destination = screen.offscreen;
    if let Some(texture) = state.textures.get_mut(&screen.offscreen) {
        lock_texture(&mut state.renderer, texture, None, 2, false, Intent::CpuPixels, false);
    }
    state.constant_color = 0xffff_ffff;
    state.screen = Some(screen);
    (state.logical_width, state.logical_height) = (logical_width, logical_height);
    let fail = |state: &mut State, stage: &str, detail: &str| {
        report(stage, detail);
        state.destroy_screen();
        (state.logical_width, state.logical_height) = previous;
    };
    if !mouse::hook::install(window, state.mouse_sizes()) {
        let message = format!("Cannot install SGL mouse coordinate transform: error={}\n", pcore::ffi::GetLastError());
        fail(state, "installing mouse transform", &message);
        return null_mut();
    }
    // Patrician III: without the game resolution hooks the game is not bound, so the water binding does nothing
    // either. Patrician II has no resolution hooks; the water binding checks its executable itself.
    if game::executable() != Executable::Patrician2 {
        if let Err(error) = hook::install(size, apply_resolution) {
            fail(state, "installing game resolution", &error);
            return null_mut();
        }
    }
    if !hook::set_frame_limit(state.renderer.max_fps()) {
        debug("Frame limit: the game's frame limiter does not match the verified executable\n");
    }
    city::install_water(state);
    // Not fatal: without it the window still works, but the game can move it, keep it topmost and hold capture.
    if !window_binding::hook::install(window, state.renderer.display_mode() == DisplayMode::Borderless) {
        debug("Cannot bind the game's window placement, capture and cursor calls\n");
    }
    state.screen.as_deref().map_or(null_mut(), |s| s as *const Screen as *mut c_void)
}

pub extern "C" fn sgl_SetConstantZVal(value: f32) -> f32 {
    if !value.is_finite() {
        unimplemented("sgl_SetConstantZVal parameter");
    }
    core::mem::replace(&mut lock().constant_z, value)
}

pub extern "C" fn sgl_SetScreenDimensions(_: i32, _: i32, width: i32, height: i32, near_plane: f32, far_plane: f32) {
    if width <= 0
        || height <= 0
        || !near_plane.is_finite()
        || !far_plane.is_finite()
        || near_plane <= 0.0
        || far_plane <= near_plane
    {
        unimplemented("sgl_SetScreenDimensions parameters");
    }
    let sizes = {
        let mut state = lock();
        (state.logical_width, state.logical_height) = (width, height);
        state.mouse_sizes()
    };
    mouse::hook::update(sizes);
    sgl_SetConstantZVal(near_plane);
}

/// The zoom factor is not used by the 2D renderer. The game passes three floats (600.0, 600.0, 1.0 or 400.0, 400.0,
/// 1.0).
pub extern "C" fn sgl_SetZoomFactor(x: f32, y: f32, z: f32) -> i32 {
    if !(x.is_finite() && y.is_finite() && z.is_finite()) || x <= 0.0 || y <= 0.0 || z <= 0.0 {
        unimplemented("sgl_SetZoomFactor parameters");
    }
    1
}

pub extern "C" fn sgl_DestroyActiveScreen() {
    lock().destroy_screen();
}

/// `sgl_SwitchScreenMode` (width, height, bits 16 or 32). Game views use the resolution chosen in the options or
/// `high_res.ini`: some code paths (saving with the P3Modding modloader) request the game's own 1280x1024, which would
/// switch the game to it; a patched executable's own size is used as is. 640x480 / 800x600 menus keep the render size.
///
/// # Safety
/// `requested`: null or three readable values.
pub unsafe extern "C" fn sgl_SwitchScreenMode(requested: *const u32) -> i32 {
    if requested.is_null() || !matches!(*requested.add(2), 16 | 32) {
        return 0;
    }
    let (mut width, mut height) = (*requested, *requested.add(1));
    let logical_layout = is_logical_layout_size(width, height);
    let game_layout = hook::owns_layout();
    if !logical_layout && !game_layout {
        let chosen = hook::current();
        if config::is_supported_size(chosen) {
            (width, height) = (chosen.width, chosen.height);
        }
    }
    let size = DisplaySize { width, height };
    let valid = if game_layout { config::is_valid_size(size) } else { config::is_supported_size(size) };
    if !logical_layout && !valid {
        return 0;
    }
    let sizes = {
        let mut state = lock();
        if state.screen.is_none() || (!logical_layout && !state.resize_screen(size)) {
            return 0;
        }
        (state.logical_width, state.logical_height) = (width as i32, height as i32);
        state.mouse_sizes()
    };
    mouse::hook::update(sizes);
    1
}

pub extern "C" fn sgl_CleanUp() {
    lock().destroy_screen();
}

pub extern "C" fn sgl_ShotDown() {
    let mut state = lock();
    state.destroy_screen();
    city::remove_water(&mut state);
    hook::remove();
    state.renderer.shutdown();
    // SAFETY: modules loaded by `sgl_InitHardware`.
    unsafe {
        if !state.archive_library.is_null() {
            win::FreeLibrary(state.archive_library);
        }
        if !state.aim_library.is_null() {
            win::FreeLibrary(state.aim_library);
        }
    }
    state.archive_library = null_mut();
    state.aim_library = null_mut();
    state.hardware_initialized = false;
    state.config_path = PathBuf::new();
}

pub extern "C" fn sgl_SwapBuffer(flags: u32) -> i32 {
    let sizes = {
        let mut state = lock();
        let Some(display) = state.screen.as_ref().map(|s| s.display).filter(|_| flags == 2) else {
            unimplemented("sgl_SwapBuffer state")
        };
        state.fast_forward_overlay = false;
        hook::refresh_map_layout();
        let State { textures, renderer, .. } = &mut *state;
        let Some(output) = textures.get(&display) else { unimplemented("sgl_SwapBuffer state") };
        if renderer.present(display, &output.image).is_err() {
            unimplemented("sgl_SwapBuffer D3D11");
        }
        state.mouse_sizes()
    };
    mouse::hook::update(sizes);
    0
}

// --- texture access ------------------------------------------------------------------------------------------------

/// `sgl_LockTexture(handle, output, flags)`: passes the return address on, which tells the city water effect's lock
/// apart.
///
/// # Safety
/// As [`lock_from`].
#[unsafe(naked)]
pub unsafe extern "C" fn sgl_LockTexture(_handle: *mut c_void, _output: *mut LockOutput, _flags: i32) -> i32 {
    core::arch::naked_asm!(
        "push dword ptr [esp]",
        "push dword ptr [esp + 16]",
        "push dword ptr [esp + 16]",
        "push dword ptr [esp + 16]",
        "call {lock}",
        "add esp, 16",
        "ret",
        lock = sym lock_from,
    )
}

/// The original locks every texture the same way whatever the flags; values other than read (1), write (2) and both
/// (3) are treated as both, so neither the readback nor the upload is skipped.
///
/// # Safety
/// `output`: null or writable.
unsafe extern "C" fn lock_from(handle: *mut c_void, output: *mut LockOutput, flags: i32, caller: usize) -> i32 {
    let flags = if (1..=3).contains(&flags) { flags } else { 3 };
    let mut state = lock();
    let water_lock = state.water.installed && caller == city::lock_return() && handle as isize == -4 && flags == 3;
    let handle = state.screen_alias(handle as usize);
    let State { textures, renderer, water, .. } = &mut *state;
    let Some(texture) = textures.get_mut(&handle) else { unimplemented("sgl_LockTexture object") };
    if texture.external_locks == u32::MAX {
        unimplemented("sgl_LockTexture nesting");
    }
    let defer = water_lock && texture.external_locks == 0 && texture.image.format == ImageFormat::Bgra32;
    if !lock_texture(renderer, texture, output.as_mut(), flags, true, Intent::CpuPixels, defer) {
        return 0;
    }
    texture.external_locks += 1;
    if defer {
        water.lock_deferred = true;
        water.deferred_texture = handle;
    } else {
        texture.external_write_pending |= flags & 2 != 0;
    }
    1
}

pub extern "C" fn sgl_UnlockTexture(handle: *mut c_void) {
    let mut state = lock();
    let handle = state.screen_alias(handle as usize);
    let destination = state.render_destination;
    let State { textures, renderer, water, .. } = &mut *state;
    let Some(texture) = textures
        .get_mut(&handle)
        .filter(|t| t.locks != 0 && t.external_locks != 0 && !(handle == destination && t.locks == 1))
    else {
        unimplemented("sgl_UnlockTexture object")
    };
    if handle == water.deferred_texture && texture.external_locks == 1 {
        // The effect binding already uploaded the tiles it wrote; the rest of the surface is unchanged.
        unlock_texture(renderer, texture);
        texture.external_locks -= 1;
        water.deferred_texture = 0;
        water.lock_deferred = false;
        return;
    }
    let final_write = texture.external_locks == 1 && texture.external_write_pending;
    unlock_texture(renderer, texture);
    texture.external_locks -= 1;
    if final_write {
        renderer.mark_cpu_modified(handle);
        texture.external_write_pending = false;
        texture.externally_modified = true;
    }
}

/// # Safety
/// `palette`: null or 256 writable BGRA entries (the colour key is applied to them in place).
pub unsafe extern "C" fn sgl_ChangePalette(handle: *mut c_void, palette: *mut u32) -> i32 {
    if handle.is_null() {
        return 0;
    }
    let mut state = lock();
    let State { textures, renderer, .. } = &mut *state;
    let Some(texture) = textures.get_mut(&(handle as usize)) else { unimplemented("sgl_ChangePalette object") };
    if !lock_texture(renderer, texture, None, 1, false, Intent::CpuPixels, false) {
        return 0;
    }
    if !texture.image.palette.is_empty() {
        if palette.is_null() {
            unimplemented("sgl_ChangePalette palette");
        }
        let entries = core::slice::from_raw_parts_mut(palette.cast::<u8>(), 1024);
        color_key::apply_palette(entries, texture.key, texture.keyed);
        let length = texture.image.palette.len().min(1024);
        texture.image.palette[..length].copy_from_slice(&entries[..length]);
        renderer.mark_palette_modified(handle as usize);
    }
    unlock_texture(renderer, texture);
    0
}

pub extern "C" fn sgl_ChangeTextureFlags(handle: *mut c_void, flags: u32) -> u32 {
    let mut state = lock();
    let Some(texture) = state.textures.get_mut(&(handle as usize)) else {
        unimplemented("sgl_ChangeTextureFlags object")
    };
    let current = texture.flags();
    texture.put(FLAGS, &changed_flags(current, flags).to_le_bytes());
    current & FLAG_TOGGLE_MASK
}

pub extern "C" fn sgl_GetColorKey(handle: *mut c_void) -> u32 {
    let state = lock();
    let handle = state.screen_alias(handle as usize);
    let Some(texture) = state.textures.get(&handle) else { unimplemented("sgl_GetColorKey object") };
    if texture.header[FLAGS] & 7 != 0 {
        texture.key
    } else {
        0
    }
}

pub extern "C" fn sgl_PrefetchTexture(handle: *mut c_void) {
    if !lock().textures.contains_key(&(handle as usize)) {
        unimplemented("sgl_PrefetchTexture object");
    }
}

/// The game calls this on Ctrl+S. The original writes the screen to `grabs/Grab_<n>.bmp`; no screenshot is taken here.
pub extern "C" fn sgl_GrabScreen(_: i32, _: *const c_char) {}

/// The game reports archive and texture failures through this and continues. Like the original, the text is shown in
/// an error box captioned "SGL".
///
/// # Safety
/// `text`: null or NUL-terminated.
pub unsafe extern "C" fn sgl_MessageBox(text: *const c_char) -> i32 {
    let text = if text.is_null() { c"".as_ptr() } else { text };
    let flags = win::MB_OK | win::MB_ICONERROR | win::MB_TASKMODAL;
    win::MessageBoxA(null_mut(), text.cast(), c"SGL".as_ptr().cast(), flags)
}

/// # Safety
/// `texture`: null or a texture header; `output`: three writable values.
pub unsafe extern "C" fn sgl_GetTextureInfo(texture: *const u8, output: *mut u32) {
    if texture.is_null() {
        output.write(0);
        output.add(1).write(0);
        output.add(2).write(0);
        return;
    }
    let read = |offset: usize| u32::from((texture.add(offset) as *const u16).read_unaligned());
    output.write(read(WIDTH));
    output.add(1).write(read(HEIGHT));
    output.add(2).write(texture as u32);
}

pub extern "C" fn sgl_SetRenderSource(handle: *mut c_void) -> *mut c_void {
    let mut state = lock();
    let handle = state.screen_alias(handle as usize);
    if handle != 0 && !state.textures.contains_key(&handle) {
        unimplemented("sgl_SetRenderSource object");
    }
    let previous = core::mem::replace(&mut state.render_source, handle);
    state.external_handle(previous)
}

/// An indexed destination is never selected (the original draws nothing into it).
pub extern "C" fn sgl_SetRenderDest(handle: *mut c_void) -> *mut c_void {
    let mut state = lock();
    let mut handle = state.screen_alias(handle as usize);
    if handle != 0 {
        let Some(texture) = state.textures.get(&handle) else { unimplemented("sgl_SetRenderDest object") };
        if texture.image.format == ImageFormat::Indexed8 {
            handle = 0;
        }
    }
    let previous = state.render_destination;
    if previous == handle {
        return state.external_handle(previous);
    }
    let State { textures, renderer, .. } = &mut *state;
    if let Some(texture) = textures.get_mut(&previous) {
        unlock_texture(renderer, texture);
    }
    state.render_destination = 0;
    let State { textures, renderer, .. } = &mut *state;
    let locked = textures
        .get_mut(&handle)
        .is_some_and(|texture| lock_texture(renderer, texture, None, 2, false, Intent::CpuPixels, false));
    if locked {
        state.render_destination = handle;
    }
    state.external_handle(previous)
}

pub extern "C" fn sgl_FreeMemoryTexture(handle: *mut c_void) {
    let handle = handle as usize;
    if handle == 0 {
        return;
    }
    let mut state = lock();
    if state.is_screen(handle) {
        return;
    }
    if !state.textures.contains_key(&handle) {
        unimplemented("sgl_FreeMemoryTexture object");
    }
    if state.render_source == handle {
        state.render_source = 0;
    }
    if state.render_destination == handle {
        state.render_destination = 0;
    }
    state.renderer.forget(handle);
    state.textures.remove(&handle);
}

pub extern "C" fn sgl_FreeTexture(handle: *mut c_void) {
    sgl_FreeMemoryTexture(handle);
}

// --- clipping ------------------------------------------------------------------------------------------------------

pub extern "C" fn sgl_Set2dClippingMode(mode: i32) -> i32 {
    let mut state = lock();
    state.clipping_mode = if mode < 0 { 2 } else { mode };
    core::mem::replace(&mut state.requested_clipping_mode, mode)
}

pub extern "C" fn sgl_Get2dClippingMode() -> i32 {
    lock().requested_clipping_mode
}

pub extern "C" fn sgl_CreateClipper() -> *mut c_void {
    let clipper = Box::<Clipper>::default();
    let handle = &*clipper as *const Clipper as usize;
    lock().clippers.insert(handle, clipper);
    handle as *mut c_void
}

pub extern "C" fn sgl_GetRectClipper() -> *mut c_void {
    sgl_CreateClipper()
}

/// Null selects the default clipper; returns the previous one.
pub extern "C" fn sgl_SetActiveClipper(handle: *mut c_void) -> *mut c_void {
    let mut state = lock();
    let previous = state.active_clipper;
    let handle = handle as usize;
    state.active_clipper = if handle == 0 || handle == state.default_address() {
        state.default_address()
    } else if state.clippers.contains_key(&handle) {
        handle
    } else {
        unimplemented("sgl_SetActiveClipper object")
    };
    if state.active_clipper != previous {
        state.clipper_version += 1;
    }
    previous as *mut c_void
}

pub extern "C" fn sgl_FreeClipper(handle: *mut c_void) {
    let handle = handle as usize;
    if handle == 0 {
        return;
    }
    let mut state = lock();
    if handle == state.default_address() {
        return;
    }
    if state.clippers.remove(&handle).is_none() {
        unimplemented("sgl_FreeClipper object");
    }
    if state.active_clipper == handle {
        state.active_clipper = state.default_address();
    }
    state.clipper_version += 1;
}

pub extern "C" fn sgl_FreeRectClipper(handle: *mut c_void) {
    sgl_FreeClipper(handle);
}

/// The active clipper takes the rectangles of `source`.
pub extern "C" fn sgl_CopyClipper(source: *mut c_void) {
    let mut state = lock();
    let source = source as usize;
    if source == 0 {
        unimplemented("sgl_CopyClipper source");
    }
    let rectangles = if source == state.default_address() {
        state.default_clipper.rectangles.clone()
    } else {
        let Some(clipper) = state.clippers.get(&source) else { unimplemented("sgl_CopyClipper object") };
        clipper.rectangles.clone()
    };
    if source == state.active_clipper {
        return;
    }
    let state = &mut *state;
    active_mut(&mut state.clippers, &mut state.default_clipper, state.active_clipper).assign(&rectangles);
    state.clipper_version += 1;
}

/// # Safety
/// `r`: null or a readable rectangle.
unsafe fn change_clip(r: *const PixelRect, operation: Operation) {
    let Some(&r) = r.as_ref() else { unimplemented("clip rectangle") };
    if r.left >= r.right || r.top >= r.bottom {
        return;
    }
    let mut state = lock();
    let state = &mut *state;
    let clipper = active_mut(&mut state.clippers, &mut state.default_clipper, state.active_clipper);
    if clipper.change(r, operation, &mut state.scratch) {
        state.clipper_version += 1;
    }
}

/// # Safety
/// `r`: a readable rectangle.
pub unsafe extern "C" fn sgl_AddClipRect_r(r: *const PixelRect) {
    change_clip(r, Operation::Union);
}

/// # Safety
/// `r`: a readable rectangle.
pub unsafe extern "C" fn sgl_SubClipRect_r(r: *const PixelRect) {
    change_clip(r, Operation::Difference);
}

pub extern "C" fn sgl_AddClipRect_4i(left: i32, top: i32, right: i32, bottom: i32) {
    // SAFETY: a local rectangle.
    unsafe { change_clip(&PixelRect::new(left, top, right, bottom), Operation::Union) };
}

pub extern "C" fn sgl_SubClipRect_4i(left: i32, top: i32, right: i32, bottom: i32) {
    // SAFETY: a local rectangle.
    unsafe { change_clip(&PixelRect::new(left, top, right, bottom), Operation::Difference) };
}

pub extern "C" fn sgl_ResetClipper() {
    let mut state = lock();
    let state = &mut *state;
    active_mut(&mut state.clippers, &mut state.default_clipper, state.active_clipper).reset();
    state.clipper_version += 1;
}

/// # Safety
/// `r`: a readable rectangle.
pub unsafe extern "C" fn sgl_IsRectInClippingRegion(r: *const PixelRect) -> i32 {
    let Some(&r) = r.as_ref() else { unimplemented("sgl_IsRectInClippingRegion rectangle") };
    let state = lock();
    let [left, top, right, bottom] = state.clip_rectangle;
    i32::from(match state.clipping_mode {
        1 => r.left < right && r.right > left && r.top < bottom && r.bottom > top,
        2 | 3 => state.rectangles().iter().any(|&region| intersects(region, r)),
        _ => true,
    })
}

pub extern "C" fn sgl_SetClipRect_4i(left: i32, top: i32, right: i32, bottom: i32) {
    lock().clip_rectangle = [left, top, right, bottom];
}

pub extern "C" fn sgl_SetClipRect(left: i32, top: i32, right: i32, bottom: i32) {
    sgl_SetClipRect_4i(left, top, right, bottom);
}

/// # Safety
/// `r`: four readable values.
pub unsafe extern "C" fn sgl_SetClipRect_r(r: *const [i32; 4]) {
    lock().clip_rectangle = r.read_unaligned();
}

/// # Safety
/// `r`: four writable values.
pub unsafe extern "C" fn sgl_GetClipRect_r(r: *mut [i32; 4]) {
    r.write_unaligned(lock().clip_rectangle);
}

/// # Safety
/// Each pointer: one writable value.
pub unsafe extern "C" fn sgl_GetClipRect_4i(left: *mut i32, top: *mut i32, right: *mut i32, bottom: *mut i32) {
    let [l, t, r, b] = lock().clip_rectangle;
    left.write(l);
    top.write(t);
    right.write(r);
    bottom.write(b);
}

// --- colour, blend and fonts ---------------------------------------------------------------------------------------

pub extern "C" fn sgl_GetConstantColor() -> u32 {
    lock().constant_color
}

pub extern "C" fn sgl_SetConstantColor(color: u32) -> u32 {
    core::mem::replace(&mut lock().constant_color, color)
}

pub extern "C" fn sgl_SetBlendMode(mode: u32) -> u32 {
    u32::from(core::mem::replace(&mut lock().blend_mode, mode as u8))
}

pub extern "C" fn sgl_SetTextMode(mode: i32) {
    lock().text_mode = mode;
}

pub extern "C" fn sgl_SetFont(font: *const c_void) {
    lock().font = font as usize;
}

/// The key of textures created from now on (`color_key.cpp`).
pub extern "C" fn sgl_SetColorKey(value: u32) -> u32 {
    color_key::set(value)
}

/// # Safety
/// `characters`: null or NUL-terminated.
#[allow(clippy::too_many_arguments)]
unsafe fn create_font(characters: *const u8, texture_handle: *mut c_void, glyph_width: i32, glyph_height: i32,
    spacing: i32, space_width: i32, kerned: bool, fixed_width: i32) -> *mut c_void {
    let texture_handle = texture_handle as usize;
    if characters.is_null() || texture_handle == 0 {
        return null_mut();
    }
    let mut state = lock();
    let State { textures, renderer, fonts, .. } = &mut *state;
    let Some(texture) = textures.get_mut(&texture_handle).filter(|_| glyph_width > 0 && glyph_height > 0) else {
        unimplemented("sgl_MemoryFont_CreateProportional parameters")
    };
    if texture.image.format != ImageFormat::Bgra32 || glyph_height as u32 > texture.image.height {
        unimplemented("sgl_MemoryFont_CreateProportional image");
    }
    let limit = glyph_limit(texture.image.width, glyph_width) as usize;
    if limit == 0 {
        unimplemented("sgl_MemoryFont_CreateProportional glyph width");
    }
    let characters: Vec<u8> = (0..limit).map(|i| *characters.add(i)).take_while(|&c| c != 0).collect();
    if !lock_texture(renderer, texture, None, 1, false, Intent::CpuPixels, false) {
        return null_mut();
    }
    let image = &texture.image;
    let font = build_font(&characters, &image.pixels, image.pitch as usize, glyph_width, glyph_height, spacing,
        space_width, kerned, fixed_width);
    unlock_texture(renderer, texture);
    let mut font = font.unwrap_or_else(|stage| unimplemented(stage));
    let widths = address(&font.widths);
    let kerning = if kerned { address(&font.kerning) } else { 0 };
    font.header[FONT_WIDTHS..FONT_WIDTHS + 4].copy_from_slice(&widths.to_le_bytes());
    font.header[FONT_KERNING..FONT_KERNING + 4].copy_from_slice(&kerning.to_le_bytes());
    font.header[FONT_TEXTURE..FONT_TEXTURE + 4].copy_from_slice(&(texture_handle as u32).to_le_bytes());
    let handle = font.header.as_ptr() as usize;
    fonts.insert(handle, font);
    handle as *mut c_void
}

/// # Safety
/// `characters`: null or NUL-terminated.
pub unsafe extern "C" fn sgl_MemoryFont_CreateProportional(characters: *const u8, texture: *mut c_void,
    glyph_width: i32, glyph_height: i32, spacing: i32, space_width: i32) -> *mut c_void {
    create_font(characters, texture, glyph_width, glyph_height, spacing, space_width, false, -1)
}

/// # Safety
/// `characters`: null or NUL-terminated.
pub unsafe extern "C" fn sgl_MemoryFont_CreateKerning(characters: *const u8, texture: *mut c_void, glyph_width: i32,
    glyph_height: i32, spacing: i32, space_width: i32) -> *mut c_void {
    create_font(characters, texture, glyph_width, glyph_height, spacing, space_width, true, -1)
}

/// # Safety
/// `characters`: null or NUL-terminated.
pub unsafe extern "C" fn sgl_MemoryFont_CreateFixed(characters: *const u8, texture: *mut c_void, glyph_width: i32,
    glyph_height: i32, advance: i32) -> *mut c_void {
    if advance < 0 {
        unimplemented("sgl_MemoryFont_CreateFixed advance");
    }
    create_font(characters, texture, glyph_width, glyph_height, 0, 0, false, advance)
}

pub extern "C" fn sgl_FreeFont(handle: *mut c_void) {
    if handle.is_null() {
        return;
    }
    if lock().fonts.remove(&(handle as usize)).is_none() {
        unimplemented("sgl_FreeFont object");
    }
}

/// A font header as the game passes it (see [`FONT_HEADER_SIZE`]).
struct FontView {
    glyph_width: i32,
    glyph_height: i32,
    glyph_count: u32,
    map: &'static [u8],
    widths: &'static [u8],
    kerning: Option<&'static [u8]>,
    texture: usize,
}

/// # Safety
/// `font`: a font header with valid widths (and kerning) tables.
unsafe fn font_view(font: usize) -> FontView {
    let field = |offset: usize| ((font + offset) as *const u32).read_unaligned();
    let glyph_count = field(FONT_GLYPH_COUNT);
    let table = |offset: usize, len: u32| {
        let pointer = field(offset) as usize as *const u8;
        (!pointer.is_null()).then(|| core::slice::from_raw_parts(pointer, len as usize))
    };
    FontView {
        glyph_width: field(4) as i32,
        glyph_height: field(8) as i32,
        glyph_count,
        map: core::slice::from_raw_parts((font + FONT_MAP) as *const u8, 256),
        widths: table(FONT_WIDTHS, glyph_count).unwrap_or(&[]),
        kerning: table(FONT_KERNING, glyph_count.wrapping_mul(glyph_count)),
        texture: field(FONT_TEXTURE) as usize,
    }
}

/// # Safety
/// `text`: NUL-terminated; the active font as for [`font_view`].
pub unsafe extern "C" fn sgl_StrLen(text: *const u8) -> i32 {
    let state = lock();
    if *text == 0 || state.font == 0 {
        return 0;
    }
    let font = font_view(state.font);
    text_width(font.map, font.widths, font.kerning, font.glyph_count, CStr::from_ptr(text.cast()).to_bytes())
}

// --- legacy render state -------------------------------------------------------------------------------------------

pub extern "C" fn sgl_SetZBufferMode(mode: u32) -> u32 {
    lock().render_state.set_z_buffer_mode(mode)
}

pub extern "C" fn sgl_SetZWrite(enabled: i32) -> bool {
    lock().render_state.set_z_write(enabled)
}

pub extern "C" fn sgl_EnableFog(enabled: i32) -> bool {
    lock().render_state.enable_fog(enabled)
}

pub extern "C" fn sgl_EnableBackfaceCulling(enabled: u32) -> u32 {
    lock().render_state.enable_backface_culling(enabled)
}

pub extern "C" fn sgl_SetPolygonDrawMode(mode: i32) {
    lock().render_state.set_polygon_draw_mode(mode);
}

// --- drawing -------------------------------------------------------------------------------------------------------

impl State {
    /// Flag 1 clears the whole destination, ignoring the clip and the blend mode ([`clear_pixel`]); other flags do
    /// nothing. The display texture is never cleared.
    fn clear(&mut self, flags: u32, color: u32) {
        let target = self.render_destination;
        if flags & 1 == 0 || self.screen.as_ref().is_some_and(|s| s.display == target) {
            return;
        }
        let State { textures, renderer, .. } = &mut *self;
        let Some(texture) = textures.get_mut(&target).filter(|t| t.image.format != ImageFormat::Indexed8) else {
            return;
        };
        let image = &mut texture.image;
        if color >> 24 != 0xff && renderer.synchronize_to_cpu(target, image).is_err() {
            unimplemented("sgl_ClearBuffer D3D11 synchronization");
        }
        if image_valid(image) {
            let bpp = image.format.bytes_per_pixel() as usize;
            let row = image.width as usize * bpp;
            for line in image.pixels.chunks_mut(image.pitch as usize).take(image.height as usize) {
                for pixel in line[..row].chunks_exact_mut(bpp) {
                    clear_pixel(pixel, color);
                }
            }
        }
        renderer.mark_cpu_modified(target);
    }

    /// Fills the logical rectangle in the constant colour within the active clips, or within `only_clip` (logical,
    /// inside the destination) when given. Pixels whose centres lie inside the mapped rectangle are filled, as the GPU
    /// rasterises it and as clips are mapped. A destination whose current pixels are on the GPU is filled there (the
    /// blend modes reproduce [`fill_pixel`]); otherwise on the CPU.
    fn fill_solid_rect(&mut self, x: i32, y: i32, width: i32, height: i32, only_clip: Option<PixelRect>) {
        let target = self.render_destination;
        let Some(texture) = self.textures.get(&target) else { return };
        if width <= 0 || height <= 0 {
            return;
        }
        let image = &texture.image;
        if !matches!(image.format, ImageFormat::Bgra32 | ImageFormat::Bgr24) || !image_valid(image) {
            unimplemented("sgl_FillSolidRect destination format");
        }
        let (image_width, image_height) = (image.width, image.height);
        let mut area = frect(x as f32, y as f32, (f64::from(x) + f64::from(width)) as f32,
            (f64::from(y) + f64::from(height)) as f32);
        let transform = self.screen_transform(target, image_width, image_height);
        if let Some(t) = &transform {
            area = t.map(area);
        }
        let bound = |v: f32, extent: u32| screen::pixel_edge(f64::from(v)).clamp(0.0, f64::from(extent)) as i32;
        let fill = PixelRect::new(bound(area.left, image_width), bound(area.top, image_height),
            bound(area.right, image_width), bound(area.bottom, image_height));
        if !nonempty(fill) {
            return;
        }
        let full = PixelRect::new(0, 0, image_width as i32, image_height as i32);
        let mut clips = core::mem::take(&mut self.clips);
        if self.renderer.gpu_holds_newer_pixels(target) {
            let (bytes, blend, modulation) = fill_draw(self.constant_color, self.blend_mode);
            let key = u32::from_le_bytes(bytes);
            if !self.fill_sources.contains_key(&key) {
                if self.fill_sources.len() >= 1024 {
                    for (_, source) in self.fill_sources.drain() {
                        self.renderer.forget(&*source as *const DecodedImage as usize);
                    }
                }
                self.fill_sources.insert(key, pixel(bytes));
            }
            match only_clip {
                Some(only) => {
                    clips.clear();
                    clips.extend(map_clip(only, transform.as_ref()));
                }
                None => self.cached_draw_clips(target, image_width, image_height, transform.as_ref(), None, &mut clips),
            }
            let State { textures, renderer, fill_sources, .. } = &mut *self;
            let source = &fill_sources[&key];
            let source_id = &**source as *const DecodedImage as usize;
            let target_rect = Rect {
                left: fill.left as f32,
                top: fill.top as f32,
                right: fill.right as f32,
                bottom: fill.bottom as f32,
            };
            let unit = Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
            for &c in &clips {
                let Some(region) = intersection(fill, c).and_then(|r| intersection(r, full)) else { continue };
                let result = renderer.draw(source_id, source, target, &textures[&target].image, unit, target_rect,
                    clip(region), None, blend, modulation, Sampling::SglFixedPoint);
                if let Err((stage, _)) = result {
                    unimplemented(stage);
                }
            }
            self.clips = clips;
            return;
        }
        match only_clip {
            Some(only) => {
                clips.clear();
                clips.push(only);
            }
            None => self.logical_draw_clips(target, image_width, image_height, &mut clips),
        }
        let (color, blend_mode) = (self.constant_color, self.blend_mode);
        let State { textures, renderer, .. } = &mut *self;
        let texture = textures.get_mut(&target).unwrap();
        if renderer.synchronize_to_cpu(target, &mut texture.image).is_err() {
            unimplemented("sgl_FillSolidRect D3D11 synchronization");
        }
        let image = &mut texture.image;
        let (bpp, pitch) = (image.format.bytes_per_pixel() as usize, image.pitch as usize);
        let mut modified = false;
        for &c in &clips {
            let Some(c) = (match &transform {
                Some(t) => t.map_clip(c),
                None => Some(c),
            }) else {
                continue;
            };
            let Some(region) = intersection(fill, c).and_then(|r| intersection(r, full)) else { continue };
            modified = true;
            for row in region.top as usize..region.bottom as usize {
                let start = row * pitch;
                let line = &mut image.pixels[start + region.left as usize * bpp..start + region.right as usize * bpp];
                for pixel in line.chunks_exact_mut(bpp) {
                    fill_pixel(pixel, color, blend_mode);
                }
            }
        }
        if modified {
            renderer.mark_cpu_modified(target);
        }
        self.clips = clips;
    }

    /// The 800x600 menus fill only the middle of the display; the bars beside (or above and below) them keep the last
    /// full-size frame. After a game ended, the main menu and the menus opened from it kept its pictures there, so
    /// the main menu clears the bars to black, as they are after startup.
    fn clear_display_border(&mut self) {
        let Some(display) = self.screen.as_ref().map(|s| s.display) else { return };
        let Some(texture) = self.textures.get(&display) else { return };
        let (width, height) = (texture.image.width, texture.image.height);
        let Some(transform) = self.screen_transform(display, width, height) else { return };
        let (bars, count) = transform.border_rectangles();
        let State { textures, renderer, black, .. } = &mut *self;
        let image = &textures[&display].image;
        let unit = Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
        for &bar in &bars[..count] {
            let target = Rect {
                left: bar.left as f32,
                top: bar.top as f32,
                right: bar.right as f32,
                bottom: bar.bottom as f32,
            };
            let result = renderer.draw(&**black as *const DecodedImage as usize, black, display, image, unit, target,
                clip(bar), None, BlendMode::Opaque, 0xffff_ffff, Sampling::SglFixedPoint);
            if let Err((stage, _)) = result {
                unimplemented(stage);
            }
        }
    }

    /// `sgl_DrawBitmapRect` / `sgl_StretchBitmapRect`: the render source drawn into the render destination per
    /// [`draw_choice`], clipped. Full-surface copies (the fast-forward map, full-screen backgrounds) ignore the clip
    /// test, and the fast-forward overlay maps destinations onto the wide map.
    #[allow(clippy::too_many_arguments)]
    fn draw_bitmap(&mut self, sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32, dw: i32, dh: i32,
        smooth_menu_text: bool) {
        let (source, target) = (self.render_source, self.render_destination);
        // Without a source or destination (an indexed destination is never selected) the original draws nothing,
        // and nothing in clipping modes other than 0 to 3.
        let (Some(src), Some(dst)) = (self.textures.get(&source), self.textures.get(&target)) else { return };
        if !(0..=3).contains(&self.clipping_mode) {
            return;
        }
        let ((source_width, source_height), (target_width, target_height)) =
            ((src.image.width, src.image.height), (dst.image.width, dst.image.height));
        let Some(mut d) = (Stretch { sx, sy, dx, dy, width, height, dw, dh }).cut_origin() else { return };
        let full_copy = d.sx == 0 && d.sy == 0 && d.width == d.dw && d.height == d.dh;
        if !self.fast_forward_overlay && !(full_copy && d.width >= 800) {
            let bounds = self.texture_bounds(target, target_width, target_height);
            let margin = clip_margin(self.is_screen(target), self.logical(), (target_width, target_height));
            let clipper_bounds =
                if matches!(self.clipping_mode, 2 | 3) { self.active_clipper_bounds() } else { PixelRect::default() };
            let (mode, clip_rect) = (self.clipping_mode, self.clip_rect());
            if outside_clip(mode, clip_rect, clipper_bounds, bounds, margin, d.dx, d.dy, d.dw, d.dh) {
                return;
            }
        }
        let screen_target = self.is_screen(target);
        let src = &self.textures[&source];
        // The name comparison comes last: almost every draw fails the integer conditions first.
        let full_map = full_copy
            && ((d.width, d.height) == (1280, 1024)
                || (d.width as u32, d.height as u32) == (source_width, source_height))
            && (source_width, source_height) == (target_width, target_height)
            && target_width > 1280
            && screen_target
            && is_fast_forward_map(src.name.to_bytes());
        if !full_map {
            let Some(cut) = d.cut_to(source_width, source_height) else { return };
            d = cut;
        }
        let indexed = src.image.format == ImageFormat::Indexed8;
        let choice = draw_choice(src.header[FLAGS], src.header[BLEND], indexed, src.keyed, self.constant_color,
            d.width != d.dw || d.height != d.dh, d.dw >= d.width && d.dh >= d.height, smooth_menu_text);
        let (keyed, key) = (src.keyed, src.key);
        if choice.blend == BlendMode::Opaque
            && !keyed
            && screen_target
            && (d.sx, d.sy, d.dx, d.dy) == (0, 0, 0, 0)
            && (d.width, d.height) == (d.dw, d.dh)
            && (d.width, d.height) == (self.logical_width, self.logical_height)
            && is_main_menu_background(src.name.to_bytes())
        {
            self.clear_display_border();
        }
        if full_map {
            self.fast_forward_overlay = true;
        } else if self.fast_forward_overlay && is_banner(self.textures[&source].name.to_bytes()) {
            self.fast_forward_overlay = false;
        }
        let target_transform = self.screen_transform(target, target_width, target_height);
        let mut clips = core::mem::take(&mut self.clips);
        if full_map {
            clips.clear();
            clips.push(PixelRect::new(0, 0, target_width as i32, target_height as i32));
        } else {
            // Logical destination bounds, widened for the rounding of mapped clips.
            let margin = clip_margin(screen_target, self.logical(), (target_width, target_height));
            let within = PixelRect::new(d.dx.saturating_sub(margin), d.dy.saturating_sub(margin),
                d.dx.saturating_add(d.dw).saturating_add(margin), d.dy.saturating_add(d.dh).saturating_add(margin));
            let within = (!self.fast_forward_overlay).then_some(within);
            self.cached_draw_clips(target, target_width, target_height, target_transform.as_ref(), within, &mut clips);
        }
        if clips.is_empty() {
            self.clips = clips;
            return;
        }
        let mut source_rect = if full_map {
            frect(0.0, 0.0, source_width as f32, source_height as f32)
        } else {
            frect(d.sx as f32, d.sy as f32, d.sx as f32 + d.width as f32, d.sy as f32 + d.height as f32)
        };
        if !full_map {
            if let Some(t) = self.screen_transform(source, source_width, source_height) {
                source_rect = t.map(source_rect);
            }
        }
        let destination = frect(d.dx as f32, d.dy as f32, d.dx as f32 + d.dw as f32, d.dy as f32 + d.dh as f32);
        let mut mapped = match (&target_transform, full_map) {
            (_, true) => frect(0.0, 0.0, target_width as f32, target_height as f32),
            (Some(t), false) => t.map(destination),
            (None, false) => destination,
        };
        if self.fast_forward_overlay && !full_map && target_transform.is_some() && !hook::refresh_map_layout() {
            let (dw, dh) = (d.dw as f32, d.dh as f32);
            let x = (d.dx as f32 + dw * 0.5) * target_width as f32 / 1280.0 - dw * 0.5;
            let y = (d.dy as f32 + dh * 0.5) * target_height as f32 / 1024.0 - dh * 0.5;
            mapped = frect(x, y, x + dw, y + dh);
        }
        let modulation = if choice.blend == BlendMode::Opaque { 0xffff_ffff } else { self.constant_color };
        let State { textures, renderer, .. } = &mut *self;
        if !lock_texture(renderer, textures.get_mut(&source).unwrap(), None, 1, false, Intent::GpuResource, false) {
            unimplemented("sgl_DrawBitmapRect source lock");
        }
        let (src, dst) = (&textures[&source], &textures[&target]);
        for &c in &clips {
            if misses(mapped, c) {
                continue;
            }
            let result = renderer.draw(source, &src.image, target, &dst.image, rect(source_rect), rect(mapped), clip(c),
                choice.key.then_some(key), choice.blend, modulation, choice.sampling);
            if let Err((stage, error)) = result {
                unimplemented(&format!(
                    "sgl_DrawBitmapRect {stage} hr=0x{:08x} src={:.2},{:.2}-{:.2},{:.2} dst={:.2},{:.2}-{:.2},{:.2}",
                    error.hresult() as u32, source_rect.left, source_rect.top, source_rect.right, source_rect.bottom,
                    mapped.left, mapped.top, mapped.right, mapped.bottom
                ));
            }
        }
        unlock_texture(renderer, textures.get_mut(&source).unwrap());
        self.clips = clips;
    }

    /// `sgl_Blt`: an opaque copy of the source onto the destination, unclipped (the flags make no difference); an
    /// indexed source is copied through its palette. A copy onto the same surface reads a GPU snapshot.
    fn blit_bitmap(&mut self, sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32) {
        let (source, target) = (self.render_source, self.render_destination);
        let (Some(src), Some(dst)) = (self.textures.get(&source), self.textures.get(&target)) else { return };
        if dst.image.format == ImageFormat::Indexed8 {
            return;
        }
        let ((sw, sh), (tw, th)) = ((src.image.width, src.image.height), (dst.image.width, dst.image.height));
        let (lw, lh) = self.logical();
        let size = |handle: usize, w: u32, h: u32| {
            let (w, h) = if self.is_screen(handle) { (lw, lh) } else { (w, h) };
            (i64::from(w), i64::from(h))
        };
        let (source_size, target_size) = (size(source, sw, sh), size(target, tw, th));
        let Some(a) = blit_area(sx, sy, dx, dy, width, height, source_size, target_size) else { return };
        if source == target && a.sx == a.dx && a.sy == a.dy {
            return;
        }
        let mut source_rect = frect((a.sx + a.left) as f32, (a.sy + a.top) as f32, (a.sx + a.right) as f32,
            (a.sy + a.bottom) as f32);
        let mut target_rect = frect((a.dx + a.left) as f32, (a.dy + a.top) as f32, (a.dx + a.right) as f32,
            (a.dy + a.bottom) as f32);
        if let Some(t) = self.screen_transform(source, sw, sh) {
            source_rect = t.map(source_rect);
        }
        if let Some(t) = self.screen_transform(target, tw, th) {
            target_rect = t.map(target_rect);
        }
        let bounds = Clip { left: 0, top: 0, right: tw as i32, bottom: th as i32 };
        let State { textures, renderer, .. } = &mut *self;
        if !lock_texture(renderer, textures.get_mut(&source).unwrap(), None, 1, false, Intent::GpuResource, false) {
            unimplemented("sgl_Blt source lock");
        }
        let self_copy = source == target;
        let result = if self_copy {
            renderer.copy_within(target, &textures[&target].image, rect(source_rect), rect(target_rect), bounds)
        } else {
            renderer.draw(source, &textures[&source].image, target, &textures[&target].image, rect(source_rect),
                rect(target_rect), bounds, None, BlendMode::Opaque, 0xffff_ffff, Sampling::SglFixedPoint)
        };
        unlock_texture(renderer, textures.get_mut(&source).unwrap());
        if let Err((stage, error)) = result {
            unimplemented(&format!(
                "sgl_Blt{} D3D11: {stage} failed (HRESULT 0x{:08X})",
                if self_copy { " self-copy" } else { "" },
                error.hresult() as u32
            ));
        }
    }
}

/// Flag 1 clears the whole destination, ignoring the clip and the blend mode; the other flags do nothing. As measured
/// against the original, an opaque colour replaces the pixels and any other colour is blended by its alpha.
pub extern "C" fn sgl_ClearBuffer(flags: u32, color: u32, _z: f32) {
    lock().clear(flags, color);
}

pub extern "C" fn sgl_FillSolidRect(x: i32, y: i32, width: i32, height: i32) {
    lock().fill_solid_rect(x, y, width, height, None);
}

/// The original calls the render destination's line method: the line between the rounded end points, both included,
/// in the constant colour, clipped ([`line_runs`]). Patrician III draws its diagonal map lines (routes) with it;
/// horizontal and vertical ones go to `sgl_FillSolidRect` directly.
pub extern "C" fn sgl_DrawLine(x1: f32, y1: f32, x2: f32, y2: f32) {
    let mut state = lock();
    let target = state.render_destination;
    let Some((width, height)) = state.textures.get(&target).map(|t| (t.image.width, t.image.height)) else { return };
    let mut clips = Vec::new();
    state.logical_draw_clips(target, width, height, &mut clips);
    line_runs(x1, y1, x2, y2, &clips, |x, y, w, h, c| state.fill_solid_rect(x, y, w, h, Some(c)));
}

pub extern "C" fn sgl_DrawBitmapRect(sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32) {
    lock().draw_bitmap(sx, sy, dx, dy, width, height, width, height, false);
}

#[allow(clippy::too_many_arguments)]
pub extern "C" fn sgl_StretchBitmapRect(sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32, dw: i32, dh: i32) {
    lock().draw_bitmap(sx, sy, dx, dy, width, height, dw, dh, false);
}

/// The indexed render source drawn through the indexed `mask` (alpha) in the constant colour. The original resolves 0
/// and the negative handles to a screen surface, which never matches the indexed source, and draws nothing: the city
/// fog draws with mask 0 when its sprite has no fog map.
pub extern "C" fn sgl_DrawBitmapRectWithAlphaMask(mask: u32, mut sx: i32, mut sy: i32, mut dx: i32, mut dy: i32,
    mut width: i32, mut height: i32) -> i32 {
    if mask as i32 <= 0 {
        return 1;
    }
    let mut state = lock();
    let (source, target, mask) = (state.render_source, state.render_destination, mask as usize);
    if !state.textures.contains_key(&source) || !state.textures.contains_key(&target) {
        return 1;
    }
    if !state.textures.contains_key(&mask) {
        unimplemented("sgl_DrawBitmapRectWithAlphaMask mask handle");
    }
    if mask == target {
        unimplemented("sgl_DrawBitmapRectWithAlphaMask mask aliases destination");
    }
    if !(0..=3).contains(&state.clipping_mode) || width <= 0 || height <= 0 {
        return 1;
    }
    if sx < 0 {
        if -i64::from(sx) >= i64::from(width) {
            return 1;
        }
        (width, dx, sx) = (width + sx, dx - sx, 0);
    }
    if sy < 0 {
        if -i64::from(sy) >= i64::from(height) {
            return 1;
        }
        (height, dy, sy) = (height + sy, dy - sy, 0);
    }
    let textures = &state.textures;
    let (src, alpha, dst) = (&textures[&source].image, &textures[&mask].image, &textures[&target].image);
    if src.format != ImageFormat::Indexed8
        || alpha.format != ImageFormat::Indexed8
        || (src.width, src.height, src.pitch) != (alpha.width, alpha.height, alpha.pitch)
        || dst.format == ImageFormat::Indexed8
    {
        unimplemented(&format!(
            "sgl_DrawBitmapRectWithAlphaMask texture contract: src={:?} {}x{} p{} pal{}; mask={:?} {}x{} p{} pal{}; \
             dst={:?}; rect={sx},{sy} {width}x{height}",
            src.format, src.width, src.height, src.pitch, src.palette.len(), alpha.format, alpha.width, alpha.height,
            alpha.pitch, alpha.palette.len(), dst.format
        ));
    }
    // As with sgl_DrawBitmapRect, only the part of the source rectangle inside the image is drawn.
    if sx as u32 >= src.width || sy as u32 >= src.height {
        return 1;
    }
    width = (width as u32).min(src.width - sx as u32) as i32;
    height = (height as u32).min(src.height - sy as u32) as i32;
    let ((sw, sh), (tw, th)) = ((src.width, src.height), (dst.width, dst.height));
    let target_transform = state.screen_transform(target, tw, th);
    let mut clips = core::mem::take(&mut state.clips);
    state.cached_draw_clips(target, tw, th, target_transform.as_ref(), None, &mut clips);
    if clips.is_empty() {
        state.clips = clips;
        return 1;
    }
    let mut source_rect = frect(sx as f32, sy as f32, sx as f32 + width as f32, sy as f32 + height as f32);
    if let Some(t) = state.screen_transform(source, sw, sh) {
        source_rect = t.map(source_rect);
    }
    let destination = frect(dx as f32, dy as f32, dx as f32 + width as f32, dy as f32 + height as f32);
    let mapped = target_transform.as_ref().map_or(destination, |t| t.map(destination));
    let color = state.constant_color;
    let State { textures, renderer, .. } = &mut *state;
    if !lock_texture(renderer, textures.get_mut(&source).unwrap(), None, 1, false, Intent::GpuResource, false) {
        unimplemented("sgl_DrawBitmapRectWithAlphaMask source lock");
    }
    let mask_is_source = mask == source;
    if !mask_is_source
        && !lock_texture(renderer, textures.get_mut(&mask).unwrap(), None, 1, false, Intent::GpuResource, false)
    {
        unimplemented("sgl_DrawBitmapRectWithAlphaMask mask lock");
    }
    let (src, alpha, dst) = (&textures[&source].image, &textures[&mask].image, &textures[&target].image);
    for &c in &clips {
        if misses(mapped, c) {
            continue;
        }
        if let Err((stage, error)) =
            renderer.draw_masked(source, src, mask, alpha, target, dst, rect(source_rect), rect(mapped), clip(c), color)
        {
            unimplemented(&format!(
                "sgl_DrawBitmapRectWithAlphaMask {stage} hr=0x{:08x} src={:.2},{:.2}-{:.2},{:.2} \
                 dst={:.2},{:.2}-{:.2},{:.2}",
                error.hresult() as u32, source_rect.left, source_rect.top, source_rect.right, source_rect.bottom,
                mapped.left, mapped.top, mapped.right, mapped.bottom
            ));
        }
    }
    if !mask_is_source {
        unlock_texture(renderer, textures.get_mut(&mask).unwrap());
    }
    unlock_texture(renderer, textures.get_mut(&source).unwrap());
    state.clips = clips;
    1
}

thread_local! {
    /// Clip regions of `sgl_DrawText`, kept between calls: the Hanse map draws about a thousand labels per frame
    /// under a large clipper.
    static TEXT_REGIONS: Cell<Vec<PixelRect>> = const { Cell::new(Vec::new()) };
}

/// Text in the active font at (`x`, `y`), aligned by the text mode (2 right, 3 centred). As measured against the
/// original, text uses the clipping mode as set: modes other than 1 to 3 (negative ones included) clip it to the
/// destination only. Each glyph is a bitmap draw with clipping mode 1 per clip region.
///
/// # Safety
/// `text`: NUL-terminated; the active font as for [`font_view`].
pub unsafe extern "C" fn sgl_DrawText(x: i32, y: i32, text: *const u8) {
    if *text == 0 {
        return;
    }
    let mut regions = TEXT_REGIONS.take();
    regions.clear();
    let (font, mode, old_clipping, old_clip) = {
        let state = lock();
        if matches!(state.requested_clipping_mode, 2 | 3) {
            regions.extend_from_slice(state.rectangles());
        }
        (state.font, state.text_mode, state.requested_clipping_mode, state.clip_rectangle)
    };
    if font != 0 {
        draw_text(x, y, CStr::from_ptr(text.cast()).to_bytes(), font_view(font), mode, old_clipping, old_clip,
            &mut regions);
    }
    TEXT_REGIONS.set(regions);
}

/// # Safety
/// `text` and `font` as for [`sgl_DrawText`].
#[allow(clippy::too_many_arguments)]
unsafe fn draw_text(mut x: i32, y: i32, text: &[u8], font: FontView, mode: i32, old_clipping: i32, old_clip: [i32; 4],
    regions: &mut Vec<PixelRect>) {
    let length = sgl_StrLen(text.as_ptr());
    if mode == 2 {
        x -= length;
    } else if mode == 3 {
        x -= length / 2;
    }
    let mut bounds = [x, y, x + length, y + font.glyph_height];
    if old_clipping == 1 || old_clipping == 3 {
        bounds = [bounds[0].max(old_clip[0]), bounds[1].max(old_clip[1]), bounds[2].min(old_clip[2]),
            bounds[3].min(old_clip[3])];
    }
    if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
        return;
    }
    if old_clipping != 2 && old_clipping != 3 {
        regions.push(PixelRect::new(bounds[0], bounds[1], bounds[2], bounds[3]));
    }
    if regions.is_empty() {
        return;
    }
    let previous = sgl_SetRenderSource(font.texture as *mut c_void);
    sgl_Set2dClippingMode(1);
    for region in regions.iter() {
        let clip = [bounds[0].max(region.left), bounds[1].max(region.top), bounds[2].min(region.right),
            bounds[3].min(region.bottom)];
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        sgl_SetClipRect_r(&clip);
        let mut position = x;
        for (i, &c) in text.iter().enumerate() {
            let glyph = font.map[c as usize] as usize;
            let next = font.map[text.get(i + 1).copied().unwrap_or(0) as usize] as usize;
            let width = font.widths[glyph];
            let advance = match font.kerning {
                Some(kerning) if next != 0 => kerning[glyph * font.glyph_count as usize + next],
                _ => width,
            };
            if width != 0 {
                let width = i32::from(width);
                let mut state = lock();
                let smooth = (state.logical_width, state.logical_height) == (800, 600)
                    && state.is_screen(state.render_destination);
                state.draw_bitmap(glyph as i32 * font.glyph_width, 0, position, y, width, font.glyph_height, width,
                    font.glyph_height, smooth);
            }
            position += i32::from(advance);
        }
    }
    sgl_SetClipRect_r(&old_clip);
    sgl_Set2dClippingMode(old_clipping);
    sgl_SetRenderSource(previous);
}

/// Text clipped to `rectangle` as well.
///
/// # Safety
/// `rectangle`: null or four readable values; `text`: null or as for [`sgl_DrawText`].
pub unsafe extern "C" fn sgl_DrawText_Rect(x: i32, y: i32, rectangle: *const [i32; 4], text: *const u8) {
    if text.is_null() || *text == 0 || rectangle.is_null() {
        return;
    }
    let previous_mode = sgl_Get2dClippingMode();
    let mut previous_clip = [0; 4];
    sgl_GetClipRect_r(&mut previous_clip);
    let mut clip = rectangle.read_unaligned();
    match previous_mode {
        1 | 3 => {
            clip = [clip[0].max(previous_clip[0]), clip[1].max(previous_clip[1]), clip[2].min(previous_clip[2]),
                clip[3].min(previous_clip[3])];
        }
        2 => {
            sgl_Set2dClippingMode(3);
        }
        _ => {
            sgl_Set2dClippingMode(1);
        }
    }
    sgl_SetClipRect_r(&clip);
    sgl_DrawText(x, y, text);
    sgl_SetClipRect_r(&previous_clip);
    sgl_Set2dClippingMode(previous_mode);
}

/// Returns 0 (no error): the game tests it when the city and sea maps scroll and redraws the whole view otherwise.
pub extern "C" fn sgl_Blt(sx: i32, sy: i32, dx: i32, dy: i32, width: i32, height: i32, _flags: u32) -> u32 {
    lock().blit_bitmap(sx, sy, dx, dy, width, height);
    0
}

/// `sgl_Blt` of every active clipper rectangle (cut by the clip rectangle in mode 3) onto the same position; the
/// flags go to the same copy, which ignores them.
pub extern "C" fn sgl_Blt_RC(_flags: u32) {
    let mut state = lock();
    let (source, target) = (state.render_source, state.render_destination);
    let (Some(src), Some(dst)) = (state.textures.get(&source), state.textures.get(&target)) else {
        unimplemented("sgl_Blt_RC state")
    };
    let source_bounds = state.texture_bounds(source, src.image.width, src.image.height);
    let target_bounds = state.texture_bounds(target, dst.image.width, dst.image.height);
    let copy_bounds = PixelRect::new(
        source_bounds.left.max(target_bounds.left),
        source_bounds.top.max(target_bounds.top),
        source_bounds.right.min(target_bounds.right),
        source_bounds.bottom.min(target_bounds.bottom),
    );
    let (mode, clip_bounds) = (state.clipping_mode, state.clip_rect());
    let rectangles = state.rectangles().to_vec();
    for r in rectangles {
        let r = if mode == 3 { intersection(r, clip_bounds) } else { Some(r) };
        if let Some(r) = r.and_then(|r| intersection(r, copy_bounds)) {
            state.blit_bitmap(r.left, r.top, r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
    }
}

