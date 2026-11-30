//! State of the DLL and the bodies of the `AIL_*` exports, with handles as numbers (the `ffi` layer turns the
//! game's pointers into these). Host-testable: no device, the output thread (or a test) calls [`State::mix`].
//!
//! Handles:
//! - driver (`HDIGDRIVER`): [`DRIVER`]; one driver at a time.
//! - sample (`HSAMPLE`): [`SAMPLE_BASE`] + slot. The game never reads into it.
//! - stream: its sample (a voice with a decoder); `ffi` hands the game a block with that sample at +0xC
//!   (`HSTREAM`), the one field the games read.
//! - filter provider: [`FILTER`], the built-in "LowPass Filter".
//!
//! Differences from Miles 6 (same results for the games):
//! - The output is always waveOut (`DIG_USE_WAVEOUT` is stored only); the device is named so that the games accept
//!   it ("Emulated" would make them retry).
//! - `AIL_set_sample_file` / `AIL_set_named_sample_file` decode the image at once (Miles plays it from the game's
//!   memory); volume and pan stay as they were (set by `AIL_init_sample`). Any format of [`crate::decode`].
//! - Streams decode on the mixing thread from the file; no stream buffer (`AIL_open_stream` size unused),
//!   `AIL_service_stream` does nothing. Length and position are exact (frame index), not Miles' bit-rate estimate.

use crate::filter::{self, Lowpass};
use crate::mixer::{Feed, Mixer, Voice};
use crate::source::Source;
use crate::wav::Pcm;
use crate::{decode, DIG_USE_WAVEOUT, MAX_VOLUME, SMP_FREE, SP_FILTER};

pub const DRIVER: u32 = 0x4D53_0001;
pub const SAMPLE_BASE: u32 = 0x4D53_1000;
pub const FILTER: u32 = 0x4D53_F117;
/// Most samples (and streams) at a time; the games use 24 + up to 6 streams.
pub const MAX_VOICES: usize = 256;

/// `MMSYSERR_ALLOCATED`: a driver is open already.
pub const ERR_ALLOCATED: i32 = 4;
/// `WAVERR_BADFORMAT`.
pub const ERR_BADFORMAT: i32 = 32;

/// `AIL_digital_configuration` format: `DIG_F_MONO_8` .. `DIG_F_STEREO_16`.
pub fn dig_format(channels: u16, bits: u16) -> i32 {
    i32::from(channels == 2) * 2 + i32::from(bits == 16)
}

/// Device description (`AIL_digital_configuration`).
pub const DEVICE_NAME: &[u8] = b"waveOut (patrician-mods mss32)\0";

pub struct Driver {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub mixer: Mixer,
}

pub struct State {
    pub prefs: [i32; 64],
    pub error: Vec<u8>,
    pub started: bool,
    pub driver: Option<Driver>,
    voices: Vec<Option<Voice>>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub const fn new() -> Self {
        Self {
            prefs: [0; 64],
            error: Vec::new(),
            started: false,
            driver: None,
            voices: Vec::new(),
        }
    }

    pub fn set_error(&mut self, text: &str) {
        self.error = text.as_bytes().to_vec();
        self.error.push(0);
    }

    // ---- preferences ----

    /// `AIL_set_preference`: previous value; -1 for an unknown number.
    pub fn set_preference(&mut self, number: u32, value: i32) -> i32 {
        match self.prefs.get_mut(number as usize) {
            Some(p) => core::mem::replace(p, value),
            None => -1,
        }
    }

    pub fn preference(&self, number: u32) -> i32 {
        self.prefs.get(number as usize).copied().unwrap_or(-1)
    }

    pub fn uses_waveout(&self) -> bool {
        self.prefs[DIG_USE_WAVEOUT] != 0
    }

    // ---- driver ----

    /// Formats the output plays: PCM 8 / 16 bit, mono / stereo, 8..=96 kHz.
    pub fn format_ok(rate: u32, channels: u16, bits: u16) -> bool {
        (8000..=96000).contains(&rate) && (1..=2).contains(&channels) && (bits == 8 || bits == 16)
    }

    /// `AIL_waveOutOpen` after the device opened: the driver handle.
    pub fn open_driver(&mut self, rate: u32, channels: u16, bits: u16) -> Result<u32, i32> {
        if self.driver.is_some() {
            self.set_error("Driver already open");
            return Err(ERR_ALLOCATED);
        }
        if !Self::format_ok(rate, channels, bits) {
            self.set_error("Unsupported output format");
            return Err(ERR_BADFORMAT);
        }
        self.driver = Some(Driver { rate, channels, bits, mixer: Mixer::new(rate) });
        Ok(DRIVER)
    }

    /// `AIL_waveOutClose`: every sample and stream goes too. Returns them, to drop outside the lock.
    pub fn close_driver(&mut self, dig: u32) -> Vec<Voice> {
        if dig != DRIVER || self.driver.is_none() {
            return Vec::new();
        }
        self.driver = None;
        self.voices.drain(..).flatten().collect()
    }

    pub fn driver(&self, dig: u32) -> Option<&Driver> {
        self.driver.as_ref().filter(|_| dig == DRIVER)
    }

    /// `AIL_set_digital_master_volume`.
    pub fn set_master_volume(&mut self, dig: u32, volume: i32) {
        if let Some(d) = self.driver.as_mut().filter(|_| dig == DRIVER) {
            d.mixer.master = volume.clamp(0, MAX_VOLUME);
        }
    }

    /// Mixes 16-bit stereo frames (the output thread).
    pub fn mix(&mut self, out: &mut [i16]) {
        match self.driver.as_mut() {
            Some(d) => d.mixer.mix(self.voices.iter_mut().flatten(), out),
            None => out.fill(0),
        }
    }

    // ---- samples ----

    fn slot(handle: u32) -> Option<usize> {
        handle.checked_sub(SAMPLE_BASE).map(|i| i as usize).filter(|&i| i < MAX_VOICES)
    }

    pub fn voice(&mut self, handle: u32) -> Option<&mut Voice> {
        self.voices.get_mut(Self::slot(handle)?)?.as_mut()
    }

    fn add(&mut self, voice: Voice) -> u32 {
        let i = match self.voices.iter().position(Option::is_none) {
            Some(i) => i,
            None if self.voices.len() < MAX_VOICES => {
                self.voices.push(None);
                self.voices.len() - 1
            }
            None => {
                self.set_error("Out of sample handles");
                return 0;
            }
        };
        self.voices[i] = Some(voice);
        SAMPLE_BASE + i as u32
    }

    /// `AIL_allocate_sample_handle`: 0 = none (no driver, all in use).
    pub fn allocate_sample(&mut self, dig: u32) -> u32 {
        if self.driver(dig).is_none() {
            self.set_error("No driver");
            return 0;
        }
        self.add(Voice::new())
    }

    /// `AIL_release_sample_handle` (not the sample of a stream).
    pub fn release_sample(&mut self, handle: u32) -> Option<Voice> {
        let i = Self::slot(handle)?;
        if self.voices.get(i)?.as_ref()?.stream {
            return None;
        }
        self.voices[i].take()
    }

    /// `AIL_init_sample`.
    pub fn init_sample(&mut self, handle: u32) {
        if let Some(v) = self.voice(handle) {
            v.init();
        }
    }

    /// `AIL_set_sample_file` / `AIL_set_named_sample_file` with the decoded sound: 1 = set.
    pub fn set_sample_pcm(&mut self, handle: u32, pcm: Option<Pcm>) -> i32 {
        let Some(pcm) = pcm.filter(|p| p.frames() > 0) else {
            self.set_error("Invalid or unsupported file");
            // no sound left to start
            if let Some(v) = self.voice(handle).filter(|v| !v.stream) {
                v.set_pcm(Pcm::default());
            }
            return 0;
        };
        match self.voice(handle) {
            Some(v) if !v.stream => {
                v.set_pcm(pcm);
                1
            }
            _ => 0,
        }
    }

    /// Decodes a sample image (format by content, else by `name`'s extension).
    pub fn decode_image(name: &str, image: &[u8]) -> Option<Pcm> {
        decode::decode_all(name, image)
    }

    pub fn start_sample(&mut self, handle: u32) {
        if let Some(v) = self.voice(handle) {
            v.start();
        }
    }

    pub fn stop_sample(&mut self, handle: u32) {
        if let Some(v) = self.voice(handle) {
            v.stop();
        }
    }

    pub fn resume_sample(&mut self, handle: u32) {
        if let Some(v) = self.voice(handle) {
            v.resume();
        }
    }

    pub fn end_sample(&mut self, handle: u32) {
        if let Some(v) = self.voice(handle) {
            v.end();
        }
    }

    /// `AIL_sample_status`: FREE for a handle that is no sample.
    pub fn sample_status(&mut self, handle: u32) -> u32 {
        self.voice(handle).map_or(SMP_FREE, |v| v.status)
    }

    pub fn set_sample_volume(&mut self, handle: u32, volume: i32) {
        if let Some(v) = self.voice(handle) {
            v.volume = volume.clamp(0, MAX_VOLUME);
        }
    }

    pub fn sample_volume(&mut self, handle: u32) -> i32 {
        self.voice(handle).map_or(0, |v| v.volume)
    }

    pub fn set_sample_pan(&mut self, handle: u32, pan: i32) {
        if let Some(v) = self.voice(handle) {
            v.pan = pan.clamp(0, MAX_VOLUME);
        }
    }

    pub fn sample_pan(&mut self, handle: u32) -> i32 {
        self.voice(handle).map_or(0, |v| v.pan)
    }

    /// `AIL_sample_ms_position`: (length, position) in ms.
    pub fn sample_ms(&mut self, handle: u32) -> (i32, i32) {
        self.voice(handle).map_or((0, 0), |v| (v.length_ms(), v.position_ms()))
    }

    // ---- filter ----

    /// `AIL_set_sample_processor(S, 1, provider)`: [`FILTER`] = low-pass on (cutoff 100 Hz, fresh state),
    /// 0 = off. Returns the previous provider.
    pub fn set_sample_processor(&mut self, handle: u32, stage: i32, provider: u32) -> u32 {
        let rate = self.driver.as_ref().map_or(0, |d| d.rate);
        let Some(v) = self.voice(handle) else { return 0 };
        if stage != SP_FILTER {
            return 0;
        }
        let previous = v.filter_provider;
        if provider == FILTER {
            v.filter = Some(Lowpass::new(rate));
            v.filter_provider = FILTER;
        } else {
            v.filter = None;
            v.filter_provider = 0;
        }
        previous
    }

    /// `AIL_set_filter_sample_preference(S, "Lowpass Cutoff", &hz)`: previous cutoff (float bits); -1 = no
    /// filter on the sample or another name.
    pub fn set_filter_preference(&mut self, handle: u32, name: &[u8], value: f32) -> i32 {
        let Some(v) = self.voice(handle) else { return -1 };
        let Some(f) = v.filter.as_mut() else { return -1 };
        if !name.eq_ignore_ascii_case(&filter::CUTOFF_NAME[..filter::CUTOFF_NAME.len() - 1]) {
            return -1;
        }
        f.set_cutoff(value).to_bits() as i32
    }

    // ---- streams ----

    /// Decoder of a stream file (format by content, else by `name`'s extension).
    pub fn stream_feed(name: &str, source: Source) -> Option<Box<dyn Feed>> {
        decode::open(name, source)
    }

    /// `AIL_open_stream` with the decoder: the stream's sample, 0 = none.
    pub fn open_stream(&mut self, dig: u32, feed: Box<dyn Feed>) -> u32 {
        if self.driver(dig).is_none() {
            self.set_error("No driver");
            return 0;
        }
        let mut v = Voice::new();
        v.stream = true;
        v.set_feed(feed);
        self.add(v)
    }

    fn stream(&mut self, handle: u32) -> Option<&mut Voice> {
        self.voice(handle).filter(|v| v.stream)
    }

    /// `AIL_close_stream`: the voice, to drop outside the lock.
    pub fn close_stream(&mut self, handle: u32) -> Option<Voice> {
        let i = Self::slot(handle)?;
        if !self.voices.get(i)?.as_ref()?.stream {
            return None;
        }
        self.voices[i].take()
    }

    pub fn start_stream(&mut self, handle: u32) {
        if let Some(v) = self.stream(handle) {
            v.start();
        }
    }

    /// `AIL_pause_stream(s, onoff)`.
    pub fn pause_stream(&mut self, handle: u32, on: bool) {
        if let Some(v) = self.stream(handle) {
            if on {
                v.stop();
            } else {
                v.resume();
            }
        }
    }

    /// `AIL_stream_status`: -1 = no stream.
    pub fn stream_status(&mut self, handle: u32) -> i32 {
        self.stream(handle).map_or(-1, |v| v.status as i32)
    }

    pub fn set_stream_volume(&mut self, handle: u32, volume: i32) {
        if let Some(v) = self.stream(handle) {
            v.volume = volume.clamp(0, MAX_VOLUME);
        }
    }

    pub fn stream_volume(&mut self, handle: u32) -> i32 {
        self.stream(handle).map_or(0, |v| v.volume)
    }

    /// `AIL_set_stream_loop_count`: 0 = endless, n = n times.
    pub fn set_stream_loop_count(&mut self, handle: u32, count: i32) {
        if let Some(v) = self.stream(handle) {
            v.loops = count.max(0);
        }
    }

    /// `AIL_stream_ms_position`: (length, position) in ms.
    pub fn stream_ms(&mut self, handle: u32) -> (i32, i32) {
        self.stream(handle).map_or((0, 0), |v| (v.length_ms(), v.position_ms()))
    }

    pub fn set_stream_ms(&mut self, handle: u32, ms: i32) {
        if let Some(v) = self.stream(handle) {
            v.set_position_ms(ms);
        }
    }

    /// Samples / streams open now.
    pub fn voice_count(&self) -> usize {
        self.voices.iter().flatten().count()
    }
}
