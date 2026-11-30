//! The 7 exports, the renderer's texture lock and the Win32 calls.
#![allow(clippy::missing_safety_doc)]

use crate::sks::{Clock, Step, Video, DRAWN, END, NOT_DRAWN};
use aimcodec::jpeg::{self, PixelOrder};
use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
    fn CreateFileA(
        name: *const u8,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn ReadFile(file: Handle, buffer: *mut u8, bytes: u32, read: *mut u32, overlapped: *mut c_void) -> i32;
    fn GetFileSize(file: Handle, high: *mut u32) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "winmm")]
extern "system" {
    fn timeGetTime() -> u32;
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 1;
const OPEN_EXISTING: u32 = 3;
const INVALID: Handle = usize::MAX as Handle;

/// `sgl_LockTexture` output of the renderer.
#[repr(C)]
struct LockOutput {
    pixels: *mut u8,
    palette: *mut c_void,
    width: u32,
    height: u32,
    pitch: u32,
}

type LockFn = unsafe extern "C" fn(texture: *mut c_void, output: *mut LockOutput, flags: i32) -> i32;
type UnlockFn = unsafe extern "C" fn(texture: *mut c_void);

/// `sgl_LockTexture` flag: write.
const LOCK_WRITE: i32 = 2;

static LOCK: AtomicUsize = AtomicUsize::new(0);
static UNLOCK: AtomicUsize = AtomicUsize::new(0);

/// Whole contents of a file named by an ANSI path (the original opens it with `mmioOpenA`, else `_open`).
fn read_file(name: *const u8) -> Option<Vec<u8>> {
    if name.is_null() {
        return None;
    }
    unsafe {
        let null = core::ptr::null_mut();
        let file = CreateFileA(name, GENERIC_READ, FILE_SHARE_READ, null, OPEN_EXISTING, 0, null);
        if file == INVALID {
            return None;
        }
        let size = GetFileSize(file, core::ptr::null_mut());
        let mut data = Vec::new();
        let mut ok = size != 0 && size != u32::MAX && data.try_reserve_exact(size as usize).is_ok();
        if ok {
            data.resize(size as usize, 0);
            let mut done = 0u32;
            while ok && done < size {
                let mut read = 0u32;
                ok = ReadFile(file, data.as_mut_ptr().add(done as usize), size - done, &mut read, core::ptr::null_mut())
                    != 0
                    && read != 0;
                done += read;
            }
        }
        CloseHandle(file);
        ok.then_some(data)
    }
}

/// The video handle of the exports.
struct Player {
    video: Video,
    clock: Clock,
    /// `timeBeginPeriod(1)` is in effect for this video.
    timer: bool,
}

unsafe fn player<'a>(handle: *mut c_void) -> Option<&'a mut Player> {
    (handle as *mut Player).as_mut()
}

/// Resolves the texture lock of the renderer module; 0 = ready, 1 = videos off.
#[export_name = "?SKDN_Init@@YAHPAUHINSTANCE__@@@Z"]
pub unsafe extern "C" fn skdn_init(renderer: Handle) -> i32 {
    LOCK.store(0, Ordering::Relaxed);
    UNLOCK.store(0, Ordering::Relaxed);
    if renderer.is_null() {
        return 1;
    }
    let lock = GetProcAddress(renderer, b"sgl_LockTexture\0".as_ptr()) as usize;
    let unlock = GetProcAddress(renderer, b"sgl_UnlockTexture\0".as_ptr()) as usize;
    if lock == 0 || unlock == 0 {
        return 1;
    }
    LOCK.store(lock, Ordering::Relaxed);
    UNLOCK.store(unlock, Ordering::Relaxed);
    0
}

#[export_name = "?SKDN_ShutDown@@YAXXZ"]
pub extern "C" fn skdn_shutdown() {
    LOCK.store(0, Ordering::Relaxed);
    UNLOCK.store(0, Ordering::Relaxed);
}

/// Opens a `.sks` file; null when it cannot be read or is not a video. The second argument is unused by the
/// original; the third (read-ahead milliseconds) only sized its frame ring.
#[export_name = "?SKDN_InitVideo@@YAPAXPADHH@Z"]
pub unsafe extern "C" fn skdn_initvideo(path: *const u8, _unused: i32, _buffer_ms: i32) -> *mut c_void {
    let Some(video) = read_file(path).and_then(Video::parse) else { return core::ptr::null_mut() };
    Box::into_raw(Box::new(Player { video, clock: Clock::IDLE, timer: false })) as *mut c_void
}

/// Starts (or restarts) playback at the first frame; 0 = started, 1 = no video.
#[export_name = "?SKDN_StartVideo@@YAHPAXHH@Z"]
pub unsafe extern "C" fn skdn_startvideo(handle: *mut c_void, flags: i32, _unused: i32) -> i32 {
    let Some(p) = player(handle) else { return 1 };
    if !p.timer {
        timeBeginPeriod(1);
        p.timer = true;
    }
    p.clock = Clock::start(flags as u32, timeGetTime());
    0
}

/// Draws the frame due now into `texture`: 0 = drawn, 50 = same frame as before, 100 = the last frame of the video
/// is due (the game then closes it), 1 = nothing drawn.
#[export_name = "?SKDN_RenderVideoFrame@@YAHPAX0@Z"]
pub unsafe extern "C" fn skdn_rendervideoframe(handle: *mut c_void, texture: *mut c_void) -> i32 {
    let Some(p) = player(handle) else { return NOT_DRAWN };
    let video = &p.video;
    let (index, last) = match p.clock.step(timeGetTime(), video.frame_ms, video.frames()) {
        Step::Done(result) => return result,
        Step::Draw { index, last } => (index, last),
    };
    let done = if last { END } else { DRAWN };
    let Some(frame) = video.frame(index) else { return NOT_DRAWN };
    let (lock, unlock) = (LOCK.load(Ordering::Relaxed), UNLOCK.load(Ordering::Relaxed));
    if lock == 0 || unlock == 0 {
        return NOT_DRAWN;
    }
    let lock = core::mem::transmute::<usize, LockFn>(lock);
    let unlock = core::mem::transmute::<usize, UnlockFn>(unlock);
    let null = core::ptr::null_mut();
    let mut out = LockOutput { pixels: null as *mut u8, palette: null, width: 0, height: 0, pitch: 0 };
    if lock(texture, &mut out, LOCK_WRITE) == 0 {
        // As the original: a texture that cannot be locked counts as drawn.
        return done;
    }
    let (w, h, pitch) = (out.width as usize, out.height as usize, out.pitch as usize);
    let ok = !out.pixels.is_null() && w != 0 && h != 0 && pitch >= w * 4 && {
        let pixels = core::slice::from_raw_parts_mut(out.pixels, pitch * (h - 1) + w * 4);
        jpeg::decode_to(frame, pixels, pitch, w, h, PixelOrder::Rgba).is_ok()
    };
    unlock(texture);
    if ok {
        done
    } else {
        NOT_DRAWN
    }
}

/// Header dwords 0..7 (`SK10`, width, height, fps, frames, 3 reserved), start flags, frame shown last, frames
/// skipped; 0 = filled, 1 = no video.
#[export_name = "?SKDN_GetVideoInfos@@YAHPAXPAUSKDN_Info@@@Z"]
pub unsafe extern "C" fn skdn_getvideoinfos(handle: *mut c_void, info: *mut u32) -> i32 {
    let Some(p) = player(handle) else { return 1 };
    if info.is_null() {
        return 1;
    }
    let c = p.clock;
    let values = p.video.header.iter().copied().chain([c.flags, c.shown as u32, c.dropped as u32]);
    for (i, v) in values.enumerate() {
        *info.add(i) = v;
    }
    0
}

#[export_name = "?SKDN_CloseVideo@@YAXPAX@Z"]
pub unsafe extern "C" fn skdn_closevideo(handle: *mut c_void) {
    if handle.is_null() {
        return;
    }
    let p = Box::from_raw(handle as *mut Player);
    if p.timer {
        timeEndPeriod(1);
    }
}
