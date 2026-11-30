//! The exports: the 43 `AIL_*` functions both games import (`__stdcall`, decorated names `_AIL_x@N`), and what
//! the codec DLLs import (`_RIB_provider_library_handle@0`, `RIB_register_interface`,
//! `RIB_unregister_interface`, `_AIL_mem_alloc_lock@4`, `_AIL_mem_free_lock@4`, `_AIL_MMX_available@0`).
//!
//! Each export is a jump thunk (C symbol = the exact export name, as `crates/winmm`) to a `__stdcall` body,
//! which pops the arguments itself.
//!
//! Locks: [`STATE`] (the DLL state; the output thread takes it to mix), [`OUTPUT`] (the device). The output is
//! closed with neither held by the caller (its thread needs [`STATE`]); voices are dropped after unlocking
//! (closing a codec stream may take time).

use crate::api::{State, DRIVER, FILTER};
use crate::asi::{Codec, Source};
use crate::filter;
use crate::rib::{self, Entry};
use crate::sys::{self, Module, Output};
use crate::wav;
use core::ffi::c_void;
use std::ffi::CStr;
use std::sync::{Arc, Mutex, MutexGuard};

static STATE: Mutex<State> = Mutex::new(State::new());
static OUTPUT: Mutex<Option<Output>> = Mutex::new(None);
static MODULES: Mutex<Vec<Module>> = Mutex::new(Vec::new());
static TEXTS: Mutex<Texts> = Mutex::new(Texts { error: [0; 256], redist: [0; 260], previous: [0; 260] });

/// Strings handed to the game (stay valid until the next call that changes them).
struct Texts {
    error: [u8; 256],
    redist: [u8; 260],
    previous: [u8; 260],
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn state() -> MutexGuard<'static, State> {
    lock(&STATE)
}

const TAG: &str = "mss32";

unsafe fn text(p: *const u8) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
    }
}

unsafe fn put<T>(p: *mut T, v: T) {
    if !p.is_null() {
        p.write_unaligned(v);
    }
}

// ---- HSTREAM ----

/// What the game holds as `HSTREAM`: the stream's sample at +0xC (read by both games before
/// `AIL_set_sample_processor`, e.g. P2 0x43da12, P3 0x44239d), as in the Miles 6 stream structure.
#[allow(dead_code)]
#[repr(C)]
struct StreamBlock {
    reserved: [u32; 3],
    sample: u32,
    magic: u32,
}

const MAGIC: u32 = 0x4D53_5354;

/// The sample of a stream handle; 0 = not one of ours.
unsafe fn stream_of(h: *mut StreamBlock) -> u32 {
    match h.as_ref() {
        Some(b) if b.magic == MAGIC => b.sample,
        _ => 0,
    }
}

// ---- system ----

unsafe extern "system" fn set_redist_directory(dir: *const u8) -> *const u8 {
    let mut t = lock(&TEXTS);
    let t = &mut *t;
    t.previous = t.redist;
    let new = if dir.is_null() { Vec::new() } else { CStr::from_ptr(dir.cast()).to_bytes().to_vec() };
    let n = new.len().min(t.redist.len() - 1);
    t.redist = [0; 260];
    t.redist[..n].copy_from_slice(&new[..n]);
    state().redist = String::from_utf8_lossy(&new[..n]).into_owned();
    t.previous.as_ptr()
}

unsafe extern "system" fn startup() -> i32 {
    let dir = {
        let mut s = state();
        if s.started {
            return 1;
        }
        s.started = true;
        s.redist.clone()
    };
    let (modules, names) = sys::load_codecs(&dir);
    let codecs = Codec::all();
    pcore::log!(
        TAG,
        "startup: {} codec DLL(s) in \"{}\" ({}), decoders: {}",
        names.len(),
        dir,
        names.join(", "),
        codecs.iter().map(|c| format!("{} {}", c.name, c.patterns.join(";"))).collect::<Vec<_>>().join(", ")
    );
    lock(&MODULES).extend(modules);
    state().codecs = codecs;
    1
}

unsafe extern "system" fn shutdown() {
    close_output();
    let (voices, codecs) = {
        let mut s = state();
        let voices = s.close_driver(DRIVER);
        s.started = false;
        (voices, core::mem::take(&mut s.codecs))
    };
    drop(voices);
    for c in &codecs {
        c.shutdown();
    }
    drop(codecs);
    let modules = core::mem::take(&mut *lock(&MODULES));
    sys::unload_codecs(modules);
}

unsafe extern "system" fn last_error() -> *const u8 {
    let error = state().error.clone();
    let mut t = lock(&TEXTS);
    let n = error.iter().position(|&b| b == 0).unwrap_or(error.len()).min(t.error.len() - 1);
    t.error = [0; 256];
    t.error[..n].copy_from_slice(&error[..n]);
    t.error.as_ptr()
}

unsafe extern "system" fn set_preference(number: u32, value: i32) -> i32 {
    state().set_preference(number, value)
}

unsafe extern "system" fn get_preference(number: u32) -> i32 {
    state().preference(number)
}

unsafe extern "system" fn mem_alloc_lock(bytes: u32) -> *mut c_void {
    sys::alloc(bytes as usize)
}

unsafe extern "system" fn mem_free_lock(mem: *mut c_void) {
    sys::free(mem)
}

/// `AIL_file_read(name, dest)`: the whole file into `dest`, or into new Miles memory when `dest` is null.
unsafe extern "system" fn file_read(name: *const u8, dest: *mut c_void) -> *mut c_void {
    if name.is_null() {
        return core::ptr::null_mut();
    }
    let Some(data) = sys::read_file(CStr::from_ptr(name.cast())) else {
        state().set_error("File not found");
        return core::ptr::null_mut();
    };
    let to = if dest.is_null() { sys::alloc(data.len()) } else { dest };
    if !to.is_null() {
        core::ptr::copy_nonoverlapping(data.as_ptr(), to.cast::<u8>(), data.len());
    }
    to
}

unsafe extern "system" fn mmx_available() -> i32 {
    1
}

// ---- driver ----

/// PCMWAVEFORMAT of the game.
#[allow(dead_code)]
#[repr(C)]
struct PcmFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    avg_bytes: u32,
    block_align: u16,
    bits: u16,
}

fn mix(out: &mut [i16]) {
    state().mix(out);
}

fn close_output() {
    let output = lock(&OUTPUT).take();
    if let Some(o) = output {
        o.close();
    }
}

/// `AIL_waveOutOpen(&dig, &hwaveout, device, format)`: 0 = open.
unsafe extern "system" fn wave_out_open(
    dig: *mut u32,
    wave: *mut *mut c_void,
    _device: i32,
    format: *const PcmFormat,
) -> i32 {
    put(dig, 0);
    put(wave, core::ptr::null_mut());
    let Some(f) = format.as_ref() else { return crate::api::ERR_BADFORMAT };
    let (rate, channels, bits) = (f.rate, f.channels, f.bits);
    {
        let mut s = state();
        if s.driver.is_some() {
            s.set_error("Driver already open");
            return crate::api::ERR_ALLOCATED;
        }
        if f.tag != 1 || !State::format_ok(rate, channels, bits) {
            s.set_error("Unsupported output format");
            return crate::api::ERR_BADFORMAT;
        }
    }
    let output = match Output::open(rate, channels, bits, mix) {
        Ok(o) => o,
        Err(e) => {
            pcore::log!(TAG, "waveOutOpen {rate} Hz {bits} bit {channels} ch failed: {e}");
            state().set_error("waveOutOpen failed");
            return e as i32;
        }
    };
    let opened = state().open_driver(rate, channels, bits);
    match opened {
        Ok(h) => {
            pcore::log!(TAG, "output: waveOut {rate} Hz {bits} bit {channels} ch");
            *lock(&OUTPUT) = Some(output);
            put(dig, h);
            0
        }
        Err(e) => {
            output.close();
            e
        }
    }
}

unsafe extern "system" fn wave_out_close(dig: u32) {
    if dig != DRIVER {
        return;
    }
    close_output();
    let voices = state().close_driver(dig);
    drop(voices);
}

unsafe extern "system" fn digital_configuration(dig: u32, rate: *mut i32, format: *mut i32, name: *mut u8) {
    let s = state();
    let Some(d) = s.driver(dig) else { return };
    put(rate, d.rate as i32);
    put(format, crate::api::dig_format(d.channels, d.bits));
    if !name.is_null() {
        core::ptr::copy_nonoverlapping(crate::api::DEVICE_NAME.as_ptr(), name, crate::api::DEVICE_NAME.len());
    }
}

unsafe extern "system" fn set_digital_master_volume(dig: u32, volume: i32) {
    state().set_master_volume(dig, volume)
}

// ---- samples ----

unsafe extern "system" fn allocate_sample_handle(dig: u32) -> u32 {
    state().allocate_sample(dig)
}

unsafe extern "system" fn release_sample_handle(s: u32) {
    let voice = state().release_sample(s);
    drop(voice);
}

unsafe extern "system" fn init_sample(s: u32) {
    state().init_sample(s)
}

/// `AIL_set_sample_file(S, image, block)`: a WAV image (size from its RIFF header). 1 = set.
unsafe extern "system" fn set_sample_file(s: u32, image: *const u8, _block: i32) -> i32 {
    let pcm = if image.is_null() {
        None
    } else {
        wav::riff_len(core::slice::from_raw_parts(image, 8))
            .and_then(|len| wav::decode(core::slice::from_raw_parts(image, len)))
    };
    state().set_sample_pcm(s, pcm)
}

/// `AIL_set_named_sample_file(S, name, image, size, block)`: WAV, or decoded by the codec of `name`'s extension.
unsafe extern "system" fn set_named_sample_file(
    s: u32,
    name: *const u8,
    image: *const u8,
    size: i32,
    _block: i32,
) -> i32 {
    let pcm = if image.is_null() || size <= 0 {
        None
    } else {
        let codecs: Vec<Arc<Codec>> = state().codecs.clone();
        State::decode_image(&codecs, &text(name), core::slice::from_raw_parts(image, size as usize))
    };
    state().set_sample_pcm(s, pcm)
}

unsafe extern "system" fn start_sample(s: u32) {
    state().start_sample(s)
}

unsafe extern "system" fn stop_sample(s: u32) {
    state().stop_sample(s)
}

unsafe extern "system" fn end_sample(s: u32) {
    state().end_sample(s)
}

unsafe extern "system" fn sample_status(s: u32) -> u32 {
    state().sample_status(s)
}

unsafe extern "system" fn set_sample_volume(s: u32, volume: i32) {
    state().set_sample_volume(s, volume)
}

unsafe extern "system" fn sample_volume(s: u32) -> i32 {
    state().sample_volume(s)
}

unsafe extern "system" fn set_sample_pan(s: u32, pan: i32) {
    state().set_sample_pan(s, pan)
}

unsafe extern "system" fn sample_pan(s: u32) -> i32 {
    state().sample_pan(s)
}

unsafe extern "system" fn sample_ms_position(s: u32, total: *mut i32, current: *mut i32) {
    let (t, c) = state().sample_ms(s);
    put(total, t);
    put(current, c);
}

// ---- filter ----

/// `AIL_enumerate_filters(&next, &provider, &name)`: the built-in "LowPass Filter", then the end (0).
unsafe extern "system" fn enumerate_filters(next: *mut u32, provider: *mut u32, name: *mut *const u8) -> i32 {
    if next.is_null() || next.read_unaligned() != 0 {
        return 0;
    }
    put(provider, FILTER);
    put(name, filter::NAME.as_ptr());
    put(next, 1);
    1
}

/// `AIL_open_filter(provider, dig)`: non-zero = open.
unsafe extern "system" fn open_filter(provider: u32, dig: u32) -> u32 {
    u32::from(provider == FILTER && state().driver(dig).is_some())
}

/// `AIL_enumerate_filter_sample_attributes(provider, &next, &entry)`: "Lowpass Cutoff" (float), then the end.
unsafe extern "system" fn enumerate_filter_sample_attributes(
    provider: u32,
    next: *mut u32,
    entry: *mut Entry,
) -> i32 {
    if provider != FILTER || next.is_null() || next.read_unaligned() != 0 {
        return 0;
    }
    put(entry, Entry { ty: rib::ATTRIBUTE, name: filter::CUTOFF_NAME.as_ptr(), token: 0, subtype: rib::FLOAT });
    put(next, 1);
    1
}

unsafe extern "system" fn set_sample_processor(s: u32, stage: i32, provider: u32) -> u32 {
    state().set_sample_processor(s, stage, provider)
}

unsafe extern "system" fn set_filter_sample_preference(s: u32, name: *const u8, value: *const f32) -> i32 {
    if name.is_null() || value.is_null() {
        return -1;
    }
    let name = CStr::from_ptr(name.cast()).to_bytes();
    state().set_filter_preference(s, name, value.read_unaligned())
}

// ---- streams ----

/// `AIL_open_stream(dig, file, buffer size)`: null = no such file / no decoder.
unsafe extern "system" fn open_stream(dig: u32, name: *const u8, _size: i32) -> *mut StreamBlock {
    if name.is_null() {
        return core::ptr::null_mut();
    }
    let codecs = {
        let mut s = state();
        if s.driver(dig).is_none() {
            s.set_error("No driver");
            return core::ptr::null_mut();
        }
        s.codecs.clone()
    };
    let file_name = text(name);
    let Some(source) = sys::open_file(CStr::from_ptr(name.cast())).and_then(Source::file) else {
        state().set_error("File not found");
        return core::ptr::null_mut();
    };
    let Some(feed) = State::stream_feed(&codecs, &file_name, source) else {
        state().set_error("No decoder for the file");
        return core::ptr::null_mut();
    };
    let sample = state().open_stream(dig, feed);
    if sample == 0 {
        return core::ptr::null_mut();
    }
    Box::into_raw(Box::new(StreamBlock { reserved: [0; 3], sample, magic: MAGIC }))
}

unsafe extern "system" fn close_stream(h: *mut StreamBlock) {
    let sample = stream_of(h);
    if sample == 0 {
        return;
    }
    let voice = state().close_stream(sample);
    drop(voice);
    (*h).magic = 0;
    drop(Box::from_raw(h));
}

unsafe extern "system" fn start_stream(h: *mut StreamBlock) {
    state().start_stream(stream_of(h))
}

unsafe extern "system" fn pause_stream(h: *mut StreamBlock, on: i32) {
    state().pause_stream(stream_of(h), on != 0)
}

unsafe extern "system" fn service_stream(_h: *mut StreamBlock, _fillup: i32) {}

unsafe extern "system" fn stream_status(h: *mut StreamBlock) -> i32 {
    state().stream_status(stream_of(h))
}

unsafe extern "system" fn set_stream_volume(h: *mut StreamBlock, volume: i32) {
    state().set_stream_volume(stream_of(h), volume)
}

unsafe extern "system" fn stream_volume(h: *mut StreamBlock) -> i32 {
    state().stream_volume(stream_of(h))
}

unsafe extern "system" fn set_stream_loop_count(h: *mut StreamBlock, count: i32) {
    state().set_stream_loop_count(stream_of(h), count)
}

unsafe extern "system" fn stream_ms_position(h: *mut StreamBlock, total: *mut i32, current: *mut i32) {
    let (t, c) = state().stream_ms(stream_of(h));
    put(total, t);
    put(current, c);
}

unsafe extern "system" fn set_stream_ms_position(h: *mut StreamBlock, ms: i32) {
    state().set_stream_ms(stream_of(h), ms)
}

// ---- RIB ----

unsafe extern "system" fn provider_library_handle() -> u32 {
    rib::library_handle()
}

unsafe extern "system" fn register_interface(
    provider: u32,
    name: *const u8,
    count: i32,
    entries: *const Entry,
) -> i32 {
    rib::register(provider, name, count, entries)
}

unsafe extern "system" fn unregister_interface(
    provider: u32,
    name: *const u8,
    count: i32,
    entries: *const Entry,
) -> i32 {
    rib::unregister(provider, name, count, entries)
}

// ---- export thunks ----

macro_rules! exports {
    ($($name:literal => $thunk:ident => $body:ident,)*) => {
        $(
            #[unsafe(naked)]
            #[export_name = $name]
            pub unsafe extern "C" fn $thunk() {
                core::arch::naked_asm!("jmp {f}", f = sym $body)
            }
        )*
    };
}

exports! {
    "_AIL_allocate_sample_handle@4" => x_allocate_sample_handle => allocate_sample_handle,
    "_AIL_close_stream@4" => x_close_stream => close_stream,
    "_AIL_digital_configuration@16" => x_digital_configuration => digital_configuration,
    "_AIL_end_sample@4" => x_end_sample => end_sample,
    "_AIL_enumerate_filter_sample_attributes@12" => x_enumerate_filter_sample_attributes =>
        enumerate_filter_sample_attributes,
    "_AIL_enumerate_filters@12" => x_enumerate_filters => enumerate_filters,
    "_AIL_file_read@8" => x_file_read => file_read,
    "_AIL_get_preference@4" => x_get_preference => get_preference,
    "_AIL_init_sample@4" => x_init_sample => init_sample,
    "_AIL_last_error@0" => x_last_error => last_error,
    "_AIL_mem_alloc_lock@4" => x_mem_alloc_lock => mem_alloc_lock,
    "_AIL_mem_free_lock@4" => x_mem_free_lock => mem_free_lock,
    "_AIL_open_filter@8" => x_open_filter => open_filter,
    "_AIL_open_stream@12" => x_open_stream => open_stream,
    "_AIL_pause_stream@8" => x_pause_stream => pause_stream,
    "_AIL_release_sample_handle@4" => x_release_sample_handle => release_sample_handle,
    "_AIL_sample_ms_position@12" => x_sample_ms_position => sample_ms_position,
    "_AIL_sample_pan@4" => x_sample_pan => sample_pan,
    "_AIL_sample_status@4" => x_sample_status => sample_status,
    "_AIL_sample_volume@4" => x_sample_volume => sample_volume,
    "_AIL_service_stream@8" => x_service_stream => service_stream,
    "_AIL_set_digital_master_volume@8" => x_set_digital_master_volume => set_digital_master_volume,
    "_AIL_set_filter_sample_preference@12" => x_set_filter_sample_preference => set_filter_sample_preference,
    "_AIL_set_named_sample_file@20" => x_set_named_sample_file => set_named_sample_file,
    "_AIL_set_preference@8" => x_set_preference => set_preference,
    "_AIL_set_redist_directory@4" => x_set_redist_directory => set_redist_directory,
    "_AIL_set_sample_file@12" => x_set_sample_file => set_sample_file,
    "_AIL_set_sample_pan@8" => x_set_sample_pan => set_sample_pan,
    "_AIL_set_sample_processor@12" => x_set_sample_processor => set_sample_processor,
    "_AIL_set_sample_volume@8" => x_set_sample_volume => set_sample_volume,
    "_AIL_set_stream_loop_count@8" => x_set_stream_loop_count => set_stream_loop_count,
    "_AIL_set_stream_ms_position@8" => x_set_stream_ms_position => set_stream_ms_position,
    "_AIL_set_stream_volume@8" => x_set_stream_volume => set_stream_volume,
    "_AIL_shutdown@0" => x_shutdown => shutdown,
    "_AIL_start_sample@4" => x_start_sample => start_sample,
    "_AIL_start_stream@4" => x_start_stream => start_stream,
    "_AIL_startup@0" => x_startup => startup,
    "_AIL_stop_sample@4" => x_stop_sample => stop_sample,
    "_AIL_stream_ms_position@12" => x_stream_ms_position => stream_ms_position,
    "_AIL_stream_status@4" => x_stream_status => stream_status,
    "_AIL_stream_volume@4" => x_stream_volume => stream_volume,
    "_AIL_waveOutClose@4" => x_wave_out_close => wave_out_close,
    "_AIL_waveOutOpen@16" => x_wave_out_open => wave_out_open,
    "_AIL_MMX_available@0" => x_mmx_available => mmx_available,
    "_RIB_provider_library_handle@0" => x_provider_library_handle => provider_library_handle,
    "RIB_register_interface" => x_register_interface => register_interface,
    "RIB_unregister_interface" => x_unregister_interface => unregister_interface,
}
