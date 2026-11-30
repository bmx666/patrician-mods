//! `mss32.dll` of Patrician II / III: the part of the Miles Sound System 6 (RAD Game Tools; P2 ships 6.1d, P3
//! 6.0i) that the games use, without the original. Same exports and results for the games (spec/codecs.md §8).
//! The decoders are built in: no `Win32\*.asi` codec and no `Win32\Lowpass.flt` is loaded.
//!
//! - [`source`]: bytes of a file or a memory image, read at any offset.
//! - [`decode`]: format by content (else by extension), whole decodes of sample images.
//! - [`wav`]: RIFF WAVE / RF64 (PCM, float, A-law, mu-law, MS / IMA ADPCM, MPEG in WAV, extensible, any channel
//!   count), streamed.
//! - [`mp3`]: MPEG audio Layer I / II / III (minimp3), frame index, LAME gapless.
//! - [`aac`]: AAC-LC / HE-AAC v1 / v2 up to 8 channels (FAAD3) in ADTS or MP4 / M4A ([`mp4`]).
//! - [`framed`]: playback of an indexed stream of coded frames (exact length and seek, gapless trim).
//! - [`filter`]: the "LowPass Filter" of `Win32\Lowpass.flt` (2-pole Butterworth), built in.
//! - [`mixer`]: voices (samples and streams), resampling, volume, pan, filter, mix to 16-bit stereo.
//! - [`api`]: the state of the DLL and the bodies of the `AIL_*` exports (handles as numbers; host-testable).
//! - `sys` (Windows): waveOut output thread, files, heap.
//! - `ffi` (32-bit Windows): the exports with the decorated names the games import (`_AIL_startup@0`, ...).
//! - `math` (32-bit Windows): SSE2 C math for FAAD3.
//!
//! Game use (P2 0x43c0f0, P3 0x441e10; both games identical, 43 imports):
//! 1. `AIL_set_redist_directory("./win32")`, `AIL_startup`, `AIL_set_preference(DIG_USE_WAVEOUT, 0)`.
//! 2. `AIL_waveOutOpen(&dig, 0, -1, 44100 Hz 16 bit stereo)`; on failure retried with waveOut, then lower rates.
//!    `AIL_digital_configuration` must not name an "Emulated" device (the game then retries with waveOut).
//! 3. 20 + 4 sample handles. `AIL_enumerate_filters` -> "LowPass Filter" -> `AIL_open_filter`.
//! 4. Effects: `AIL_init_sample`, `AIL_set_named_sample_file` (WAV image from the archive), pan, volume,
//!    `AIL_start_sample`; status polled every frame.
//! 5. Music, ambience, tutorial voice: `AIL_open_stream(dig, file, 0x3e800)` (MP3 / AAC on disk), volume
//!    fades, loop count 0 (endless), `AIL_pause_stream`, `AIL_close_stream` when the status is DONE.
//! 6. Low-pass on music (and some effects): the game reads the sample of a stream at HSTREAM+0xC, then
//!    `AIL_set_sample_processor(sample, 1, filter)`, `AIL_set_filter_sample_preference(sample, "Lowpass Cutoff",
//!    400.0)`.
//! 7. Exit: samples ended and released, streams closed, `AIL_waveOutClose`, `AIL_shutdown`.

#![allow(clippy::missing_safety_doc)]

pub mod aac;
pub mod api;
pub mod decode;
pub mod filter;
pub mod framed;
pub mod mixer;
pub mod mp3;
pub mod mp4;
pub mod source;
pub mod wav;

#[cfg(all(windows, target_arch = "x86"))]
mod sys;

#[cfg(all(windows, target_arch = "x86"))]
mod ffi;

#[cfg(all(windows, target_arch = "x86"))]
mod math;

/// Sample / stream status (`AIL_sample_status`, `AIL_stream_status`).
pub const SMP_FREE: u32 = 1;
/// Played to the end, or never started.
pub const SMP_DONE: u32 = 2;
pub const SMP_PLAYING: u32 = 4;
/// Stopped / paused.
pub const SMP_STOPPED: u32 = 8;

/// `AIL_set_preference` index: use waveOut instead of DirectSound. Stored only: the output is always waveOut.
pub const DIG_USE_WAVEOUT: usize = 15;

/// Sample processor stage of the filter (`AIL_set_sample_processor(S, 1, provider)`).
pub const SP_FILTER: i32 = 1;

/// Volume and pan range of Miles 6: 0..=127, pan 64 = centre.
pub const MAX_VOLUME: i32 = 127;
pub const CENTER_PAN: i32 = 64;
