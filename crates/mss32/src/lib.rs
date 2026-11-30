//! `mss32.dll` of Patrician II / III: the part of the Miles Sound System 6 (RAD Game Tools; P2 ships 6.1d, P3
//! 6.0i) that the games use, without the original. Same exports and results for the games (spec/codecs.md §8).
//!
//! - [`wav`]: RIFF WAVE images (sound effects in the archives: IMA ADPCM, 44.1 kHz; PCM 8 / 16 bit), decoded to
//!   16-bit PCM.
//! - [`filter`]: the "LowPass Filter" of `Win32\Lowpass.flt` (2-pole Butterworth), built in.
//! - [`rib`]: the provider registry the codec DLLs register with (`RIB_register_interface`).
//! - [`asi`]: host of the `Win32\*.asi` codecs (MP3, AAC): decoding of streams and of non-WAV sample files.
//! - [`mixer`]: voices (samples and streams), resampling, volume, pan, filter, mix to 16-bit stereo.
//! - [`api`]: the state of the DLL and the bodies of the `AIL_*` exports (handles as numbers; host-testable).
//! - `sys` (Windows): waveOut output thread, files, heap, codec DLL loading.
//! - `ffi` (32-bit Windows): the exports with the decorated names the games import (`_AIL_startup@0`, ...).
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

pub mod api;
pub mod asi;
pub mod filter;
pub mod mixer;
pub mod rib;
pub mod wav;

#[cfg(all(windows, target_arch = "x86"))]
mod sys;

#[cfg(all(windows, target_arch = "x86"))]
mod ffi;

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
