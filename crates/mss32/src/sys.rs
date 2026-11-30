//! Windows side: waveOut output thread, ANSI file names, the Miles heap, codec DLL loading.
//!
//! Output: `waveOutOpen(WAVE_MAPPER, format, event)`, [`BUFFERS`] buffers of [`BUFFER_MS`] ms. A thread (priority
//! highest) waits on the event and refills every buffer the device has played with the mix (`mix` callback, run
//! under the DLL lock), then queues it again. Latency about BUFFERS * BUFFER_MS.

use core::ffi::c_void;
use std::ffi::CStr;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

type Handle = *mut c_void;

// passed to the system only
#[allow(dead_code)]
#[repr(C)]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    avg_bytes: u32,
    block_align: u16,
    bits: u16,
    extra: u16,
}

#[allow(dead_code)]
#[repr(C)]
struct WaveHdr {
    data: *mut u8,
    length: u32,
    recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: *mut WaveHdr,
    reserved: usize,
}

const WAVE_MAPPER: u32 = u32::MAX;
const CALLBACK_EVENT: u32 = 0x0005_0000;
const WHDR_DONE: u32 = 1;
const WAIT_MS: u32 = 100;
const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 1;
const OPEN_EXISTING: u32 = 3;
const INVALID: Handle = usize::MAX as Handle;
const THREAD_PRIORITY_HIGHEST: i32 = 2;

#[link(name = "winmm")]
extern "system" {
    fn waveOutOpen(
        out: *mut Handle,
        device: u32,
        format: *const WaveFormat,
        callback: usize,
        inst: usize,
        flags: u32,
    ) -> u32;
    fn waveOutPrepareHeader(out: Handle, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutUnprepareHeader(out: Handle, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutWrite(out: Handle, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutReset(out: Handle) -> u32;
    fn waveOutClose(out: Handle) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(attributes: *mut c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetCurrentThread() -> Handle;
    fn SetThreadPriority(thread: Handle, priority: i32) -> i32;
    fn CreateFileA(
        name: *const u8,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn GetProcessHeap() -> Handle;
    fn HeapAlloc(heap: Handle, flags: u32, bytes: usize) -> *mut c_void;
    fn HeapFree(heap: Handle, flags: u32, mem: *mut c_void) -> i32;
    fn LoadLibraryA(name: *const u8) -> Handle;
    fn FreeLibrary(module: Handle) -> i32;
}

/// Buffers queued at the device.
pub const BUFFERS: usize = 4;
/// Length of one buffer.
pub const BUFFER_MS: u32 = 25;

/// An open output device and its thread.
pub struct Output {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct Device(Handle);
// The device handle is used by the output thread only once opened.
unsafe impl Send for Device {}

impl Output {
    /// Opens the default device with this format; `mix` fills 16-bit stereo frames. Err = the waveOut error.
    pub fn open(rate: u32, channels: u16, bits: u16, mix: fn(&mut [i16])) -> Result<Output, u32> {
        let block = channels * bits / 8;
        let format = WaveFormat {
            tag: 1,
            channels,
            rate,
            avg_bytes: rate * u32::from(block),
            block_align: block,
            bits,
            extra: 0,
        };
        let event = unsafe { CreateEventW(core::ptr::null_mut(), 0, 0, core::ptr::null()) };
        if event.is_null() {
            return Err(1);
        }
        let mut device: Handle = core::ptr::null_mut();
        let r = unsafe { waveOutOpen(&mut device, WAVE_MAPPER, &format, event as usize, 0, CALLBACK_EVENT) };
        if r != 0 {
            unsafe { CloseHandle(event) };
            return Err(r);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (device, event) = (Device(device), Device(event));
        let frames = (rate * BUFFER_MS / 1000).max(64) as usize;
        let thread = std::thread::Builder::new()
            .name("mss32 output".into())
            .spawn(move || unsafe { run(device, event, frames, channels, bits, mix, flag) })
            .map_err(|_| 1u32)?;
        Ok(Output { stop, thread: Some(thread) })
    }

    /// Stops the thread (it resets and closes the device).
    pub fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn run(
    device: Device,
    event: Device,
    frames: usize,
    channels: u16,
    bits: u16,
    mix: fn(&mut [i16]),
    stop: Arc<AtomicBool>,
) {
    let (out, event) = (device.0, event.0);
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let bytes = frames * usize::from(channels * bits / 8);
    let mut data: Vec<Vec<u8>> = (0..BUFFERS).map(|_| vec![0u8; bytes]).collect();
    let mut hdrs: Box<[WaveHdr]> = data
        .iter_mut()
        .map(|d| WaveHdr {
            data: d.as_mut_ptr(),
            length: bytes as u32,
            recorded: 0,
            user: 0,
            flags: 0,
            loops: 0,
            next: core::ptr::null_mut(),
            reserved: 0,
        })
        .collect();
    let size = core::mem::size_of::<WaveHdr>() as u32;
    let mut stereo = vec![0i16; frames * 2];
    let mut bytes_out = Vec::with_capacity(bytes);
    let mut fill = |h: &mut WaveHdr| {
        mix(&mut stereo);
        crate::mixer::convert(&stereo, channels, bits, &mut bytes_out);
        let n = bytes_out.len().min(h.length as usize);
        core::ptr::copy_nonoverlapping(bytes_out.as_ptr(), h.data, n);
    };
    for h in hdrs.iter_mut() {
        waveOutPrepareHeader(out, h, size);
        fill(h);
        waveOutWrite(out, h, size);
    }
    while !stop.load(Ordering::SeqCst) {
        WaitForSingleObject(event, WAIT_MS);
        for h in hdrs.iter_mut() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            // written by the device
            if core::ptr::read_volatile(&h.flags) & WHDR_DONE != 0 {
                fill(h);
                h.flags &= !WHDR_DONE;
                waveOutWrite(out, h, size);
            }
        }
    }
    waveOutReset(out);
    for h in hdrs.iter_mut() {
        waveOutUnprepareHeader(out, h, size);
    }
    waveOutClose(out);
    CloseHandle(event);
    drop(data);
}

/// Opens a file named by an ANSI path (as the game passes it), for reading.
pub fn open_file(name: &CStr) -> Option<std::fs::File> {
    let null = core::ptr::null_mut();
    let h = unsafe { CreateFileA(name.as_ptr().cast(), GENERIC_READ, FILE_SHARE_READ, null, OPEN_EXISTING, 0, null) };
    if h == INVALID || h.is_null() {
        return None;
    }
    Some(unsafe { std::fs::File::from_raw_handle(h) })
}

/// Whole file (`AIL_file_read`).
pub fn read_file(name: &CStr) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = open_file(name)?;
    let mut v = Vec::new();
    f.read_to_end(&mut v).ok()?;
    Some(v)
}

/// `AIL_mem_alloc_lock`.
pub fn alloc(bytes: usize) -> *mut c_void {
    unsafe { HeapAlloc(GetProcessHeap(), 0, bytes.max(1)) }
}

/// `AIL_mem_free_lock`.
pub fn free(mem: *mut c_void) {
    if !mem.is_null() {
        unsafe { HeapFree(GetProcessHeap(), 0, mem) };
    }
}

/// A loaded codec DLL.
pub struct Module(Handle);
unsafe impl Send for Module {}

/// Loads every `*.asi` of `dir` (relative to the current directory), each with its own provider handle
/// (`_RIB_provider_library_handle@0` during its `DllMain`). Names, sorted.
pub fn load_codecs(dir: &str) -> (Vec<Module>, Vec<String>) {
    let mut names: Vec<String> = match std::fs::read_dir(if dir.is_empty() { "." } else { dir }) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.to_ascii_lowercase().ends_with(".asi"))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    let mut modules = Vec::new();
    let mut loaded = Vec::new();
    for n in names {
        let path = if dir.is_empty() { n.clone() } else { format!("{}\\{}", dir.trim_end_matches(['\\', '/']), n) };
        let Ok(c) = std::ffi::CString::new(path) else { continue };
        crate::rib::set_loading(crate::rib::new_provider());
        let m = unsafe { LoadLibraryA(c.as_ptr().cast()) };
        crate::rib::set_loading(0);
        if !m.is_null() {
            modules.push(Module(m));
            loaded.push(n);
        }
    }
    (modules, loaded)
}

/// Unloads codec DLLs (their `DllMain` unregisters).
pub fn unload_codecs(modules: Vec<Module>) {
    for m in modules {
        unsafe { FreeLibrary(m.0) };
    }
}
