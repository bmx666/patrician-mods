//! TEMPORARY test hack (cargo feature `test-play`, never in a release): when the game loads `VTO.dll`, a thread
//! opens a topmost window and plays every `Videos\*.sks` of the game folder in name order, at 2x size, with the
//! same parser, clock, JPEG decoder and byte order (RGBA) as the exports. The game starts at the same time.
//! Keys: Esc = next video, closing the window = stop. Results per file: `vto-test.log` in the game folder.

use crate::sks::{Clock, Step, Video};
use aimcodec::jpeg::{self, PixelOrder};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

type Handle = *mut c_void;

#[repr(C)]
struct WndClassA {
    style: u32,
    wnd_proc: unsafe extern "system" fn(Handle, u32, usize, isize) -> isize,
    cls_extra: i32,
    wnd_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u8,
    class_name: *const u8,
}

#[repr(C)]
struct Msg {
    hwnd: Handle,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_ppm: i32,
    y_ppm: i32,
    clr_used: u32,
    clr_important: u32,
    colors: [u32; 1],
}

#[link(name = "kernel32")]
extern "system" {
    fn DisableThreadLibraryCalls(module: Handle) -> i32;
    fn GetModuleHandleA(name: *const u8) -> Handle;
    fn GetModuleFileNameA(module: Handle, name: *mut u8, size: u32) -> u32;
    fn Sleep(ms: u32);
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassA(class: *const WndClassA) -> u16;
    fn CreateWindowExA(
        ex_style: u32,
        class: *const u8,
        title: *const u8,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: *mut c_void,
    ) -> Handle;
    fn DefWindowProcA(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn DestroyWindow(hwnd: Handle) -> i32;
    fn PeekMessageA(msg: *mut Msg, hwnd: Handle, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageA(msg: *const Msg) -> isize;
    fn GetDC(hwnd: Handle) -> Handle;
    fn ReleaseDC(hwnd: Handle, dc: Handle) -> i32;
    fn AdjustWindowRect(rect: *mut Rect, style: u32, menu: i32) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn SetWindowTextA(hwnd: Handle, text: *const u8) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(
        dc: Handle,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        bits: *const c_void,
        info: *const BitmapInfo,
        usage: u32,
        rop: u32,
    ) -> i32;
    fn GetStockObject(index: i32) -> Handle;
}

#[link(name = "winmm")]
extern "system" {
    fn timeGetTime() -> u32;
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

const WS_CAPTION_SYSMENU_VISIBLE: u32 = 0x00C0_0000 | 0x0008_0000 | 0x1000_0000;
const WS_EX_TOPMOST: u32 = 8;
const WM_CLOSE: u32 = 0x10;
const WM_KEYDOWN: u32 = 0x100;
const VK_ESCAPE: usize = 0x1b;
const SRCCOPY: u32 = 0x00CC_0020;
const SCALE: i32 = 2;

static SKIP: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

#[no_mangle]
pub extern "system" fn DllMain(module: Handle, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == 1 {
        unsafe { DisableThreadLibraryCalls(module) };
        // Starts running once the loader lock is released.
        std::thread::spawn(|| unsafe { play_all() });
    }
    1
}

unsafe extern "system" fn wnd_proc(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_KEYDOWN if wparam == VK_ESCAPE => {
            SKIP.store(true, Ordering::Relaxed);
            0
        }
        WM_CLOSE => {
            STOP.store(true, Ordering::Relaxed);
            0
        }
        _ => DefWindowProcA(hwnd, msg, wparam, lparam),
    }
}

fn game_dir() -> PathBuf {
    let mut buf = [0u8; 520];
    let n = unsafe { GetModuleFileNameA(core::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let exe = PathBuf::from(String::from_utf8_lossy(&buf[..n]).into_owned());
    exe.parent().map(Path::to_path_buf).unwrap_or_default()
}

fn pump() {
    unsafe {
        let mut msg: Msg = core::mem::zeroed();
        while PeekMessageA(&mut msg, core::ptr::null_mut(), 0, 0, 1) != 0 {
            TranslateMessage(&msg);
            DispatchMessageA(&msg);
        }
    }
}

unsafe fn play_all() {
    let dir = game_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("Videos"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sks")));
    files.sort();
    let mut log = format!("vto test-play: {} files in {}\r\n", files.len(), dir.join("Videos").display());

    let null = core::ptr::null_mut();
    let instance = GetModuleHandleA(core::ptr::null());
    let class = b"vto_test_play\0";
    let wc = WndClassA {
        style: 0,
        wnd_proc,
        cls_extra: 0,
        wnd_extra: 0,
        instance,
        icon: null,
        cursor: null,
        background: GetStockObject(4),
        menu_name: core::ptr::null(),
        class_name: class.as_ptr(),
    };
    RegisterClassA(&wc);
    let mut r = Rect { left: 0, top: 0, right: 400 * SCALE, bottom: 300 * SCALE };
    AdjustWindowRect(&mut r, WS_CAPTION_SYSMENU_VISIBLE, 0);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (x, y) = ((GetSystemMetrics(0) - w) / 2, (GetSystemMetrics(1) - h) / 2);
    let title = b"VTO test\0";
    let hwnd = CreateWindowExA(
        WS_EX_TOPMOST,
        class.as_ptr(),
        title.as_ptr(),
        WS_CAPTION_SYSMENU_VISIBLE,
        x,
        y,
        w,
        h,
        null,
        null,
        instance,
        null,
    );
    if hwnd.is_null() {
        log.push_str("CreateWindowExA failed\r\n");
        let _ = std::fs::write(dir.join("vto-test.log"), log);
        return;
    }
    timeBeginPeriod(1);
    for (n, path) in files.iter().enumerate() {
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        SKIP.store(false, Ordering::Relaxed);
        let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let caption = format!("VTO test {}/{}: {}  (Esc = next)\0", n + 1, files.len(), name);
        SetWindowTextA(hwnd, caption.as_ptr());
        let Some(video) = std::fs::read(path).ok().and_then(Video::parse) else {
            let _ = write!(log, "{name}: NOT A VIDEO\r\n");
            continue;
        };
        let (vw, vh) = (video.width() as usize, video.height() as usize);
        let mut pixels = vec![0u8; vw * vh * 4];
        let info = BitmapInfo {
            size: 40,
            width: vw as i32,
            height: -(vh as i32),
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 0,
            x_ppm: 0,
            y_ppm: 0,
            clr_used: 0,
            clr_important: 0,
            colors: [0],
        };
        let (mut drawn, mut errors) = (0u32, 0u32);
        let started = timeGetTime();
        let mut clock = Clock::start(0, started);
        let outcome = loop {
            pump();
            if STOP.load(Ordering::Relaxed) {
                break "stopped";
            }
            if SKIP.load(Ordering::Relaxed) {
                break "skipped";
            }
            match clock.step(timeGetTime(), video.frame_ms, video.frames()) {
                Step::Done(crate::sks::END) => break "end",
                Step::Done(_) => {}
                Step::Draw { index, last } => {
                    let ok = video
                        .frame(index)
                        // Same byte order as the game texture (`ffi.rs`): the frames are stored with red and blue
                        // swapped, so RGBA bytes read as BGRA by GDI show the right colours.
                        .is_some_and(|f| jpeg::decode_to(f, &mut pixels, vw * 4, vw, vh, PixelOrder::Rgba).is_ok());
                    if ok {
                        drawn += 1;
                        let dc = GetDC(hwnd);
                        let (dw, dh) = (vw as i32 * SCALE, vh as i32 * SCALE);
                        let bits = pixels.as_ptr() as *const c_void;
                        StretchDIBits(dc, 0, 0, dw, dh, 0, 0, vw as i32, vh as i32, bits, &info, 0, SRCCOPY);
                        ReleaseDC(hwnd, dc);
                    } else {
                        errors += 1;
                    }
                    if last {
                        // The clock returns END on the next step; hold the last frame for one frame time.
                        Sleep(video.frame_ms);
                    }
                }
            }
            Sleep(2);
        };
        let ms = timeGetTime().wrapping_sub(started);
        let _ = write!(
            log,
            "{name}: {}x{} {} fps {} frames, drawn {drawn}, dropped {}, decode errors {errors}, {ms} ms (expected {}), {outcome}\r\n",
            vw,
            vh,
            video.header[3],
            video.frames(),
            clock.dropped,
            video.frames() * video.frame_ms,
        );
    }
    timeEndPeriod(1);
    DestroyWindow(hwnd);
    let _ = std::fs::write(dir.join("vto-test.log"), log);
}
