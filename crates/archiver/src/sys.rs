//! Win32 calls: read-only file mappings (archives and files on disk), file existence, the error box.
use core::ffi::c_void;

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileA(
        name: *const u8,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CreateFileMappingA(file: Handle, security: *mut c_void, protect: u32, size_high: u32, size_low: u32, name: *const u8) -> Handle;
    fn MapViewOfFile(map: Handle, access: u32, offset_high: u32, offset_low: u32, bytes: usize) -> *mut c_void;
    fn UnmapViewOfFile(view: *const c_void) -> i32;
    fn GetFileSize(file: Handle, high: *mut u32) -> u32;
    fn GetFileAttributesA(name: *const u8) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxA(window: Handle, text: *const u8, caption: *const u8, ty: u32) -> i32;
}

const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 1;
const OPEN_EXISTING: u32 = 3;
const PAGE_READONLY: u32 = 2;
const SEC_COMMIT: u32 = 0x0800_0000;
const FILE_MAP_READ: u32 = 4;
const INVALID: Handle = usize::MAX as Handle;

/// Whole file mapped read-only, as the original opens archives and files on disk (`GENERIC_READ`, shared for
/// reading only, so the file cannot be changed while it is open). An empty file cannot be mapped: it is not opened.
pub struct Mapping {
    file: Handle,
    map: Handle,
    view: *const u8,
    len: u32,
}

// The view is read-only and lives until the mapping is dropped.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    /// Maps the file named by the ANSI path `name` (NUL-terminated).
    pub unsafe fn open(name: *const u8) -> Option<Mapping> {
        if name.is_null() {
            return None;
        }
        let file = CreateFileA(name, GENERIC_READ, FILE_SHARE_READ, core::ptr::null_mut(), OPEN_EXISTING, 0, core::ptr::null_mut());
        if file == INVALID {
            return None;
        }
        let map = CreateFileMappingA(file, core::ptr::null_mut(), PAGE_READONLY | SEC_COMMIT, 0, 0, core::ptr::null());
        if map.is_null() {
            CloseHandle(file);
            return None;
        }
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) as *const u8;
        if view.is_null() {
            CloseHandle(map);
            CloseHandle(file);
            return None;
        }
        let len = GetFileSize(file, core::ptr::null_mut());
        Some(Mapping { file, map, view, len })
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.view, self.len as usize) }
    }

    /// Address of the byte at `offset` (offsets are checked by the callers).
    pub fn at(&self, offset: u32) -> *const u8 {
        unsafe { self.view.add(offset as usize) }
    }

    pub fn len(&self) -> u32 {
        self.len
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view.cast());
            CloseHandle(self.map);
            CloseHandle(self.file);
        }
    }
}

/// `_access(name, 4) == 0` of the original: the file or folder exists.
pub unsafe fn exists(name: *const u8) -> bool {
    !name.is_null() && GetFileAttributesA(name) != u32::MAX
}

/// The original's message for a file handle it does not know (a bug of the caller).
pub fn bad_file_handle(handle: u32) {
    let text = format!("Invalid streamed filehandle {handle:x}\0");
    unsafe { MessageBoxA(core::ptr::null_mut(), text.as_ptr(), b"Archiver\0".as_ptr(), 0) };
}
