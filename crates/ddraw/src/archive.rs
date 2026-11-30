//! Resource reads from the game's archives through its archive library (`arc_*` exports) (spec/ddraw.md §4).
//!
//! [`read`] is generic over [`Backend`] and host-testable; [`library`] is the Windows x86 backend.

use crate::error::Error;
use std::ffi::{c_void, CStr};

/// The archive library calls [`read`] uses.
///
/// # Safety
/// A pointer returned by [`Backend::map`] with a positive size must point to that many readable bytes until the
/// mapping is passed to [`Backend::unmap`].
pub unsafe trait Backend {
    type Mapping;
    type File;
    /// `arc_CreateMemMapped`: the mapping, its data and its size; `None` when the resource is not mapped.
    fn map(&self, container: *mut c_void, name: &CStr) -> Option<(Self::Mapping, *const u8, i32)>;
    /// `arc_ReleaseMemMapped`.
    fn unmap(&self, container: *mut c_void, mapping: Self::Mapping);
    /// `arc_CreateFile`.
    fn open(&self, container: *mut c_void, name: &CStr) -> Option<Self::File>;
    /// `arc_FileLength`.
    fn length(&self, file: &Self::File) -> i32;
    /// `arc_Read`: bytes read into `buffer`.
    fn read(&self, file: &Self::File, buffer: &mut [u8]) -> i32;
    /// `arc_ReleaseFile`.
    fn close(&self, file: Self::File);
}

/// Reads resource `name` of `container` (null: the library's default search) into `output`: the memory mapping if
/// the library has one, else the stream. `output` is unchanged on failure.
pub fn read<B: Backend>(backend: &B, container: *mut c_void, name: &CStr, output: &mut Vec<u8>) -> Result<(), Error> {
    if name.is_empty() {
        return Err(Error::InvalidArg);
    }
    let Some((mapping, data, size)) = backend.map(container, name) else {
        let Some(file) = backend.open(container, name) else {
            report("open", container, name, 0);
            return Err(Error::Fail);
        };
        let length = backend.length(&file);
        let result = stream(backend, &file, length);
        backend.close(file);
        return finish(result, output, "stream", container, name, length);
    };
    let result = match usize::try_from(size) {
        Ok(0) => Ok(Vec::new()),
        Ok(len) if !data.is_null() => copy(unsafe { std::slice::from_raw_parts(data, len) }),
        _ => Err(Error::Fail),
    };
    backend.unmap(container, mapping);
    finish(result, output, "mapped payload", container, name, size)
}

fn stream<B: Backend>(backend: &B, file: &B::File, length: i32) -> Result<Vec<u8>, Error> {
    let length = usize::try_from(length).map_err(|_| Error::Fail)?;
    let mut bytes = crate::error::zeroed(length as u64)?;
    let mut offset = 0;
    while offset < length {
        let remaining = length - offset;
        match usize::try_from(backend.read(file, &mut bytes[offset..])) {
            Ok(count) if count > 0 && count <= remaining => offset += count,
            _ => return Err(Error::Fail),
        }
    }
    Ok(bytes)
}

fn copy(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(data.len()).map_err(|_| Error::OutOfMemory)?;
    bytes.extend_from_slice(data);
    Ok(bytes)
}

fn finish(
    result: Result<Vec<u8>, Error>,
    output: &mut Vec<u8>,
    stage: &str,
    container: *mut c_void,
    name: &CStr,
    detail: i32,
) -> Result<(), Error> {
    match result {
        Ok(bytes) => {
            *output = bytes;
            Ok(())
        }
        Err(error) => {
            report(stage, container, name, detail);
            Err(error)
        }
    }
}

/// Debugger output, as the C++ renderer: `SGL archive read failed: <stage>, resource=<name> container=<p> detail=<n>`.
fn report(stage: &str, container: *mut c_void, name: &CStr, detail: i32) {
    #[cfg(windows)]
    {
        extern "system" {
            fn OutputDebugStringA(text: *const u8);
        }
        let message = format!(
            "SGL archive read failed: {stage}, resource={} container={:08X} detail={detail}\n\0",
            name.to_string_lossy(),
            container as usize
        );
        unsafe { OutputDebugStringA(message.as_ptr()) };
    }
    #[cfg(not(windows))]
    let _ = (stage, container, name, detail);
}

/// The game's archive library loaded from an absolute path.
#[cfg(all(windows, target_arch = "x86"))]
pub mod library {
    use super::Backend;
    use crate::error::Error;
    use pcore::ffi::{self, HMODULE};
    use std::ffi::{c_void, CStr};
    use std::path::Path;
    use std::ptr::NonNull;

    type Map = unsafe extern "C" fn(*mut c_void, *const u8, *mut *mut c_void, *mut i32) -> *mut c_void;
    type Unmap = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type Open = unsafe extern "C" fn(*mut c_void, *const u8) -> *mut c_void;
    type Length = unsafe extern "C" fn(*mut c_void) -> i32;
    type Read = unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> i32;
    type Close = unsafe extern "C" fn(*mut c_void);

    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> HMODULE;
        fn FreeLibrary(module: HMODULE) -> i32;
        fn GetLastError() -> u32;
    }

    pub struct Library {
        module: HMODULE,
        map: Map,
        unmap: Unmap,
        open: Open,
        length: Length,
        read: Read,
        close: Close,
    }

    // SAFETY: a module handle and its entry points are process-wide.
    unsafe impl Send for Library {}

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.module) };
        }
    }

    impl Library {
        pub fn load(path: &Path) -> Result<Self, Error> {
            if !path.is_absolute() {
                return Err(Error::InvalidArg);
            }
            let wide = pcore::wide(path.as_os_str());
            let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
            if module.is_null() {
                return Err(Error::Win32(unsafe { GetLastError() }));
            }
            let entry = |name: &[u8]| unsafe { ffi::GetProcAddress(module, name.as_ptr()) };
            let map = entry(b"arc_CreateMemMapped\0");
            let unmap = entry(b"arc_ReleaseMemMapped\0");
            let open = entry(b"arc_CreateFile\0");
            let length = entry(b"arc_FileLength\0");
            let read = entry(b"arc_Read\0");
            let close = entry(b"arc_ReleaseFile\0");
            if [map, unmap, open, length, read, close].iter().any(|p| p.is_null()) {
                unsafe { FreeLibrary(module) };
                return Err(Error::Win32(127)); // ERROR_PROC_NOT_FOUND
            }
            // SAFETY: the exports have these signatures (spec/ddraw.md §4).
            unsafe {
                Ok(Self {
                    module,
                    map: std::mem::transmute::<_, Map>(map),
                    unmap: std::mem::transmute::<_, Unmap>(unmap),
                    open: std::mem::transmute::<_, Open>(open),
                    length: std::mem::transmute::<_, Length>(length),
                    read: std::mem::transmute::<_, Read>(read),
                    close: std::mem::transmute::<_, Close>(close),
                })
            }
        }
    }

    // SAFETY: `arc_CreateMemMapped` data stays valid until `arc_ReleaseMemMapped`.
    unsafe impl Backend for Library {
        type Mapping = NonNull<c_void>;
        type File = NonNull<c_void>;

        fn map(&self, container: *mut c_void, name: &CStr) -> Option<(Self::Mapping, *const u8, i32)> {
            let mut data = std::ptr::null_mut();
            let mut size = 0;
            let handle = unsafe { (self.map)(container, name.as_ptr().cast(), &mut data, &mut size) };
            NonNull::new(handle).map(|handle| (handle, data.cast_const().cast(), size))
        }

        fn unmap(&self, container: *mut c_void, mapping: Self::Mapping) {
            unsafe { (self.unmap)(container, mapping.as_ptr()) };
        }

        fn open(&self, container: *mut c_void, name: &CStr) -> Option<Self::File> {
            NonNull::new(unsafe { (self.open)(container, name.as_ptr().cast()) })
        }

        fn length(&self, file: &Self::File) -> i32 {
            unsafe { (self.length)(file.as_ptr()) }
        }

        fn read(&self, file: &Self::File, buffer: &mut [u8]) -> i32 {
            let len = i32::try_from(buffer.len()).unwrap_or(i32::MAX);
            unsafe { (self.read)(file.as_ptr(), buffer.as_mut_ptr().cast(), len) }
        }

        fn close(&self, file: Self::File) {
            unsafe { (self.close)(file.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Resources as the C++ test library serves them: `complete` streamed in 2-byte reads, `mapped` mapped,
    /// `truncated` a stream that stops after 3 of 5 bytes, `missing` absent; plus mapping edge cases.
    #[derive(Default)]
    struct Fake {
        open_files: Cell<i32>,
        mappings: Cell<i32>,
        reads: RefCell<Vec<usize>>,
    }

    const DATA: &[u8] = b"abcde";

    unsafe impl Backend for Fake {
        type Mapping = ();
        type File = (&'static str, Cell<usize>);

        fn map(&self, _: *mut c_void, name: &CStr) -> Option<((), *const u8, i32)> {
            let mapped = match name.to_bytes() {
                b"mapped" => (DATA.as_ptr(), 5),
                b"empty" => (std::ptr::null(), 0),
                b"negative" => (DATA.as_ptr(), -1),
                b"null" => (std::ptr::null(), 5),
                _ => return None,
            };
            self.mappings.set(self.mappings.get() + 1);
            Some(((), mapped.0, mapped.1))
        }

        fn unmap(&self, _: *mut c_void, _: ()) {
            self.mappings.set(self.mappings.get() - 1);
        }

        fn open(&self, _: *mut c_void, name: &CStr) -> Option<Self::File> {
            let name = match name.to_bytes() {
                b"complete" => "complete",
                b"truncated" => "truncated",
                b"overread" => "overread",
                b"negative_length" => "negative_length",
                _ => return None,
            };
            self.open_files.set(self.open_files.get() + 1);
            Some((name, Cell::new(0)))
        }

        fn length(&self, file: &Self::File) -> i32 {
            if file.0 == "negative_length" {
                -1
            } else {
                5
            }
        }

        fn read(&self, file: &Self::File, buffer: &mut [u8]) -> i32 {
            self.reads.borrow_mut().push(buffer.len());
            let offset = file.1.get();
            let end = match file.0 {
                "truncated" => 3,
                _ => 5,
            };
            if file.0 == "overread" {
                return buffer.len() as i32 + 1;
            }
            let count = buffer.len().min(2).min(end - offset);
            buffer[..count].copy_from_slice(&DATA[offset..offset + count]);
            file.1.set(offset + count);
            count as i32
        }

        fn close(&self, _: Self::File) {
            self.open_files.set(self.open_files.get() - 1);
        }
    }

    fn read_name(fake: &Fake, name: &CStr, output: &mut Vec<u8>) -> Result<(), Error> {
        let result = read(fake, std::ptr::null_mut(), name, output);
        assert_eq!((fake.open_files.get(), fake.mappings.get()), (0, 0), "{name:?} released");
        result
    }

    #[test]
    fn complete_and_mapped() {
        let fake = Fake::default();
        let mut output = vec![42];
        assert_eq!(read_name(&fake, c"complete", &mut output), Ok(()));
        assert_eq!(output, DATA);
        assert_eq!(*fake.reads.borrow(), [5, 3, 1]);
        output = vec![42];
        assert_eq!(read_name(&fake, c"mapped", &mut output), Ok(()));
        assert_eq!(output, DATA);
        assert_eq!(read_name(&fake, c"empty", &mut output), Ok(()));
        assert!(output.is_empty());
    }

    #[test]
    fn failures_leave_output() {
        let fake = Fake::default();
        let mut output = vec![42];
        for name in [c"truncated", c"missing", c"overread", c"negative_length", c"negative", c"null"] {
            assert_eq!(read_name(&fake, name, &mut output), Err(Error::Fail), "{name:?}");
            assert_eq!(output, [42], "{name:?}");
        }
        assert_eq!(read_name(&fake, c"", &mut output), Err(Error::InvalidArg));
    }
}
