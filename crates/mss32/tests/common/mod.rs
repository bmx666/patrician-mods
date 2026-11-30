//! Helpers of the tests: a fake ASI codec registered with the RIB registry (as a `Win32\*.asi` does from its
//! `DllMain`), test sounds.
#![allow(dead_code)]

use core::ffi::c_void;
use mss32::asi::Fetch;
use mss32::rib::{self, Entry, ATTRIBUTE, DEC, FUNCTION};
use mss32::wav::Pcm;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Fake format: "FAKE", rate u32, channels u16, then 16-bit PCM. Files `*.FAKE` / `*.FAK2`.
pub const HEADER: usize = 10;

pub fn fake_image(pcm: &Pcm) -> Vec<u8> {
    let mut v = b"FAKE".to_vec();
    v.extend_from_slice(&pcm.rate.to_le_bytes());
    v.extend_from_slice(&(pcm.channels as u16).to_le_bytes());
    for s in &pcm.data {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

pub static OPENS: AtomicUsize = AtomicUsize::new(0);
pub static CLOSES: AtomicUsize = AtomicUsize::new(0);
pub static STARTS: AtomicUsize = AtomicUsize::new(0);

struct FakeStream {
    fetch: Fetch,
    user: u32,
    rate: i32,
    channels: i32,
    /// Offset of the next fetch, -1 = go on.
    next: i32,
}

static NAME: &[u8] = b"Fake test codec\0";
static TYPES: &[u8] = b"Fake audio files\0*.FAKE;*.fak2\0\0";

unsafe extern "system" fn query(token: usize) -> usize {
    match token {
        100 => NAME.as_ptr() as usize,
        101 => TYPES.as_ptr() as usize,
        _ => 0,
    }
}

unsafe extern "system" fn startup() -> i32 {
    STARTS.fetch_add(1, Ordering::SeqCst);
    0
}

unsafe extern "system" fn shutdown() -> i32 {
    0
}

unsafe extern "system" fn open(user: u32, fetch: Fetch, _total: u32) -> *mut c_void {
    let mut h = [0u8; HEADER];
    if fetch(user, h.as_mut_ptr(), HEADER as i32, 0) != HEADER as i32 || &h[..4] != b"FAKE" {
        return core::ptr::null_mut();
    }
    OPENS.fetch_add(1, Ordering::SeqCst);
    let rate = i32::from_le_bytes([h[4], h[5], h[6], h[7]]);
    let channels = i32::from(u16::from_le_bytes([h[8], h[9]]));
    Box::into_raw(Box::new(FakeStream { fetch, user, rate, channels, next: -1 })).cast()
}

unsafe extern "system" fn process(s: *mut c_void, buf: *mut u8, bytes: i32) -> i32 {
    let s = &mut *s.cast::<FakeStream>();
    let mut done = 0;
    while done < bytes {
        let n = (s.fetch)(s.user, buf.add(done as usize), bytes - done, s.next);
        s.next = -1;
        if n <= 0 {
            break;
        }
        done += n;
    }
    done
}

unsafe extern "system" fn attribute(s: *mut c_void, token: usize) -> i32 {
    let s = &*s.cast::<FakeStream>();
    match token {
        10 => s.rate,
        11 => s.channels,
        12 => 16,
        13 => s.rate * s.channels * 16,
        _ => -1,
    }
}

/// Offsets are data offsets here (frame aligned); 0 = start of the data.
unsafe extern "system" fn seek(s: *mut c_void, offset: i32) -> i32 {
    let s = &mut *s.cast::<FakeStream>();
    if offset >= 0 {
        let frame = s.channels * 2;
        s.next = HEADER as i32 + offset - offset % frame;
    }
    0
}

unsafe extern "system" fn close(s: *mut c_void) -> i32 {
    drop(Box::from_raw(s.cast::<FakeStream>()));
    CLOSES.fetch_add(1, Ordering::SeqCst);
    0
}

fn func(name: &'static [u8], f: usize) -> Entry {
    Entry { ty: FUNCTION, name: name.as_ptr(), token: f, subtype: 0 }
}

fn attr(name: &'static [u8], token: usize) -> Entry {
    Entry { ty: ATTRIBUTE, name: name.as_ptr(), token, subtype: DEC }
}

/// Registers the fake codec once (as its `DllMain` would); its provider.
pub fn register_fake() -> u32 {
    static PROVIDER: OnceLock<u32> = OnceLock::new();
    *PROVIDER.get_or_init(|| {
        let p = rib::new_provider();
        let codec = [
            func(b"PROVIDER_query_attribute\0", query as *const () as usize),
            attr(b"Name\0", 100),
            attr(b"Input file types\0", 101),
            func(b"ASI_startup\0", startup as *const () as usize),
            func(b"ASI_shutdown\0", shutdown as *const () as usize),
        ];
        let stream = [
            func(b"ASI_stream_open\0", open as *const () as usize),
            func(b"ASI_stream_process\0", process as *const () as usize),
            func(b"ASI_stream_attribute\0", attribute as *const () as usize),
            func(b"ASI_stream_seek\0", seek as *const () as usize),
            func(b"ASI_stream_close\0", close as *const () as usize),
            attr(b"Input bit rate\0", 13),
            attr(b"Output sample rate\0", 10),
            attr(b"Output channels\0", 11),
            attr(b"Output sample width\0", 12),
        ];
        unsafe {
            rib::register(p, b"ASI codec\0".as_ptr(), codec.len() as i32, codec.as_ptr());
            rib::register(p, b"ASI stream\0".as_ptr(), stream.len() as i32, stream.as_ptr());
        }
        p
    })
}

/// A sine of `hz` at `amp`, `ms` long; stereo: right = left / 2.
pub fn tone(rate: u32, channels: usize, hz: f64, amp: f64, ms: u32) -> Pcm {
    let frames = (u64::from(rate) * u64::from(ms) / 1000) as usize;
    let mut data = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let v = (2.0 * core::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin() * amp;
        data.push(v.round() as i16);
        if channels == 2 {
            data.push((v / 2.0).round() as i16);
        }
    }
    Pcm { rate, channels, data }
}

/// A ramp 0, 1, 2, ... (mono), to follow positions exactly.
pub fn ramp(rate: u32, frames: usize) -> Pcm {
    Pcm { rate, channels: 1, data: (0..frames).map(|i| (i % 30000) as i16).collect() }
}

/// Peak of one channel of 16-bit stereo.
pub fn peak(stereo: &[i16], ch: usize) -> i32 {
    stereo.chunks_exact(2).map(|s| i32::from(s[ch]).abs()).max().unwrap_or(0)
}
