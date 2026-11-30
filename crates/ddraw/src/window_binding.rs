//! Game window binding (spec/ddraw.md §4): the executable treats its window as a fullscreen surface (moves it to (0,0)
//! as `HWND_TOPMOST` on every mode change, captures the mouse for good, warps the cursor in logical coordinates). Its
//! `USER32` import slots `SetWindowPos`, `MoveWindow`, `SetCapture` and `SetCursorPos` are redirected so the bound
//! window stays where the presentation placed it, never topmost, and cursor warps land on the matching client pixel.
//! Capture: windowed, left to the presentation (held while a button is down); borderless (`keep_foreground_capture`),
//! the game keeps its capture while its window is the foreground window. Calls for other windows pass through.
//!
//! [`import_slot`] (mapped image) is host-testable; [`hook`] is Windows x86.

const IMPORT_DESCRIPTOR: usize = 20;
const ORDINAL_FLAG: u32 = 0x8000_0000;

fn u16_at(image: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(image.get(offset..offset.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(image: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(image.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
}

fn c_str(image: &[u8], offset: usize) -> Option<&[u8]> {
    let s = image.get(offset..)?;
    Some(&s[..s.iter().position(|&c| c == 0)?])
}

/// RVA of the import address table slot of `dll!name` (by name; `dll` compared without case) in a mapped PE32 image
/// (offset = RVA). `None`: no DOS / NT signature, no import directory, descriptor without lookup or address table,
/// import missing or past the end of `image`.
pub fn import_slot(image: &[u8], dll: &[u8], name: &[u8]) -> Option<usize> {
    if u16_at(image, 0)? != 0x5a4d {
        return None;
    }
    let nt = u32_at(image, 0x3c)? as usize;
    if u32_at(image, nt)? != 0x4550 {
        return None;
    }
    // `IMAGE_OPTIONAL_HEADER32::DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT]`.
    let directory = u32_at(image, nt.checked_add(24 + 104)?)? as usize;
    if directory == 0 {
        return None;
    }
    let mut descriptor = directory;
    loop {
        let dll_name = u32_at(image, descriptor + 12)? as usize;
        if dll_name == 0 {
            return None;
        }
        let (lookup, first) = (u32_at(image, descriptor)? as usize, u32_at(image, descriptor + 16)? as usize);
        if lookup != 0 && first != 0 && c_str(image, dll_name)?.eq_ignore_ascii_case(dll) {
            for index in 0.. {
                let entry = u32_at(image, lookup.checked_add(4 * index)?)?;
                if entry == 0 {
                    break;
                }
                if entry & ORDINAL_FLAG == 0 && c_str(image, (entry as usize).checked_add(2)?)? == name {
                    return first.checked_add(4 * index);
                }
            }
        }
        descriptor = descriptor.checked_add(IMPORT_DESCRIPTOR)?;
    }
}

#[cfg(all(windows, target_arch = "x86"))]
#[allow(non_snake_case, clippy::upper_case_acronyms)]
pub mod hook {
    use super::import_slot;
    use crate::mouse;
    use core::ffi::c_void;
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::Relaxed};

    type HWND = *mut c_void;

    const SWP_NOSIZE: u32 = 0x1;
    const SWP_NOMOVE: u32 = 0x2;
    const SWP_NOZORDER: u32 = 0x4;

    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(window: HWND) -> i32;
        fn GetCapture() -> HWND;
        fn GetForegroundWindow() -> HWND;
        fn ClientToScreen(window: HWND, point: *mut POINT) -> i32;
    }

    type SetWindowPosFn = unsafe extern "system" fn(HWND, HWND, i32, i32, i32, i32, u32) -> i32;
    type MoveWindowFn = unsafe extern "system" fn(HWND, i32, i32, i32, i32, i32) -> i32;
    type SetCaptureFn = unsafe extern "system" fn(HWND) -> HWND;
    type SetCursorPosFn = unsafe extern "system" fn(i32, i32) -> i32;

    static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    static FOREGROUND_CAPTURE: AtomicBool = AtomicBool::new(false);

    /// One redirected import: original function and slot address (0 = not bound).
    struct Slot {
        name: &'static [u8],
        original: AtomicUsize,
        address: AtomicUsize,
    }

    impl Slot {
        const fn new(name: &'static [u8]) -> Self {
            Self { name, original: AtomicUsize::new(0), address: AtomicUsize::new(0) }
        }
    }

    // Order fixed: the replacements read their originals by index.
    static SLOTS: [Slot; 4] = [
        Slot::new(b"SetWindowPos"),
        Slot::new(b"MoveWindow"),
        Slot::new(b"SetCapture"),
        Slot::new(b"SetCursorPos"),
    ];

    fn replacement(index: usize) -> usize {
        match index {
            0 => set_window_pos as SetWindowPosFn as usize,
            1 => move_window as MoveWindowFn as usize,
            2 => set_capture as SetCaptureFn as usize,
            _ => set_cursor_pos as SetCursorPosFn as usize,
        }
    }

    /// Original of slot `index`; only called from a replacement, so the slot is bound and the original non-null.
    unsafe fn original<F: Copy>(index: usize) -> F {
        let address = SLOTS[index].original.load(Relaxed);
        core::mem::transmute_copy(&address)
    }

    fn bound(window: HWND) -> bool {
        !window.is_null() && window == WINDOW.load(Relaxed)
    }

    unsafe extern "system" fn set_window_pos(
        window: HWND,
        insert_after: HWND,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        mut flags: u32,
    ) -> i32 {
        if bound(window) {
            flags |= SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
        }
        original::<SetWindowPosFn>(0)(window, insert_after, x, y, width, height, flags)
    }

    unsafe extern "system" fn move_window(window: HWND, x: i32, y: i32, width: i32, height: i32, repaint: i32) -> i32 {
        if bound(window) {
            return 1;
        }
        original::<MoveWindowFn>(1)(window, x, y, width, height, repaint)
    }

    unsafe extern "system" fn set_capture(window: HWND) -> HWND {
        if bound(window) && !(FOREGROUND_CAPTURE.load(Relaxed) && GetForegroundWindow() == window) {
            return GetCapture();
        }
        original::<SetCaptureFn>(2)(window)
    }

    unsafe extern "system" fn set_cursor_pos(mut x: i32, mut y: i32) -> i32 {
        let window = WINDOW.load(Relaxed);
        let mut origin = POINT { x: 0, y: 0 };
        if !window.is_null() && ClientToScreen(window, &mut origin) != 0 {
            if let Some((cx, cy)) = mouse::hook::game_point_to_client_of_window(x - origin.x, y - origin.y) {
                x = origin.x + cx;
                y = origin.y + cy;
            }
        }
        original::<SetCursorPosFn>(3)(x, y)
    }

    fn write_slot(address: usize, value: usize) -> bool {
        // SAFETY: `address` is an import address table slot of the mapped executable.
        unsafe { pcore::mem::write(address as u32, &(value as u32).to_le_bytes()) }.is_ok()
    }

    /// Redirects the executable's imports for `window`. Already bound: true only for the same window. False: invalid
    /// window, an import missing / null or a slot write failure (all slots restored).
    pub fn install(window: HWND, keep_foreground_capture: bool) -> bool {
        if window.is_null() || unsafe { IsWindow(window) } == 0 {
            return false;
        }
        let current = WINDOW.load(Relaxed);
        if !current.is_null() {
            return current == window;
        }
        let Some((base, info)) = pcore::pe::current() else { return false };
        // SAFETY: the executable is mapped over `size_of_image` bytes from its base.
        let image = unsafe { core::slice::from_raw_parts(base as usize as *const u8, info.size_of_image as usize) };
        let mut addresses = [0usize; 4];
        for (address, slot) in addresses.iter_mut().zip(&SLOTS) {
            let Some(rva) = import_slot(image, b"USER32.dll", slot.name) else { return false };
            *address = base as usize + rva;
            // SAFETY: inside the mapped image (checked by `import_slot`).
            if unsafe { (*address as *const usize).read() } == 0 {
                return false;
            }
        }
        FOREGROUND_CAPTURE.store(keep_foreground_capture, Relaxed);
        WINDOW.store(window, Relaxed);
        for (index, (slot, &address)) in SLOTS.iter().zip(&addresses).enumerate() {
            slot.address.store(address, Relaxed);
            // SAFETY: as above.
            slot.original.store(unsafe { (address as *const usize).read() }, Relaxed);
            if !write_slot(address, replacement(index)) {
                remove();
                return false;
            }
        }
        true
    }

    /// Restores every slot still holding its replacement; unbinds the window.
    pub fn remove() {
        for (index, slot) in SLOTS.iter().enumerate() {
            let address = slot.address.swap(0, Relaxed);
            let original = slot.original.load(Relaxed);
            // SAFETY: a bound slot address of the mapped image.
            if address != 0 && original != 0 && unsafe { (address as *const usize).read() } == replacement(index) {
                write_slot(address, original);
            }
        }
        WINDOW.store(null_mut(), Relaxed);
        FOREGROUND_CAPTURE.store(false, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mapped image: DOS + NT headers, import directory at 0x200, one or more descriptors, names / tables after.
    struct Image(Vec<u8>);

    impl Image {
        fn new() -> Self {
            let mut b = vec![0u8; 0x1000];
            b[0..2].copy_from_slice(&0x5a4du16.to_le_bytes());
            b[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            b[0x80..0x84].copy_from_slice(&0x4550u32.to_le_bytes());
            Self(b)
        }
        fn put32(&mut self, at: usize, v: u32) {
            self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn put_str(&mut self, at: usize, s: &[u8]) {
            self.0[at..at + s.len()].copy_from_slice(s);
            self.0[at + s.len()] = 0;
        }
        fn directory(&mut self, rva: u32) {
            self.put32(0x80 + 24 + 104, rva);
        }
        /// Descriptor `index` at 0x200: `dll` with by-name imports `names` (`None` = ordinal); tables at `table`.
        fn descriptor(&mut self, index: usize, dll: &[u8], names: &[Option<&[u8]>], table: usize, lookup: bool) {
            let d = 0x200 + index * IMPORT_DESCRIPTOR;
            let (lookup_rva, first_rva, name_rva) = (table, table + 0x40, table + 0x80);
            self.put32(d, if lookup { lookup_rva as u32 } else { 0 });
            self.put32(d + 12, name_rva as u32);
            self.put32(d + 16, first_rva as u32);
            self.put_str(name_rva, dll);
            let mut hint = table + 0xa0;
            for (i, name) in names.iter().enumerate() {
                let entry = match name {
                    Some(n) => {
                        self.put_str(hint + 2, n);
                        let e = hint as u32;
                        hint += 2 + n.len() + 1;
                        e
                    }
                    None => ORDINAL_FLAG | 7,
                };
                self.put32(lookup_rva + 4 * i, entry);
                self.put32(first_rva + 4 * i, 0x7700_0000 + i as u32);
            }
        }
    }

    #[test]
    fn finds_by_name_case_insensitive_dll() {
        let mut image = Image::new();
        image.directory(0x200);
        image.descriptor(0, b"KERNEL32.dll", &[Some(b"SetCursorPos")], 0x300, true);
        image.descriptor(1, b"user32.DLL", &[None, Some(b"MoveWindow"), Some(b"SetCursorPos")], 0x400, true);
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"SetCursorPos"), Some(0x440 + 8));
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"MoveWindow"), Some(0x440 + 4));
        assert_eq!(import_slot(&image.0, b"KERNEL32.dll", b"SetCursorPos"), Some(0x340));
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"SetCapture"), None);
        // Names compare exactly.
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"movewindow"), None);
    }

    #[test]
    fn skips_descriptor_without_lookup_table() {
        let mut image = Image::new();
        image.directory(0x200);
        image.descriptor(0, b"USER32.dll", &[Some(b"SetWindowPos")], 0x300, false);
        image.descriptor(1, b"USER32.dll", &[Some(b"SetWindowPos")], 0x400, true);
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"SetWindowPos"), Some(0x440));
    }

    #[test]
    fn rejects_bad_headers() {
        let mut image = Image::new();
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"SetCapture"), None);
        image.directory(0x200);
        image.descriptor(0, b"USER32.dll", &[Some(b"SetCapture")], 0x300, true);
        assert_eq!(import_slot(&image.0, b"USER32.dll", b"SetCapture"), Some(0x340));
        let mut bad_nt = Image(image.0.clone());
        bad_nt.put32(0x80, 0);
        assert_eq!(import_slot(&bad_nt.0, b"USER32.dll", b"SetCapture"), None);
        let mut bad_dos = Image(image.0.clone());
        bad_dos.0[0] = 0;
        assert_eq!(import_slot(&bad_dos.0, b"USER32.dll", b"SetCapture"), None);
        // Truncated image: tables past the end.
        assert_eq!(import_slot(&image.0[..0x320], b"USER32.dll", b"SetCapture"), None);
    }
}
