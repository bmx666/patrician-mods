//! Host of the ASI codecs (`Win32\*.asi`): what Miles does with them.
//!
//! - Every `*.asi` of the redist directory is loaded at `AIL_startup` (Windows: `sys`); its `DllMain` registers
//!   "ASI codec" and "ASI stream" ([`crate::rib`]). [`Codec::from_provider`] resolves the entries by name.
//! - A file is decoded by the codec whose "Input file types" pattern ends with the file's extension, ignoring
//!   case (Mss32 `RIB_find_file_provider`): `*.MP3` -> `Mp3dec.asi`, `*.AAC` -> `Aacdec.asi` (crates/asi*).
//! - Input: the fetch callback reads the file (or a memory image) at the offset the codec asks for (-1 = go
//!   on). It returns 0 only at the end of the data: the codec decodes to the true end (the Miles limits of
//!   spec/codecs.md §3 come from Miles' fetch, which serves one buffer at a time; they do not apply here).
//! - The end: `ASI_stream_process` gives fewer bytes than asked for.
//! - Length (`AIL_stream_ms_position` total), as Miles: file bytes * 8000 / "Input bit rate" (read at open).
//!   Seek to ms: byte offset ms * bit rate / 8000, `ASI_stream_seek(offset)`; loop: `ASI_stream_seek(0)`.
//!
//! All codec functions are `__stdcall`. The fetch callback does not use its `user` value: the source is the one
//! of the call in progress on this thread (codecs fetch only from inside open / process).

use crate::mixer::Feed;
use crate::rib::{self, Item, Provider, ATTRIBUTE, FUNCTION};
use crate::wav::Pcm;
use core::ffi::c_void;
use std::cell::Cell;
use std::ffi::CStr;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

/// Miles input callback: `bytes` bytes into `dest`, from `offset` (-1 = sequential). Returns the bytes read.
pub type Fetch = unsafe extern "system" fn(user: u32, dest: *mut u8, bytes: i32, offset: i32) -> i32;
pub type Query = unsafe extern "system" fn(token: usize) -> usize;
pub type Startup = unsafe extern "system" fn() -> i32;
pub type Open = unsafe extern "system" fn(user: u32, fetch: Fetch, total: u32) -> *mut c_void;
pub type Process = unsafe extern "system" fn(stream: *mut c_void, buf: *mut u8, bytes: i32) -> i32;
pub type Attribute = unsafe extern "system" fn(stream: *mut c_void, token: usize) -> i32;
pub type SeekFn = unsafe extern "system" fn(stream: *mut c_void, offset: i32) -> i32;
pub type Close = unsafe extern "system" fn(stream: *mut c_void) -> i32;

/// Bytes a codec reads: a file or a memory image.
pub enum Source {
    Memory { data: Vec<u8>, pos: usize },
    File { file: std::fs::File, len: u64, pos: u64 },
}

impl Source {
    pub fn memory(data: Vec<u8>) -> Self {
        Self::Memory { data, pos: 0 }
    }

    pub fn file(file: std::fs::File) -> Option<Self> {
        let len = file.metadata().ok()?.len();
        Some(Self::File { file, len, pos: 0 })
    }

    pub fn len(&self) -> u64 {
        match self {
            Self::Memory { data, .. } => data.len() as u64,
            Self::File { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads at `offset` (None = where the last read ended); fills `dest` unless the data ends.
    pub fn read_at(&mut self, offset: Option<u64>, dest: &mut [u8]) -> usize {
        match self {
            Self::Memory { data, pos } => {
                if let Some(o) = offset {
                    *pos = (o as usize).min(data.len());
                }
                let n = dest.len().min(data.len() - *pos);
                dest[..n].copy_from_slice(&data[*pos..*pos + n]);
                *pos += n;
                n
            }
            Self::File { file, len, pos } => {
                if let Some(o) = offset {
                    let o = o.min(*len);
                    if file.seek(SeekFrom::Start(o)).is_err() {
                        return 0;
                    }
                    *pos = o;
                }
                let mut done = 0;
                while done < dest.len() {
                    match file.read(&mut dest[done..]) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                *pos += done as u64;
                done
            }
        }
    }
}

thread_local! {
    static CURRENT: Cell<*mut Source> = const { Cell::new(core::ptr::null_mut()) };
}

/// Runs a codec call with `source` as the input of the fetch callback.
fn with_source<R>(source: &mut Source, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|c| c.replace(source));
    let r = f();
    CURRENT.with(|c| c.set(previous));
    r
}

unsafe extern "system" fn fetch(_user: u32, dest: *mut u8, bytes: i32, offset: i32) -> i32 {
    let source = CURRENT.with(|c| c.get());
    if source.is_null() || dest.is_null() || bytes <= 0 {
        return 0;
    }
    let dest = core::slice::from_raw_parts_mut(dest, bytes as usize);
    (*source).read_at(u64::try_from(offset).ok(), dest) as i32
}

/// One codec provider.
pub struct Codec {
    pub provider: Provider,
    pub name: String,
    /// Upper case patterns of "Input file types" (`*.MP3`).
    pub patterns: Vec<String>,
    open: Open,
    process: Process,
    attribute: Attribute,
    seek: SeekFn,
    close: Close,
    shutdown: Option<Startup>,
    rate: usize,
    channels: usize,
    width: usize,
    bitrate: usize,
}

/// Function pointer from a token.
unsafe fn function<T: Copy>(token: usize) -> T {
    debug_assert_eq!(core::mem::size_of::<T>(), core::mem::size_of::<usize>());
    core::mem::transmute_copy(&token)
}

unsafe fn c_text(p: *const u8) -> String {
    CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
}

/// "Input file types": pairs of description and patterns (`;` separated), each NUL-terminated, then NUL.
unsafe fn patterns(mut p: *const u8) -> Vec<String> {
    let mut v = Vec::new();
    if p.is_null() {
        return v;
    }
    for _ in 0..16 {
        let desc = CStr::from_ptr(p.cast());
        if desc.to_bytes().is_empty() {
            break;
        }
        p = p.add(desc.to_bytes().len() + 1);
        let pat = CStr::from_ptr(p.cast());
        p = p.add(pat.to_bytes().len() + 1);
        for one in pat.to_string_lossy().split(';') {
            let one = one.trim().to_ascii_uppercase();
            if !one.is_empty() {
                v.push(one);
            }
        }
    }
    v
}

impl Codec {
    /// The codec a provider registered; `ASI_startup` called. None = no complete "ASI codec" / "ASI stream".
    pub fn from_provider(provider: Provider) -> Option<Self> {
        let codec = rib::interface(provider, "ASI codec")?;
        let stream = rib::interface(provider, "ASI stream")?;
        let f = |items: &[Item], name: &str| rib::token(items, FUNCTION, name).filter(|&t| t != 0);
        let a = |name: &str| rib::token(&stream, ATTRIBUTE, name);
        unsafe {
            let query: Query = function(f(&codec, "PROVIDER_query_attribute")?);
            let name = rib::token(&codec, ATTRIBUTE, "Name").map(|t| query(t) as *const u8);
            let name = name.filter(|p| !p.is_null()).map(|p| c_text(p)).unwrap_or_default();
            let types = query(rib::token(&codec, ATTRIBUTE, "Input file types")?) as *const u8;
            let patterns = patterns(types);
            if let Some(t) = f(&codec, "ASI_startup") {
                let startup: Startup = function(t);
                startup();
            }
            Some(Self {
                provider,
                name,
                patterns,
                open: function(f(&stream, "ASI_stream_open")?),
                process: function(f(&stream, "ASI_stream_process")?),
                attribute: function(f(&stream, "ASI_stream_attribute")?),
                seek: function(f(&stream, "ASI_stream_seek")?),
                close: function(f(&stream, "ASI_stream_close")?),
                shutdown: f(&codec, "ASI_shutdown").map(|t| function(t)),
                rate: a("Output sample rate")?,
                channels: a("Output channels")?,
                width: a("Output sample width")?,
                bitrate: a("Input bit rate")?,
            })
        }
    }

    /// Codecs of every provider with an "ASI codec" interface.
    pub fn all() -> Vec<Arc<Codec>> {
        rib::providers("ASI codec").into_iter().filter_map(Codec::from_provider).map(Arc::new).collect()
    }

    /// Decodes files named `file` (pattern ends with its extension, case ignored).
    pub fn matches(&self, file: &str) -> bool {
        let Some(dot) = file.rfind('.') else { return false };
        let ext = file[dot..].to_ascii_uppercase();
        ext.len() > 1 && self.patterns.iter().any(|p| p.ends_with(&ext))
    }

    /// `ASI_shutdown` (at `AIL_shutdown`).
    pub fn shutdown(&self) {
        if let Some(f) = self.shutdown {
            unsafe {
                f();
            }
        }
    }
}

/// First codec for `file`.
pub fn find(codecs: &[Arc<Codec>], file: &str) -> Option<Arc<Codec>> {
    codecs.iter().find(|c| c.matches(file)).cloned()
}

/// One open codec stream.
pub struct AsiFeed {
    codec: Arc<Codec>,
    source: Box<Source>,
    handle: *mut c_void,
    rate: u32,
    channels: usize,
    bitrate: u64,
    total: u64,
    end: bool,
    buf: Vec<u8>,
}

// The codec stream belongs to this feed alone; it is used by one thread at a time (under the DLL lock).
unsafe impl Send for AsiFeed {}

impl AsiFeed {
    /// `ASI_stream_open` on `source`. None = the codec refuses it, or output other than 16-bit mono / stereo.
    pub fn open(codec: Arc<Codec>, source: Source) -> Option<Self> {
        let mut source = Box::new(source);
        let total = source.len();
        let size = total.min(u64::from(u32::MAX)) as u32;
        let handle = with_source(&mut source, || unsafe { (codec.open)(0, fetch, size) });
        if handle.is_null() {
            return None;
        }
        let attr = |t: usize| unsafe { (codec.attribute)(handle, t) };
        let rate = attr(codec.rate);
        let channels = attr(codec.channels);
        let width = attr(codec.width);
        let bitrate = attr(codec.bitrate);
        let feed = Self {
            codec: codec.clone(),
            source,
            handle,
            rate: rate.max(0) as u32,
            channels: channels.max(0) as usize,
            bitrate: bitrate.max(0) as u64,
            total,
            end: false,
            buf: Vec::new(),
        };
        if rate <= 0 || !(1..=2).contains(&channels) || width != 16 {
            return None; // closed by drop
        }
        Some(feed)
    }

    fn seek_to(&mut self, offset: u64) {
        let (seek, handle) = (self.codec.seek, self.handle);
        let offset = offset.min(self.total).min(i32::MAX as u64) as i32;
        with_source(&mut self.source, || unsafe { seek(handle, offset) });
        self.end = false;
    }
}

impl Drop for AsiFeed {
    fn drop(&mut self) {
        let (close, handle) = (self.codec.close, self.handle);
        with_source(&mut self.source, || unsafe { close(handle) });
    }
}

impl Feed for AsiFeed {
    fn rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn read(&mut self, out: &mut Vec<i16>, frames: usize) -> usize {
        if self.end || frames == 0 {
            return 0;
        }
        let frame_bytes = self.channels * 2;
        let want = frames * frame_bytes;
        self.buf.resize(want, 0);
        let (process, handle, buf) = (self.codec.process, self.handle, self.buf.as_mut_ptr());
        let got = with_source(&mut self.source, || unsafe { process(handle, buf, want as i32) });
        let got = (got.max(0) as usize).min(want);
        if got < want {
            self.end = true;
        }
        let n = got / frame_bytes;
        out.extend(self.buf[..n * frame_bytes].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
        n
    }

    fn rewind(&mut self) -> bool {
        self.seek_to(0);
        true
    }

    fn seek_ms(&mut self, ms: u32) -> bool {
        self.seek_to(u64::from(ms) * self.bitrate / 8000);
        true
    }

    fn length_ms(&self) -> u32 {
        if self.bitrate == 0 {
            0
        } else {
            (self.total * 8000 / self.bitrate).min(i32::MAX as u64) as u32
        }
    }
}

/// Most samples a whole decode keeps (about 6 minutes of 44.1 kHz stereo).
const MAX_SAMPLES: usize = 32 << 20;

/// Decodes a whole image (`AIL_set_named_sample_file` of a non-WAV file).
pub fn decode_all(codec: Arc<Codec>, image: Vec<u8>) -> Option<Pcm> {
    let mut feed = AsiFeed::open(codec, Source::memory(image))?;
    let mut data = Vec::new();
    while data.len() < MAX_SAMPLES && feed.read(&mut data, 4096) > 0 {}
    (!data.is_empty()).then(|| Pcm { rate: feed.rate, channels: feed.channels, data })
}
