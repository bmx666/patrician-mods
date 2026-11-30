//! Mouse input transform (spec/ddraw.md §4): the game reads mouse positions from client messages in logical
//! coordinates, while the client shows the logical screen scaled (letterbox / pillarbox). A `WH_GETMESSAGE` hook on the
//! window thread rewrites the `lParam` of client mouse messages to logical coordinates before the game sees them.
//!
//! - A point on a border bar is clamped to the picture edge (drag / release outside the picture keeps working).
//! - A button press on a border bar becomes `WM_NULL` (no click outside the picture).
//!
//! The mapping is pure (host-testable); the hook (`hook`, Windows) only feeds it the client size.

use crate::screen::{Rect, ScreenTransform};

pub const WM_NULL: u32 = 0x0000;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_RBUTTONDBLCLK: u32 = 0x0206;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MBUTTONDBLCLK: u32 = 0x0209;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_XBUTTONDBLCLK: u32 = 0x020D;
pub const WM_MOUSEHOVER: u32 = 0x02A1;

/// Logical screen (what the game draws) and render size (game back buffer); the client is the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub logical_width: u32,
    pub logical_height: u32,
    pub render_width: u32,
    pub render_height: u32,
}

impl Sizes {
    fn transform(self, client_width: u32, client_height: u32) -> Option<ScreenTransform> {
        ScreenTransform::composed(
            self.logical_width,
            self.logical_height,
            self.render_width,
            self.render_height,
            client_width,
            client_height,
        )
    }
}

/// Result of [`remap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remap {
    /// Not a client mouse message, or no valid transform: the message stays as it is.
    Unchanged,
    /// New `lParam` (logical point).
    Point(isize),
    /// Button press outside the picture: message -> `WM_NULL`, `wParam` = `lParam` = 0.
    Blocked,
}

/// Messages whose `lParam` holds client coordinates.
pub fn has_client_coordinates(message: u32) -> bool {
    matches!(
        message,
        WM_MOUSEMOVE
            | WM_MOUSEHOVER
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_XBUTTONDBLCLK
    )
}

fn is_button_down(message: u32) -> bool {
    matches!(
        message,
        WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONDBLCLK
    )
}

/// `MAKELPARAM(x, y)`.
pub fn make_lparam(x: u16, y: u16) -> isize {
    (x as u32 | (y as u32) << 16) as isize
}

/// Signed client point of a mouse `lParam` (`GET_X_LPARAM`, `GET_Y_LPARAM`).
pub fn lparam_point(lparam: isize) -> (i16, i16) {
    (lparam as u16 as i16, (lparam >> 16) as u16 as i16)
}

/// Client mouse message -> logical point, for a client area of `client_width` x `client_height`.
pub fn remap(message: u32, lparam: isize, client_width: i32, client_height: i32, sizes: Sizes) -> Remap {
    if !has_client_coordinates(message) || client_width <= 0 || client_height <= 0 {
        return Remap::Unchanged;
    }
    let (cw, ch) = (client_width as u32, client_height as u32);
    let Some(transform) = sizes.transform(cw, ch) else {
        return Remap::Unchanged;
    };
    let (x, y) = lparam_point(lparam);
    let Some(point) = transform.inverse_client_point(x as f32, y as f32, cw, ch) else {
        return Remap::Unchanged;
    };
    if !point.inside && is_button_down(message) {
        return Remap::Blocked;
    }
    // Clamped to [0, logical): truncation is the floor.
    Remap::Point(make_lparam(point.x as i32 as u16, point.y as i32 as u16))
}

/// Logical point -> client pixel at the centre of its mapped 1 x 1 area. None: no valid transform.
pub fn game_point_to_client(x: i32, y: i32, client_width: u32, client_height: u32, sizes: Sizes) -> Option<(i32, i32)> {
    let transform = sizes.transform(client_width, client_height)?;
    let (x, y) = (x as f32, y as f32);
    let m = transform.map(Rect { left: x, top: y, right: x + 1.0, bottom: y + 1.0 });
    Some((((m.left + m.right) * 0.5).floor() as i32, ((m.top + m.bottom) * 0.5).floor() as i32))
}

/// Hook on the game window thread; called by the core (device creation, resolution change, shutdown).
#[cfg(windows)]
#[allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]
pub mod hook {
    use super::{game_point_to_client, has_client_coordinates, remap, Remap, Sizes, WM_NULL};
    use core::ffi::c_void;
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering::Relaxed};

    type HWND = *mut c_void;
    type HHOOK = *mut c_void;

    const WH_GETMESSAGE: i32 = 3;
    const HC_ACTION: i32 = 0;
    const PM_REMOVE: usize = 1;

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn GetClientRect(window: HWND, rect: *mut RECT) -> i32;
        fn IsWindow(window: HWND) -> i32;
        fn GetWindowThreadProcessId(window: HWND, process: *mut u32) -> u32;
        fn SetWindowsHookExW(id: i32, proc: HookProc, module: *mut c_void, thread: u32) -> HHOOK;
        fn CallNextHookEx(hook: HHOOK, code: i32, w_param: usize, l_param: isize) -> isize;
        fn UnhookWindowsHookEx(hook: HHOOK) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    static HOOK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    static LOGICAL_WIDTH: AtomicU32 = AtomicU32::new(0);
    static LOGICAL_HEIGHT: AtomicU32 = AtomicU32::new(0);
    static RENDER_WIDTH: AtomicU32 = AtomicU32::new(0);
    static RENDER_HEIGHT: AtomicU32 = AtomicU32::new(0);

    fn sizes() -> Sizes {
        Sizes {
            logical_width: LOGICAL_WIDTH.load(Relaxed),
            logical_height: LOGICAL_HEIGHT.load(Relaxed),
            render_width: RENDER_WIDTH.load(Relaxed),
            render_height: RENDER_HEIGHT.load(Relaxed),
        }
    }

    fn client_size(window: HWND) -> Option<(i32, i32)> {
        let mut r = RECT::default();
        (unsafe { GetClientRect(window, &mut r) } != 0).then(|| (r.right - r.left, r.bottom - r.top))
    }

    extern "system" fn proc(code: i32, remove: usize, data: isize) -> isize {
        let window = WINDOW.load(Relaxed);
        if code == HC_ACTION && remove == PM_REMOVE && data != 0 {
            let msg = unsafe { &mut *(data as *mut MSG) };
            if msg.hwnd == window && has_client_coordinates(msg.message) {
                if let Some((w, h)) = client_size(msg.hwnd) {
                    match remap(msg.message, msg.l_param, w, h, sizes()) {
                        Remap::Unchanged => {}
                        Remap::Point(l) => msg.l_param = l,
                        Remap::Blocked => {
                            msg.message = WM_NULL;
                            msg.w_param = 0;
                            msg.l_param = 0;
                        }
                    }
                }
            }
        }
        unsafe { CallNextHookEx(HOOK.load(Relaxed), code, remove, data) }
    }

    fn store(window: HWND, s: Sizes) {
        WINDOW.store(window, Relaxed);
        update(s);
    }

    /// Installs the hook on the thread of `window` (a window of this process). Already installed: true only for the
    /// same window. False: invalid window / sizes or hook failure.
    pub fn install(window: HWND, s: Sizes) -> bool {
        if window.is_null()
            || unsafe { IsWindow(window) } == 0
            || s.logical_width == 0
            || s.logical_height == 0
            || s.render_width == 0
            || s.render_height == 0
        {
            return false;
        }
        if !HOOK.load(Relaxed).is_null() {
            return WINDOW.load(Relaxed) == window;
        }
        let mut process = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut process) };
        if thread == 0 || process != unsafe { GetCurrentProcessId() } {
            return false;
        }
        // Sizes and window before the hook: the hook can run as soon as it is set.
        store(window, s);
        let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, proc, null_mut(), thread) };
        if hook.is_null() {
            store(null_mut(), Sizes::default());
            return false;
        }
        HOOK.store(hook, Relaxed);
        true
    }

    /// New logical / render size (resolution change).
    pub fn update(s: Sizes) {
        LOGICAL_WIDTH.store(s.logical_width, Relaxed);
        LOGICAL_HEIGHT.store(s.logical_height, Relaxed);
        RENDER_WIDTH.store(s.render_width, Relaxed);
        RENDER_HEIGHT.store(s.render_height, Relaxed);
    }

    pub fn remove() {
        let hook = HOOK.swap(null_mut(), Relaxed);
        if !hook.is_null() {
            unsafe { UnhookWindowsHookEx(hook) };
        }
        store(null_mut(), Sizes::default());
    }

    /// Logical point -> client pixel of the hooked window (cursor placement). None: no window / transform.
    pub fn game_point_to_client_of_window(x: i32, y: i32) -> Option<(i32, i32)> {
        let window = WINDOW.load(Relaxed);
        if window.is_null() {
            return None;
        }
        let (w, h) = client_size(window)?;
        game_point_to_client(x, y, w as u32, h as u32, sizes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Client 2560 x 1440, as in patrician-ddraw tests/mouse_input_transform_test.cpp.
    const CW: i32 = 2560;
    const CH: i32 = 1440;

    fn sizes(lw: u32, lh: u32, rw: u32, rh: u32) -> Sizes {
        Sizes { logical_width: lw, logical_height: lh, render_width: rw, render_height: rh }
    }

    fn mapped(message: u32, x: u16, y: u16, s: Sizes) -> Option<(i16, i16)> {
        match remap(message, make_lparam(x, y), CW, CH, s) {
            Remap::Point(l) => Some(lparam_point(l)),
            _ => None,
        }
    }

    #[test]
    fn border_press_blocked_others_clamped() {
        let s = sizes(800, 600, 1280, 1024);
        assert_eq!(remap(WM_LBUTTONDOWN, make_lparam(100, 720), CW, CH, s), Remap::Blocked);
        assert_eq!(mapped(WM_MOUSEMOVE, 100, 720, s), Some((0, 300)));
        assert_eq!(mapped(WM_LBUTTONDOWN, 380, 720, s), Some((0, 300)));
        assert_eq!(mapped(WM_LBUTTONUP, 100, 720, s), Some((0, 300)));
    }

    #[test]
    fn mode_centres_and_edges() {
        // width, height, left edge, right edge, centre x, centre y
        for (w, h, left, right, cx, cy) in [
            (1280u32, 1024u32, 380u16, 2179u16, 640i16, 512i16),
            (1600, 900, 0, 2559, 800, 450),
            (1920, 1080, 0, 2559, 960, 540),
            (2560, 1440, 0, 2559, 1280, 720),
        ] {
            let s = sizes(w, h, w, h);
            assert_eq!(mapped(WM_MOUSEMOVE, 1280, 720, s), Some((cx, cy)), "{w}x{h} centre");
            assert_eq!(mapped(WM_LBUTTONDOWN, left, 720, s), Some((0, cy)), "{w}x{h} left");
            assert_eq!(mapped(WM_LBUTTONUP, right, 720, s), Some((w as i16 - 1, cy)), "{w}x{h} right");
        }
    }

    #[test]
    fn drag_release_outside_clamped() {
        let s = sizes(1280, 1024, 1280, 1024);
        assert_eq!(mapped(WM_LBUTTONUP, 100, 720, s), Some((0, 512)));
    }

    #[test]
    fn other_messages_and_invalid_sizes_unchanged() {
        let s = sizes(800, 600, 1280, 1024);
        assert_eq!(remap(0x0100, make_lparam(1, 2), CW, CH, s), Remap::Unchanged); // WM_KEYDOWN
        assert_eq!(remap(WM_MOUSEMOVE, make_lparam(1, 2), 0, CH, s), Remap::Unchanged);
        assert_eq!(remap(WM_MOUSEMOVE, make_lparam(1, 2), CW, CH, Sizes::default()), Remap::Unchanged);
    }

    #[test]
    fn game_point_round_trips() {
        let s = sizes(800, 600, 1280, 1024);
        for (x, y) in [(0, 0), (400, 300), (799, 599), (123, 456)] {
            let (cx, cy) = game_point_to_client(x, y, CW as u32, CH as u32, s).unwrap();
            let back = mapped(WM_MOUSEMOVE, cx as u16, cy as u16, s).unwrap();
            assert_eq!(back, (x as i16, y as i16), "({x}, {y}) -> ({cx}, {cy})");
        }
    }
}
