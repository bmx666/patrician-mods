//! Windows side of presentation (spec/ddraw.md §4): the swap chain of the game window, windowed / borderless placement,
//! the window subclass that keeps the placement against the game's own window changes, and the FPS overlay texture.

use super::*;
use crate::compositor::gpu::Compositor;
use crate::compositor::{BlendMode, Clip, Draw, Inputs, Sampling};
use crate::config::{self, DisplayMode, DisplaySize};
use crate::d3d::{
    Context, Device, RenderTargetView, ShaderResourceView, SwapChain, SwapChainDesc, Texture2D, Texture2DDesc,
    BIND_SHADER_RESOURCE, FORMAT_B8G8R8A8_UNORM, SWAP_EFFECT_DISCARD, USAGE_DEFAULT, USAGE_RENDER_TARGET_OUTPUT,
};
use crate::error::Error;
use crate::screen::{self, ScreenTransform};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr::null_mut;
use std::path::Path;

type HWND = *mut c_void;
type SubclassProc = unsafe extern "system" fn(HWND, u32, usize, isize, usize, usize) -> isize;

#[repr(C)]
#[allow(dead_code)] // Win32 layout
struct MonitorInfo {
    size: u32,
    monitor: Clip,
    work: Clip,
    flags: u32,
}

#[repr(C)]
#[allow(dead_code)] // Win32 layout
struct WindowPos {
    window: HWND,
    insert_after: HWND,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
    flags: u32,
}

#[repr(C)]
#[allow(dead_code)] // Win32 layout
struct StyleStruct {
    old: u32,
    new: u32,
}

#[repr(C)]
#[allow(dead_code)] // Win32 layout
struct MinMaxInfo {
    reserved: [i32; 2],
    max_size: [i32; 2],
    max_position: [i32; 2],
    min_track_size: [i32; 2],
    max_track_size: [i32; 2],
}

#[link(name = "user32")]
extern "system" {
    fn IsWindow(window: HWND) -> i32;
    fn IsIconic(window: HWND) -> i32;
    fn IsZoomed(window: HWND) -> i32;
    fn GetWindowLongW(window: HWND, index: i32) -> i32;
    fn SetWindowLongW(window: HWND, index: i32, value: i32) -> i32;
    fn GetWindowRect(window: HWND, rect: *mut Clip) -> i32;
    fn GetClientRect(window: HWND, rect: *mut Clip) -> i32;
    fn SetWindowPos(window: HWND, after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn MonitorFromWindow(window: HWND, flags: u32) -> *mut c_void;
    fn GetMonitorInfoW(monitor: *mut c_void, info: *mut c_void) -> i32;
    fn AdjustWindowRectEx(rect: *mut Clip, style: u32, menu: i32, extended_style: u32) -> i32;
    fn GetMenu(window: HWND) -> *mut c_void;
    fn ShowCursor(show: i32) -> i32;
    fn SetCapture(window: HWND) -> HWND;
    fn GetCapture() -> HWND;
    fn ReleaseCapture() -> i32;
}

#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(window: HWND, proc: SubclassProc, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(window: HWND, proc: SubclassProc, id: usize) -> i32;
    fn DefSubclassProc(window: HWND, message: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
    fn SetLastError(code: u32);
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
}

const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOPMOST: u32 = 0x8;
const HWND_NOTOPMOST: HWND = -2isize as HWND;
const SWP_NOSIZE: u32 = 0x1;
const SWP_NOMOVE: u32 = 0x2;
const SWP_NOZORDER: u32 = 0x4;
const SWP_NOACTIVATE: u32 = 0x10;
const SWP_FRAMECHANGED: u32 = 0x20;
const SWP_NOOWNERZORDER: u32 = 0x200;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
/// `E_UNEXPECTED`.
const UNEXPECTED: Error = Error::Hresult(0x8000_ffff_u32 as i32);

const WM_ACTIVATEAPP: u32 = 0x1c;
const WM_SETCURSOR: u32 = 0x20;
const WM_GETMINMAXINFO: u32 = 0x24;
const WM_WINDOWPOSCHANGING: u32 = 0x46;
const WM_WINDOWPOSCHANGED: u32 = 0x47;
const WM_STYLECHANGING: u32 = 0x7c;
const WM_LBUTTONDOWN: u32 = 0x201;
const WM_LBUTTONUP: u32 = 0x202;
const WM_LBUTTONDBLCLK: u32 = 0x203;
const WM_RBUTTONDOWN: u32 = 0x204;
const WM_RBUTTONUP: u32 = 0x205;
const WM_RBUTTONDBLCLK: u32 = 0x206;
const WM_MBUTTONDOWN: u32 = 0x207;
const WM_MBUTTONUP: u32 = 0x208;
const WM_MBUTTONDBLCLK: u32 = 0x209;
const WM_XBUTTONDOWN: u32 = 0x20b;
const WM_XBUTTONUP: u32 = 0x20c;
const WM_XBUTTONDBLCLK: u32 = 0x20d;
/// `MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2`.
const MOUSE_BUTTONS: usize = 0x1 | 0x2 | 0x10 | 0x20 | 0x40;
const HTCLIENT: isize = 1;

/// `HRESULT_FROM_WIN32(GetLastError())`; [`Error::Fail`] when no error is set.
fn last_error() -> Error {
    // SAFETY: plain call.
    match unsafe { GetLastError() } {
        0 => Error::Fail,
        code => Error::Win32(code),
    }
}

/// `GetWindowLongW`; a zero value with an error set is a failure.
fn window_long(window: HWND, index: i32) -> Result<u32, Error> {
    // SAFETY: plain calls.
    unsafe {
        SetLastError(0);
        let value = GetWindowLongW(window, index);
        match GetLastError() {
            code if value == 0 && code != 0 => Err(Error::Win32(code)),
            _ => Ok(value as u32),
        }
    }
}

/// `SetWindowLongW`; a zero previous value with an error set is a failure.
fn set_window_long(window: HWND, index: i32, value: u32) -> Result<(), Error> {
    // SAFETY: plain calls.
    unsafe {
        SetLastError(0);
        let previous = SetWindowLongW(window, index, value as i32);
        match GetLastError() {
            code if previous == 0 && code != 0 => Err(Error::Win32(code)),
            _ => Ok(()),
        }
    }
}

fn window_rect(window: HWND) -> Result<Clip, Error> {
    let mut rect = Clip::default();
    // SAFETY: writes one RECT.
    if unsafe { GetWindowRect(window, &mut rect) } == 0 {
        return Err(last_error());
    }
    Ok(rect)
}

/// Client width and height.
fn client_size(window: HWND) -> Result<(i32, i32), Error> {
    let mut rect = Clip::default();
    // SAFETY: writes one RECT.
    if unsafe { GetClientRect(window, &mut rect) } == 0 {
        return Err(last_error());
    }
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

fn set_window_pos(window: HWND, after: HWND, rect: Clip, flags: u32) -> bool {
    // SAFETY: plain call.
    unsafe { SetWindowPos(window, after, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, flags) != 0 }
}

const PLACE_FLAGS: u32 = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED;

fn restore_window(window: HWND, style: u32, extended_style: u32, rect: Clip) {
    let _ = set_window_long(window, GWL_STYLE, style);
    let _ = set_window_long(window, GWL_EXSTYLE, extended_style);
    set_window_pos(window, null_mut(), rect, PLACE_FLAGS);
}

fn monitor_info(window: HWND) -> Result<MonitorInfo, Error> {
    // SAFETY: plain calls; `info` is sized for MONITORINFO.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            return Err(Error::Fail);
        }
        let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, monitor: Clip::default(), work: Clip::default(), flags: 0 };
        if GetMonitorInfoW(monitor, (&mut info as *mut MonitorInfo).cast()) == 0 {
            return Err(last_error());
        }
        Ok(info)
    }
}

/// Width and height the frame of `style` adds to a client area.
fn window_frame_size(window: HWND, style: u32, extended_style: u32) -> Result<(i32, i32), Error> {
    let mut rect = Clip::default();
    // SAFETY: plain calls; writes one RECT.
    if unsafe { AdjustWindowRectEx(&mut rect, style, i32::from(!GetMenu(window).is_null()), extended_style) } == 0 {
        return Err(last_error());
    }
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

/// Makes the window a borderless popup covering its monitor; returns the monitor rectangle.
fn size_window_to_monitor(window: HWND) -> Result<Clip, Error> {
    let info = monitor_info(window)?;
    let previous_rect = window_rect(window)?;
    let previous_style = window_long(window, GWL_STYLE)?;
    if previous_style & WS_CHILD != 0 {
        return Err(Error::InvalidArg);
    }
    set_window_long(window, GWL_STYLE, borderless_style(previous_style))?;
    let rollback = || {
        let _ = set_window_long(window, GWL_STYLE, previous_style);
        set_window_pos(window, null_mut(), previous_rect, PLACE_FLAGS);
    };
    let monitor = info.monitor;
    if !set_window_pos(window, null_mut(), monitor, PLACE_FLAGS) {
        let error = last_error();
        rollback();
        return Err(error);
    }
    let size = (monitor.right - monitor.left, monitor.bottom - monitor.top);
    match client_size(window) {
        Ok(client) if client == size => Ok(monitor),
        result => {
            rollback();
            Err(result.err().unwrap_or(Error::Fail))
        }
    }
}

/// Gives the window a normal resizable frame whose client shows the render size, or the largest aspect-correct size
/// that fits the monitor work area. `keep_position` keeps the top-left corner (clamped into the work area); otherwise
/// the window is centred.
fn place_windowed_window(window: HWND, render_width: u32, render_height: u32, keep_position: bool) -> Result<(), Error> {
    if render_width > i32::MAX as u32 || render_height > i32::MAX as u32 {
        return Err(Error::InvalidArg);
    }
    let original_style = window_long(window, GWL_STYLE)?;
    let extended_style = window_long(window, GWL_EXSTYLE)?;
    if original_style & WS_CHILD != 0 {
        return Err(Error::InvalidArg);
    }
    let prior = window_rect(window)?;
    let style = windowed_style(original_style & !(WS_MAXIMIZE | WS_MINIMIZE));
    let frame = window_frame_size(window, style, extended_style)?;
    let work = monitor_info(window)?.work;
    let (work_width, work_height) = (work.right - work.left, work.bottom - work.top);
    let client = fit_windowed_client(render_width, render_height, work_width - frame.0, work_height - frame.1)
        .ok_or(Error::Win32(ERROR_INSUFFICIENT_BUFFER))?;
    let size = (client.0 + frame.0, client.1 + frame.1);
    let (left, top) = windowed_position((work.left, work.top, work.right, work.bottom), size,
        keep_position.then_some((prior.left, prior.top)));
    let rollback = || restore_window(window, original_style, extended_style, prior);
    if style != original_style {
        set_window_long(window, GWL_STYLE, style)?;
    }
    let placed = Clip { left, top, right: left + size.0, bottom: top + size.1 };
    if !set_window_pos(window, HWND_NOTOPMOST, placed, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED) {
        let error = last_error();
        rollback();
        return Err(error);
    }
    match client_size(window) {
        Ok(actual) if actual == client => Ok(()),
        result => {
            rollback();
            Err(result.err().unwrap_or(Error::Fail))
        }
    }
}

/// State the window subclass reads. Lives at a fixed address (boxed) for the subclass's reference data.
struct WindowHook {
    window: HWND,
    mode: DisplayMode,
    /// The monitor rectangle of borderless mode.
    output_rect: Clip,
    /// Cleared when presentation closes; a subclass that could not be removed then passes everything on.
    active: Cell<bool>,
    /// Presentation itself moves or styles the window; the subclass passes everything on.
    change_in_progress: Cell<bool>,
    /// `ShowCursor(TRUE)` calls made over the frame and caption, undone over the client area.
    revealed_cursors: Cell<u32>,
}

fn hide_revealed_cursor(hook: &WindowHook) {
    for _ in 0..hook.revealed_cursors.replace(0) {
        // SAFETY: plain call.
        unsafe { ShowCursor(0) };
    }
}

unsafe extern "system" fn window_subclass_proc(window: HWND, message: u32, wparam: usize, lparam: isize, _id: usize,
    data: usize) -> isize {
    let hook = data as *const WindowHook;
    if hook.is_null() || !(*hook).active.get() || (*hook).window != window || (*hook).change_in_progress.get() {
        return DefSubclassProc(window, message, wparam, lparam);
    }
    let hook = &*hook;
    // Both modes: the game requests HWND_TOPMOST with its fullscreen placement; the window stays a normal window that
    // others can cover.
    if message == WM_WINDOWPOSCHANGED && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0 {
        hook.change_in_progress.set(true);
        SetWindowPos(window, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        hook.change_in_progress.set(false);
    }
    match hook.mode {
        DisplayMode::Windowed => match message {
            // The game strips the caption and frame on every mode change.
            WM_STYLECHANGING if wparam == GWL_STYLE as usize && lparam != 0 => {
                let style = &mut *(lparam as *mut StyleStruct);
                style.new = windowed_style(style.new);
            }
            WM_GETMINMAXINFO if lparam != 0 => {
                let style = GetWindowLongW(window, GWL_STYLE) as u32;
                let extended_style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
                if let Ok(frame) = window_frame_size(window, style, extended_style) {
                    let limits = &mut *(lparam as *mut MinMaxInfo);
                    limits.min_track_size = [MINIMUM_WINDOWED_CLIENT.0 + frame.0, MINIMUM_WINDOWED_CLIENT.1 + frame.1];
                }
            }
            // The game hides the system cursor and draws its own; show it over the frame and caption.
            WM_SETCURSOR => {
                if lparam & 0xffff == HTCLIENT {
                    hide_revealed_cursor(hook);
                } else if hook.revealed_cursors.get() == 0 {
                    loop {
                        hook.revealed_cursors.set(hook.revealed_cursors.get() + 1);
                        if ShowCursor(1) >= 0 {
                            break;
                        }
                    }
                }
            }
            // Capture only while a button is held, so drags may leave the client and the frame stays usable.
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK
            | WM_MBUTTONDBLCLK | WM_XBUTTONDBLCLK => {
                SetCapture(window);
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                if wparam & MOUSE_BUTTONS == 0 && GetCapture() == window {
                    ReleaseCapture();
                }
            }
            _ => {}
        },
        DisplayMode::Borderless => match message {
            // The game keeps its own capture while it is the foreground window (its menu lists need it); another
            // application taking the foreground gets the mouse back.
            WM_ACTIVATEAPP if wparam == 0 => {
                if GetCapture() == window {
                    ReleaseCapture();
                }
            }
            WM_WINDOWPOSCHANGING if lparam != 0 => {
                let position = &mut *(lparam as *mut WindowPos);
                let rect = hook.output_rect;
                if position.flags & SWP_NOMOVE == 0 {
                    position.x = rect.left;
                    position.y = rect.top;
                }
                if position.flags & SWP_NOSIZE == 0 {
                    position.cx = rect.right - rect.left;
                    position.cy = rect.bottom - rect.top;
                }
            }
            _ => {}
        },
    }
    DefSubclassProc(window, message, wparam, lparam)
}

/// The subclassed game window and its state before presentation changed it. Dropping it removes the subclass and,
/// in windowed mode, restores style, extended style and placement.
struct Window {
    hook: *mut WindowHook,
    original_style: u32,
    original_extended_style: u32,
    original_rect: Clip,
}

impl Window {
    fn hook(&self) -> &WindowHook {
        // SAFETY: the hook lives until this window is dropped.
        unsafe { &*self.hook }
    }

    fn handle(&self) -> HWND {
        self.hook().window
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let hook = self.hook();
        hook.active.set(false);
        let window = hook.window;
        // SAFETY: plain calls; the hook is freed only when no subclass refers to it any more.
        unsafe {
            let alive = IsWindow(window) != 0;
            let removed = !alive || RemoveWindowSubclass(window, window_subclass_proc, self.hook as usize) != 0;
            if alive && hook.mode == DisplayMode::Windowed {
                restore_window(window, self.original_style, self.original_extended_style, self.original_rect);
            }
            hide_revealed_cursor(hook);
            if removed {
                drop(Box::from_raw(self.hook));
            }
        }
    }
}

fn ticks() -> i64 {
    let mut value = 0;
    // SAFETY: writes one i64.
    unsafe { QueryPerformanceCounter(&mut value) };
    value
}

/// Swap chain of the game window and the window placement of the display mode. Fields drop in order: the window is
/// restored before the swap chain is released.
pub struct Presentation {
    window: Option<Window>,
    target: Option<RenderTargetView>,
    back_buffer: Option<Texture2D>,
    swap_chain: Option<SwapChain>,
    overlay_texture: Option<(Texture2D, ShaderResourceView)>,
    context: Option<Context>,
    device: Option<Device>,
    render: DisplaySize,
    output: DisplaySize,
    mode: DisplayMode,
    max_fps: Option<u32>,
    vsync: bool,
    show_fps: bool,
    exact_blend: bool,
    any_render_size: bool,
    overlay: FpsOverlay,
    frequency: i64,
}

impl Default for Presentation {
    fn default() -> Self {
        Self::new()
    }
}

impl Presentation {
    pub fn new() -> Self {
        Self {
            window: None,
            target: None,
            back_buffer: None,
            swap_chain: None,
            overlay_texture: None,
            context: None,
            device: None,
            render: DisplaySize::default(),
            output: DisplaySize::default(),
            mode: DisplayMode::Borderless,
            max_fps: None,
            vsync: true,
            show_fps: false,
            exact_blend: true,
            any_render_size: false,
            overlay: FpsOverlay::new(),
            frequency: 0,
        }
    }

    /// Places the window for `mode` (borderless: the whole monitor; windowed: a framed window showing the render size)
    /// and creates a swap chain of the client size. Any failure restores the window.
    pub fn initialize(&mut self, device: &Device, context: &Context, window: HWND, size: DisplaySize, mode: DisplayMode)
        -> Result<(), Error> {
        // SAFETY: plain call.
        if window.is_null() || unsafe { IsWindow(window) } == 0 || size.width == 0 || size.height == 0
            || self.swap_chain.is_some()
        {
            return Err(Error::InvalidArg);
        }
        let original_style = window_long(window, GWL_STYLE)?;
        let original_extended_style = window_long(window, GWL_EXSTYLE)?;
        let original_rect = window_rect(window)?;
        let restore = || restore_window(window, original_style, original_extended_style, original_rect);
        let created = (|| {
            let output_rect = match mode {
                DisplayMode::Borderless => size_window_to_monitor(window)?,
                DisplayMode::Windowed => place_windowed_window(window, size.width, size.height, false).map(|()| Clip::default())?,
            };
            let (width, height) = client_size(window)?;
            if width <= 0 || height <= 0 {
                return Err(Error::InvalidArg);
            }
            let desc = SwapChainDesc {
                width: width as u32,
                height: height as u32,
                refresh_rate: [0; 2],
                format: FORMAT_B8G8R8A8_UNORM,
                scanline_ordering: 0,
                scaling: 0,
                sample_count: 1,
                sample_quality: 0,
                buffer_usage: USAGE_RENDER_TARGET_OUTPUT,
                buffer_count: 1,
                output_window: window,
                windowed: 1,
                swap_effect: SWAP_EFFECT_DISCARD,
                flags: 0,
            };
            let chain = device.create_swap_chain(&desc)?;
            let back_buffer = chain.buffer()?;
            let target = device.create_render_target_view(back_buffer.as_raw())?;
            Ok((output_rect, DisplaySize { width: width as u32, height: height as u32 }, chain, back_buffer, target))
        })();
        let (output_rect, output, chain, back_buffer, target) = created.inspect_err(|_| restore())?;
        let hook = Box::into_raw(Box::new(WindowHook {
            window,
            mode,
            output_rect,
            active: Cell::new(true),
            change_in_progress: Cell::new(false),
            revealed_cursors: Cell::new(0),
        }));
        // SAFETY: the hook stays allocated until the subclass is removed (Window::drop).
        if unsafe { SetWindowSubclass(window, window_subclass_proc, hook as usize, hook as usize) } == 0 {
            // SAFETY: not handed to a subclass.
            drop(unsafe { Box::from_raw(hook) });
            restore();
            return Err(Error::Fail);
        }
        self.window = Some(Window { hook, original_style, original_extended_style, original_rect });
        // The game may already have made the window topmost (see window_subclass_proc).
        if window_long(window, GWL_EXSTYLE).is_ok_and(|style| style & WS_EX_TOPMOST != 0) {
            set_window_pos(window, HWND_NOTOPMOST, Clip::default(),
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        }
        self.device = Some(device.clone());
        self.context = Some(context.clone());
        self.swap_chain = Some(chain);
        self.back_buffer = Some(back_buffer);
        self.target = Some(target);
        self.render = size;
        self.output = output;
        self.mode = mode;
        Ok(())
    }

    /// [`Self::initialize`] with the `high_res.ini` settings at `path`. `game_size` set: the game owns its layout; any
    /// valid render size is accepted. The error carries the message for the user.
    pub fn initialize_configured(&mut self, device: &Device, context: &Context, window: HWND, path: &Path,
        game_size: Option<DisplaySize>) -> Result<(), (Error, String)> {
        let config = config::load(path, game_size, || config::desktop::size(window)).map_err(|e| (Error::InvalidArg, e))?;
        self.initialize(device, context, window, config.size, config.mode).map_err(|e| {
            let message = if e == Error::Win32(ERROR_INSUFFICIENT_BUFFER) {
                "The selected windowed resolution does not fit within the monitor work area; choose a lower resolution or borderless mode."
            } else {
                "Cannot initialize D3D11 presentation"
            };
            (e, message.to_owned())
        })?;
        self.max_fps = config.max_fps;
        self.vsync = config.vsync;
        self.set_show_fps(config.show_fps);
        self.exact_blend = config.exact_blend;
        self.any_render_size = game_size.is_some();
        Ok(())
    }

    /// New logical screen size. Windowed: the window is resized to show it (a user-maximized or minimized window keeps
    /// its state; the frame is scaled into it).
    pub fn set_render_size(&mut self, size: DisplaySize) -> Result<(), Error> {
        let accepted = if self.any_render_size { config::is_valid_size(size) } else { config::is_supported_size(size) };
        if self.swap_chain.is_none() || !accepted {
            return Err(Error::InvalidArg);
        }
        if self.mode == DisplayMode::Windowed {
            let window = self.window.as_ref().ok_or(UNEXPECTED)?;
            let handle = window.handle();
            // SAFETY: plain calls.
            if unsafe { IsIconic(handle) == 0 && IsZoomed(handle) == 0 } {
                let hook = window.hook();
                hook.change_in_progress.set(true);
                let placed = place_windowed_window(handle, size.width, size.height, true);
                hook.change_in_progress.set(false);
                placed?;
            }
            self.sync_windowed_buffers()?;
        }
        self.render = size;
        Ok(())
    }

    /// Restores the window (windowed mode) and releases the swap chain; every setting returns to its default.
    pub fn close(&mut self) {
        *self = Self::new();
    }

    fn create_back_buffer(&mut self) -> Result<(), Error> {
        let (Some(device), Some(chain)) = (&self.device, &self.swap_chain) else { return Err(UNEXPECTED) };
        let back_buffer = chain.buffer()?;
        let target = device.create_render_target_view(back_buffer.as_raw())?;
        self.back_buffer = Some(back_buffer);
        self.target = Some(target);
        Ok(())
    }

    /// Matches the swap chain to the current client area; the user may move, resize or maximize the window.
    fn sync_windowed_buffers(&mut self) -> Result<(), Error> {
        let (Some(window), Some(chain), Some(context)) = (&self.window, &self.swap_chain, &self.context) else {
            return Err(UNEXPECTED);
        };
        if self.mode != DisplayMode::Windowed {
            return Err(UNEXPECTED);
        }
        let (width, height) = client_size(window.handle())?;
        let (width, height) = (width.max(0) as u32, height.max(0) as u32);
        if width == 0 || height == 0 || (width, height) == (self.output.width, self.output.height) {
            return Ok(());
        }
        let chain = chain.clone();
        context.om_unbind_render_targets();
        self.target = None;
        self.back_buffer = None;
        let resized = chain.resize_buffers(1, width, height, FORMAT_B8G8R8A8_UNORM).and_then(|()| self.create_back_buffer());
        if let Err(error) = resized {
            self.target = None;
            self.back_buffer = None;
            let previous = self.output;
            chain.resize_buffers(1, previous.width, previous.height, FORMAT_B8G8R8A8_UNORM)?;
            self.create_back_buffer()?;
            return Err(error);
        }
        self.output = DisplaySize { width, height };
        Ok(())
    }

    /// Clears the back buffer and draws `source_rect` of `source` (the logical screen) scaled into the output, centred,
    /// then the FPS overlay. A minimized window draws nothing.
    pub fn draw(&mut self, compositor: &mut Compositor, source: &ShaderResourceView, source_rect: Rect, render_rect: Rect)
        -> Result<(), Error> {
        if self.target.is_none() {
            return Err(Error::InvalidArg);
        }
        if self.mode == DisplayMode::Windowed {
            let window = self.window.as_ref().ok_or(UNEXPECTED)?;
            // SAFETY: plain call.
            if unsafe { IsIconic(window.handle()) } != 0 {
                return Ok(());
            }
            self.sync_windowed_buffers()?;
        }
        let (Some(target), Some(context)) = (&self.target, &self.context) else { return Err(Error::InvalidArg) };
        let output = self.output;
        let transform = ScreenTransform::new(self.render.width, self.render.height, output.width, output.height)
            .ok_or(Error::InvalidArg)?;
        let mapped = transform.map(screen::Rect {
            left: render_rect.left,
            top: render_rect.top,
            right: render_rect.right,
            bottom: render_rect.bottom,
        });
        context.clear_render_target_view(target.as_raw(), &[0.0, 0.0, 0.0, 1.0]);
        let draw = Draw {
            target_width: output.width,
            target_height: output.height,
            source_rect,
            destination_rect: Rect { left: mapped.left, top: mapped.top, right: mapped.right, bottom: mapped.bottom },
            clip: Clip { left: 0, top: 0, right: output.width as i32, bottom: output.height as i32 },
            color_key: None,
            sampling: Sampling::PresentSharp,
            modulation_color: 0xffff_ffff,
            blend: BlendMode::Opaque,
            inputs: Inputs::default(),
        };
        compositor.copy(context, target, source, None, draw).map_err(|(_, e)| e)?;
        if !self.show_fps {
            return Ok(());
        }
        self.draw_overlay(compositor)
    }

    /// The FPS overlay into the top-left corner of the back buffer.
    fn draw_overlay(&mut self, compositor: &mut Compositor) -> Result<(), Error> {
        let (Some(device), Some(context), Some(target)) = (&self.device, &self.context, &self.target) else {
            return Err(Error::InvalidArg);
        };
        let output = self.output;
        if output.width == 0 || output.height == 0 {
            return Err(Error::InvalidArg);
        }
        if self.overlay_texture.is_none() {
            let desc = Texture2DDesc {
                width: TEXTURE_WIDTH,
                height: TEXTURE_HEIGHT,
                mip_levels: 1,
                array_size: 1,
                format: FORMAT_B8G8R8A8_UNORM,
                sample_count: 1,
                usage: USAGE_DEFAULT,
                bind_flags: BIND_SHADER_RESOURCE,
                ..Texture2DDesc::default()
            };
            let texture = device.create_texture2d(&desc)?;
            let view = device.create_shader_resource_view(texture.as_raw(), None)?;
            self.overlay_texture = Some((texture, view));
            self.overlay.invalidate();
        }
        let Some((texture, view)) = &self.overlay_texture else { return Err(Error::Fail) };
        if let Some(pixels) = self.overlay.pixels() {
            // SAFETY: TEXTURE_WIDTH x TEXTURE_HEIGHT BGRA pixels for the whole texture.
            unsafe { context.update_subresource(texture.as_raw(), None, pixels.as_ptr().cast(), TEXTURE_WIDTH * 4) };
        }
        let width = self.overlay.text_width();
        let draw = Draw {
            target_width: output.width,
            target_height: output.height,
            source_rect: Rect { left: 0.0, top: 0.0, right: width as f32, bottom: TEXTURE_HEIGHT as f32 },
            destination_rect: overlay_destination(width, output.height),
            clip: Clip { left: 0, top: 0, right: output.width as i32, bottom: output.height as i32 },
            color_key: None,
            sampling: Sampling::Center,
            modulation_color: 0xffff_ffff,
            blend: BlendMode::Opaque,
            inputs: Inputs::default(),
        };
        compositor.copy(context, target, view, None, draw).map_err(|(_, e)| e)
    }

    /// Presents the back buffer (on the vertical blank unless `vsync=0`); `counters` = the renderer work of the frame.
    pub fn present(&mut self, counters: &FrameCounters) -> Result<(), Error> {
        let chain = self.swap_chain.as_ref().ok_or(UNEXPECTED)?;
        chain.present(u32::from(self.vsync))?;
        if self.show_fps {
            if self.frequency == 0 {
                // SAFETY: writes one i64.
                unsafe { QueryPerformanceFrequency(&mut self.frequency) };
            }
            self.overlay.frame_presented(ticks(), self.frequency, counters);
        }
        Ok(())
    }

    pub fn set_show_fps(&mut self, show: bool) {
        self.show_fps = show;
        self.overlay.reset();
        self.overlay_texture = None;
    }

    /// A swap chain exists.
    pub fn is_open(&self) -> bool {
        self.back_buffer.is_some()
    }

    pub fn render_size(&self) -> DisplaySize {
        self.render
    }

    pub fn output_size(&self) -> DisplaySize {
        self.output
    }

    pub fn display_mode(&self) -> DisplayMode {
        self.mode
    }

    pub fn max_fps(&self) -> Option<u32> {
        self.max_fps
    }

    pub fn exact_blend(&self) -> bool {
        self.exact_blend
    }

    pub fn fps_overlay(&self) -> &FpsOverlay {
        &self.overlay
    }
}
