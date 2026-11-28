//! `archiver.dll`: replacement of the resource archive reader of Patrician II / III (Ascaron, 2000), with the same
//! 41 exports (`__cdecl`) and results. Every game resource (pictures, ini, scripts, fonts, sounds) is opened through
//! it, by the game, `ddraw_dll.dll`, the setup and the map editor.
//!
//! - Containers ([`store`]): `arc_CreateContainerEx`, `arc_AppendArchive`, `arc_ReleaseContainer`, the walk over the
//!   names (`arc_GetFirstFileStart`, `arc_GetNextFileName`, `arc_GetFileNameEnd`) and `cpr_OpenArchive(RO)`,
//!   `cpr_CloseArchive`, `cpr_IsArchive`, `arc_Exists` / `cpr_IsPresent`.
//! - Streams ([`File`]): `arc_CreateFile` / `cpr_OpenFile`, `arc_Read`, `arc_Seek`, `arc_GetPos`, `arc_FileLength`,
//!   `arc_FileName`, `arc_ReleaseFile` and their `cpr_*` twins. Container 0 = a file on disk. A stream reads its
//!   archive entry in place (the archive stays mapped while a stream of it is open) or the mapped file on disk.
//! - Whole files in memory: `arc_CreateMemMapped` / `arc_ReleaseMemMapped`. An archive entry is served in place
//!   (read-only); a file on disk is copied into a buffer of its own, shared by every open of the same name and freed
//!   with the last release. The handle is the address of a name, as in the original.
//! - LZ entries ([`cpr::LZ`], type 2 of the original): a stream decodes the chunk it reads from ([`cpr::LZ_CHUNK`]
//!   bytes) and keeps that one only, as the original's. A mapping is decoded whole and held until
//!   `arc_ReleaseMemMapped`, shared by every mapping of the entry.
//!
//! The archive writer of the original (`cpr_AddFile`, `cpr_CreateArchive`, `cpr_ReOrganize`, `cpr_FindFirstFile`,
//! ...) was already stubbed out in the shipped builds (`return 0`); so it is here.
//!
//! The mods detour the entries `arc_CreateFile` and `arc_CreateMemMapped` by their 5-byte prologue
//! `push esi; mov esi,[esp+8]`: both start with it here too. `cpr_OpenFile` calls the export `arc_CreateFile` (as in
//! the Patrician II build), so a detour of that one sees it. `patrician_mods_archiver` tells the mods that this is
//! not the original (no name table to fix, see `pcore::archiver`).
// 32-bit Windows only: handles are dwords, as in the original.
#![cfg(all(windows, target_arch = "x86"))]
#![allow(clippy::missing_safety_doc, non_snake_case)]

mod store;
mod sys;

use std::collections::HashMap;
use std::ffi::CStr;
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use store::{open_archive, Container, Walk};
use sys::Mapping;

/// Open containers by handle (the address of the boxed container).
static CONTAINERS: LazyLock<RwLock<HashMap<u32, Box<Container>>>> = LazyLock::new(Default::default);
/// Open streams by handle (the address of the shared file).
static FILES: LazyLock<Mutex<HashMap<u32, Arc<File>>>> = LazyLock::new(Default::default);
/// Files on disk loaded by `arc_CreateMemMapped`, by folded name.
static LOADED: LazyLock<Mutex<HashMap<Vec<u8>, Loaded>>> = LazyLock::new(Default::default);
/// Coded entries mapped by `arc_CreateMemMapped`, by handle (the address of the entry name): contents and count.
static DECODED: LazyLock<Mutex<HashMap<u32, (Arc<[u8]>, u32)>>> = LazyLock::new(Default::default);

/// Name returned by `arc_FileName`.
enum Name {
    /// In the archive, at this offset.
    InArchive(u32),
    /// Path of a file on disk, NUL-terminated.
    Own(Box<[u8]>),
}

/// Where the contents of a stream are.
enum Data {
    /// In `map`, from this offset (stored entry, file on disk).
    InPlace(u32),
    /// [`cpr::LZ`] entry at this offset in `map`, decoded a chunk at a time while read: place of each chunk in it.
    Lz(u32, Box<[Range<usize>]>),
}

/// Position of a stream, and for an LZ entry the chunk decoded last.
struct Cursor {
    pos: i32,
    /// Index of the chunk in `buf` (None = none).
    chunk: Option<usize>,
    buf: Vec<u8>,
}

/// Stream over an archive entry or a file on disk.
pub struct File {
    /// The archive (entry name, stored contents) or the file on disk.
    map: Arc<Mapping>,
    data: Data,
    len: u32,
    name: Name,
    cursor: Mutex<Cursor>,
}

impl File {
    fn new(map: Arc<Mapping>, data: Data, len: u32, name: Name) -> File {
        File { map, data, len, name, cursor: Mutex::new(Cursor { pos: 0, chunk: None, buf: Vec::new() }) }
    }

    fn name(&self) -> *const u8 {
        match &self.name {
            Name::InArchive(at) => self.map.at(*at),
            Name::Own(n) => n.as_ptr(),
        }
    }

    /// `n` bytes from the position into `buf`: the count read (0 at or past the end; less when a chunk of an LZ
    /// entry cannot be decoded).
    unsafe fn read(&self, buf: *mut u8, n: i32) -> i32 {
        let mut guard = lock(&self.cursor);
        let c = &mut *guard;
        if buf.is_null() || n <= 0 {
            return 0;
        }
        let left = self.len as i64 - c.pos as i64;
        if left <= 0 {
            return 0;
        }
        let n = (n as i64).min(left) as usize;
        let pos = c.pos as usize;
        let done = match &self.data {
            Data::InPlace(start) => {
                core::ptr::copy_nonoverlapping(self.map.at(*start).add(pos), buf, n);
                n
            }
            Data::Lz(start, chunks) => self.read_lz(c, *start, chunks, pos, buf, n),
        };
        c.pos += done as i32;
        done as i32
    }

    /// `n` bytes of an LZ entry from `pos` into `buf`, decoding the chunks they are in: the count read.
    unsafe fn read_lz(
        &self,
        c: &mut Cursor,
        start: u32,
        chunks: &[Range<usize>],
        pos: usize,
        buf: *mut u8,
        n: usize,
    ) -> usize {
        let raw = &self.map.bytes()[start as usize..];
        let mut done = 0;
        while done < n {
            let at = pos + done;
            let i = at / cpr::LZ_CHUNK;
            if c.chunk != Some(i) {
                c.chunk = None;
                c.buf.resize((self.len as usize - i * cpr::LZ_CHUNK).min(cpr::LZ_CHUNK), 0);
                if cpr::lz_chunk(&raw[chunks[i].clone()], &mut c.buf).is_err() {
                    break;
                }
                c.chunk = Some(i);
            }
            let from = at - i * cpr::LZ_CHUNK;
            let k = (c.buf.len() - from).min(n - done);
            core::ptr::copy_nonoverlapping(c.buf.as_ptr().add(from), buf.add(done), k);
            done += k;
        }
        done
    }

    fn seek(&self, to: i32) -> i32 {
        if to < 0 {
            return -1;
        }
        lock(&self.cursor).pos = to;
        to
    }

    fn pos(&self) -> i32 {
        lock(&self.cursor).pos
    }
}

/// A file on disk held in memory for `arc_CreateMemMapped`.
struct Loaded {
    /// Contents, at a 16-byte aligned offset `at` (as the original's buffer).
    buf: Vec<u8>,
    at: usize,
    len: u32,
    /// The path as first asked for, NUL-terminated: its address is the handle.
    name: Box<[u8]>,
    refs: u32,
}

impl Loaded {
    fn handle(&self) -> u32 {
        self.name.as_ptr() as u32
    }

    fn data(&self) -> u32 {
        self.buf[self.at..].as_ptr() as u32
    }
}

unsafe fn bytes<'a>(s: *const u8) -> &'a [u8] {
    CStr::from_ptr(s.cast()).to_bytes()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn containers() -> std::sync::RwLockReadGuard<'static, HashMap<u32, Box<Container>>> {
    CONTAINERS.read().unwrap_or_else(|e| e.into_inner())
}

fn register(f: File) -> u32 {
    let f = Arc::new(f);
    let h = Arc::as_ptr(&f) as u32;
    lock(&FILES).insert(h, f);
    h
}

/// The stream of a handle; an unknown one gets the original's message box.
fn file(h: u32) -> Option<Arc<File>> {
    if h == 0 {
        return None;
    }
    let f = lock(&FILES).get(&h).cloned();
    if f.is_none() {
        sys::bad_file_handle(h);
    }
    f
}

/// Stream over the file on disk `name`.
unsafe fn open_disk(name: *const u8) -> u32 {
    let Some(map) = Mapping::open(name) else {
        return 0;
    };
    let mut own = bytes(name).to_vec();
    own.push(0);
    let len = map.len();
    register(File::new(Arc::new(map), Data::InPlace(0), len, Name::Own(own.into())))
}

/// Stream over an entry of the container (in place, or LZ decoded while read).
fn open_entry(c: &Container, name: &[u8]) -> u32 {
    let Some(e) = c.find(name) else {
        return 0;
    };
    let (data, len) = if c.in_place(e) {
        (Data::InPlace(e.offset), e.size)
    } else if e.kind == cpr::LZ {
        match cpr::lz_chunks(c.raw(e)) {
            Ok(lz) => (Data::Lz(e.offset, lz.chunks.into()), lz.size),
            Err(_) => return 0,
        }
    } else {
        return 0;
    };
    register(File::new(c.archives[e.archive].clone(), data, len, Name::InArchive(e.name)))
}

/// Mapping of a coded entry: its handle (the address of its name), 0 when it cannot be decoded.
unsafe fn map_decoded(c: &Container, e: &store::Entry, ptr: *mut u32, len: *mut u32) -> u32 {
    let h = c.name_of(e) as u32;
    let mut all = lock(&DECODED);
    if let Some((d, refs)) = all.get_mut(&h) {
        *refs += 1;
        put(ptr, len, d.as_ptr() as u32, d.len() as u32);
        return h;
    }
    let Some(d) = c.decoded(e) else {
        return 0;
    };
    put(ptr, len, d.as_ptr() as u32, d.len() as u32);
    all.insert(h, (d, 1));
    h
}

/// Release of a [`map_decoded`] handle; false when it is not one.
fn unmap_decoded(h: u32) -> bool {
    let mut all = lock(&DECODED);
    let Some((_, refs)) = all.get_mut(&h) else {
        return false;
    };
    *refs -= 1;
    if *refs == 0 {
        all.remove(&h);
    }
    true
}

unsafe fn create_file(container: u32, name: *const u8) -> u32 {
    if name.is_null() {
        return 0;
    }
    if container == 0 {
        return open_disk(name);
    }
    let all = containers();
    let Some(c) = all.get(&container) else {
        return 0;
    };
    if c.flags & 1 != 0 {
        let h = open_disk(name);
        if h != 0 {
            return h;
        }
    }
    let h = open_entry(c, bytes(name));
    if h != 0 {
        return h;
    }
    if c.flags & 4 != 0 {
        return open_disk(name);
    }
    0
}

/// Writes `ptr` / `len` when the caller gave them.
unsafe fn put(ptr: *mut u32, len: *mut u32, p: u32, n: u32) {
    if !ptr.is_null() {
        *ptr = p;
    }
    if !len.is_null() {
        *len = n;
    }
}

/// The file on disk `name` in memory: handle (0 = not found, `ptr` / `len` set to 0).
unsafe fn load_disk(name: *const u8, ptr: *mut u32, len: *mut u32) -> u32 {
    let mut loaded = lock(&LOADED);
    let key = store::fold(bytes(name));
    if let Some(l) = loaded.get_mut(&key) {
        l.refs += 1;
        put(ptr, len, l.data(), l.len);
        return l.handle();
    }
    let Some(map) = Mapping::open(name) else {
        put(ptr, len, 0, 0);
        return 0;
    };
    let data = map.bytes();
    let mut buf = vec![0u8; data.len() + 15];
    let at = buf.as_ptr().align_offset(16);
    buf[at..at + data.len()].copy_from_slice(data);
    let mut own = bytes(name).to_vec();
    own.push(0);
    let l = Loaded { buf, at, len: map.len(), name: own.into(), refs: 1 };
    put(ptr, len, l.data(), l.len);
    let h = l.handle();
    loaded.insert(key, l);
    h
}

/// Release of a [`load_disk`] handle: the handle, or 0 when it is not one.
fn unload_disk(h: u32) -> u32 {
    if h == 0 {
        return 0;
    }
    let mut loaded = lock(&LOADED);
    let Some(key) = loaded.iter().find(|(_, l)| l.handle() == h).map(|(k, _)| k.clone()) else {
        return 0;
    };
    if let Some(l) = loaded.get_mut(&key) {
        l.refs -= 1;
        if l.refs == 0 {
            loaded.remove(&key);
        }
    }
    h
}

unsafe fn mem_mapped(container: u32, name: *const u8, ptr: *mut u32, len: *mut u32) -> u32 {
    if name.is_null() {
        put(ptr, len, 0, 0);
        return 0;
    }
    if container == 0 {
        return load_disk(name, ptr, len);
    }
    let all = containers();
    let Some(c) = all.get(&container) else {
        return 0;
    };
    if c.flags & 1 != 0 {
        let h = load_disk(name, ptr, len);
        if h != 0 {
            return h;
        }
    }
    if let Some(e) = c.find(bytes(name)) {
        if c.in_place(e) {
            put(ptr, len, c.archives[e.archive].at(e.offset) as u32, e.size);
            return c.name_of(e) as u32;
        }
        let h = map_decoded(c, e, ptr, len);
        if h != 0 {
            return h;
        }
    }
    if c.flags & 4 != 0 {
        return load_disk(name, ptr, len);
    }
    0
}

/// `arc_CreateFile(container, name)`: stream handle, 0 = not found. Entry with the prologue the mods detour.
#[unsafe(naked)]
#[export_name = "arc_CreateFile"]
pub unsafe extern "C" fn arc_create_file() -> u32 {
    core::arch::naked_asm!(
        "push esi",
        "mov esi, dword ptr [esp + 8]",
        "pop esi",
        "jmp {f}",
        f = sym create_file_c,
    )
}

unsafe extern "C" fn create_file_c(container: u32, name: *const u8) -> u32 {
    create_file(container, name)
}

/// `arc_CreateMemMapped(container, name, &ptr, &len)`: handle for `arc_ReleaseMemMapped`, 0 = not found. Entry with
/// the prologue the mods detour.
#[unsafe(naked)]
#[export_name = "arc_CreateMemMapped"]
pub unsafe extern "C" fn arc_create_mem_mapped() -> u32 {
    core::arch::naked_asm!(
        "push esi",
        "mov esi, dword ptr [esp + 8]",
        "pop esi",
        "jmp {f}",
        f = sym mem_mapped_c,
    )
}

unsafe extern "C" fn mem_mapped_c(container: u32, name: *const u8, ptr: *mut u32, len: *mut u32) -> u32 {
    mem_mapped(container, name, ptr, len)
}

/// `cpr_OpenFile(name, container)` = `arc_CreateFile(container, name)`, through the export.
#[unsafe(naked)]
#[export_name = "cpr_OpenFile"]
pub unsafe extern "C" fn cpr_open_file() -> u32 {
    core::arch::naked_asm!(
        "push dword ptr [esp + 4]",
        "push dword ptr [esp + 12]",
        "call {f}",
        "add esp, 8",
        "ret",
        f = sym arc_create_file,
    )
}

/// Marker for the mods: this is the replacement, not the original.
#[no_mangle]
pub extern "C" fn patrician_mods_archiver() -> u32 {
    1
}

#[no_mangle]
pub unsafe extern "C" fn arc_CreateContainerEx(_path: *const u8, flags: u32) -> u32 {
    let c = Box::new(Container::new(flags));
    let h = &*c as *const Container as u32;
    CONTAINERS.write().unwrap_or_else(|e| e.into_inner()).insert(h, c);
    h
}

#[no_mangle]
pub unsafe extern "C" fn arc_CreateContainer(path: *const u8) -> u32 {
    arc_CreateContainerEx(path, 0)
}

#[no_mangle]
pub unsafe extern "C" fn arc_ReleaseContainer(container: u32) {
    if container == 0 {
        return;
    }
    let Some(c) = CONTAINERS.write().unwrap_or_else(|e| e.into_inner()).remove(&container) else {
        return;
    };
    // Mappings of its coded entries not released: forgotten, so that a later archive at the same address does not
    // find them.
    let mut decoded = lock(&DECODED);
    for m in &c.archives {
        let (start, end) = (m.at(0) as u32, m.at(0) as u32 + m.len());
        decoded.retain(|&h, _| h < start || h >= end);
    }
}

/// Adds the archive at `path` to the container: 1, or 0 when it is not an archive.
#[no_mangle]
pub unsafe extern "C" fn arc_AppendArchive(container: u32, path: *const u8) -> u32 {
    if container == 0 {
        return 0;
    }
    let mut all = CONTAINERS.write().unwrap_or_else(|e| e.into_inner());
    let Some(c) = all.get_mut(&container) else {
        return 0;
    };
    match open_archive(path) {
        Some(map) => {
            c.append(map);
            1
        }
        None => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn arc_ReleaseMemMapped(container: u32, handle: u32) -> u32 {
    if container == 0 {
        return unload_disk(handle);
    }
    // The answer stays the one of a stored entry.
    unmap_decoded(handle);
    let flags = match containers().get(&container) {
        Some(c) => c.flags,
        None => return 0,
    };
    if handle == 0 {
        0
    } else if flags & 5 != 0 {
        unload_disk(handle)
    } else {
        1
    }
}

#[no_mangle]
pub unsafe extern "C" fn arc_Exists(container: u32, name: *const u8) -> u32 {
    if container == 0 {
        return sys::exists(name) as u32;
    }
    let all = containers();
    let Some(c) = all.get(&container) else {
        return 0;
    };
    let found = (c.flags & 1 != 0 && sys::exists(name))
        || (!name.is_null() && c.find(bytes(name)).is_some())
        || (c.flags & 4 != 0 && sys::exists(name));
    found as u32
}

/// Start of a walk over the names of the container; ended by `arc_GetFileNameEnd`.
#[no_mangle]
pub unsafe extern "C" fn arc_GetFirstFileStart(container: u32) -> u32 {
    match containers().get(&container) {
        Some(c) => Box::into_raw(Box::new(c.first())) as u32,
        None => 0,
    }
}

/// Next name of the walk (in the archive), null at the end.
#[no_mangle]
pub unsafe extern "C" fn arc_GetNextFileName(container: u32, walk: u32) -> *const u8 {
    if walk == 0 {
        return core::ptr::null();
    }
    match containers().get(&container) {
        Some(c) => c.next(&mut *(walk as usize as *mut Walk)),
        None => core::ptr::null(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn arc_GetFileNameEnd(container: u32, walk: u32) {
    if container != 0 && walk != 0 {
        drop(Box::from_raw(walk as usize as *mut Walk));
    }
}

#[no_mangle]
pub unsafe extern "C" fn arc_ReleaseFile(h: u32) {
    if file(h).is_some() {
        lock(&FILES).remove(&h);
    }
}

#[no_mangle]
pub unsafe extern "C" fn arc_FileLength(h: u32) -> i32 {
    file(h).map_or(-1, |f| f.len as i32)
}

#[no_mangle]
pub unsafe extern "C" fn arc_FileName(h: u32) -> *const u8 {
    file(h).map_or(core::ptr::null(), |f| f.name())
}

#[no_mangle]
pub unsafe extern "C" fn arc_Seek(h: u32, to: i32) -> i32 {
    file(h).map_or(-1, |f| f.seek(to))
}

#[no_mangle]
pub unsafe extern "C" fn arc_GetPos(h: u32) -> i32 {
    file(h).map_or(-1, |f| f.pos())
}

#[no_mangle]
pub unsafe extern "C" fn arc_Read(h: u32, buf: *mut u8, n: i32) -> i32 {
    file(h).map_or(-1, |f| f.read(buf, n))
}

/// Does nothing in the original either.
#[no_mangle]
pub extern "C" fn arc_SetVendor() -> u32 {
    1
}

#[no_mangle]
pub extern "C" fn cpr_SetVendor() -> u32 {
    1
}

/// Container with only the archive at `path`, 0 when it is not an archive.
#[no_mangle]
pub unsafe extern "C" fn cpr_OpenArchive(path: *const u8) -> u32 {
    let c = arc_CreateContainerEx(path, 0);
    if arc_AppendArchive(c, path) == 0 {
        arc_ReleaseContainer(c);
        return 0;
    }
    c
}

#[no_mangle]
pub unsafe extern "C" fn cpr_OpenArchiveRO(path: *const u8) -> u32 {
    cpr_OpenArchive(path)
}

#[no_mangle]
pub unsafe extern "C" fn cpr_CloseArchive(container: u32) {
    arc_ReleaseContainer(container)
}

#[no_mangle]
pub unsafe extern "C" fn cpr_IsArchive(path: *const u8) -> u32 {
    open_archive(path).is_some() as u32
}

#[no_mangle]
pub unsafe extern "C" fn cpr_IsPresent(container: u32, name: *const u8) -> u32 {
    arc_Exists(container, name)
}

#[no_mangle]
pub unsafe extern "C" fn cpr_CloseFile(h: u32) {
    arc_ReleaseFile(h)
}

#[no_mangle]
pub unsafe extern "C" fn cpr_GetFileLength(h: u32) -> i32 {
    arc_FileLength(h)
}

#[no_mangle]
pub unsafe extern "C" fn cpr_ReadFromFile(h: u32, buf: *mut u8, n: i32) -> i32 {
    arc_Read(h, buf, n)
}

/// `whence` 0 = from the start, 1 = from the position, 2 = from the end; returns the position.
#[no_mangle]
pub unsafe extern "C" fn cpr_SeekFile(h: u32, offset: i32, whence: i32) -> i32 {
    // the original does not check the handle here
    let Some(f) = (h != 0).then(|| lock(&FILES).get(&h).cloned()).flatten() else {
        return -1;
    };
    match whence {
        0 => {
            f.seek(offset);
        }
        1 => {
            f.seek(f.pos().wrapping_add(offset));
        }
        2 => {
            f.seek((f.len as i32).wrapping_add(offset));
        }
        _ => {}
    }
    f.pos()
}

/// The writer of the original, stubbed out in the shipped builds: fails.
macro_rules! stub {
    ($($name:ident),*) => {$(
        #[no_mangle]
        pub extern "C" fn $name() -> u32 {
            0
        }
    )*};
}

stub!(
    cpr_AddFile,
    cpr_CreateArchive,
    cpr_CreateDirectory,
    cpr_DumpArchiveContents,
    cpr_FindFirstFile,
    cpr_FindNextFile,
    cpr_GetCurrentDirectory,
    cpr_ReOrganize,
    cpr_SetCurrentDirectory,
    cpr_DeleteFile,
    cpr_FindClose,
    cpr_RemoveDirectory
);
