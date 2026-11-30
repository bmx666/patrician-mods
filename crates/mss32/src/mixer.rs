//! Voices and the mix.
//!
//! A voice is a sample (`HSAMPLE`): a whole decoded sound ([`Voice::set_pcm`]), or the sample of a stream, fed by a
//! [`Feed`] (decoder) as it plays. The mix ([`Mixer::mix`]) runs on the output thread: every playing voice is
//! resampled to the output rate (linear interpolation; none when the rates match), scaled by volume and pan,
//! low-pass filtered when the filter is on (after volume and pan, as `Lowpass.flt` did), summed, scaled by the
//! master volume and clipped to 16-bit stereo.
//!
//! Gains (Miles 6 range 0..=127): volume / 127; pan 64 = centre (both channels full), 0 = left only, 127 = right
//! only, the far channel falling linearly; master volume / 127.

use crate::filter::Lowpass;
use crate::wav::Pcm;
use crate::{CENTER_PAN, MAX_VOLUME, SMP_DONE, SMP_PLAYING, SMP_STOPPED};
use std::collections::VecDeque;

/// A decoder of a stream.
pub trait Feed: Send {
    fn rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Appends up to `frames` frames to `out`; 0 = end of the sound.
    fn read(&mut self, out: &mut Vec<i16>, frames: usize) -> usize;
    /// Back to the start of the sound.
    fn rewind(&mut self) -> bool;
    /// To `ms` from the start.
    fn seek_ms(&mut self, ms: u32) -> bool;
    /// Length as Miles computes it (streams: file bytes / input bytes per second).
    fn length_ms(&self) -> u32;
}

/// Feed of a sound decoded whole (WAV streams).
pub struct PcmFeed {
    pcm: Pcm,
    pos: usize,
}

impl PcmFeed {
    pub fn new(pcm: Pcm) -> Self {
        Self { pcm, pos: 0 }
    }
}

impl Feed for PcmFeed {
    fn rate(&self) -> u32 {
        self.pcm.rate
    }

    fn channels(&self) -> usize {
        self.pcm.channels
    }

    fn read(&mut self, out: &mut Vec<i16>, frames: usize) -> usize {
        let n = frames.min(self.pcm.frames().saturating_sub(self.pos));
        let ch = self.pcm.channels;
        out.extend_from_slice(&self.pcm.data[self.pos * ch..(self.pos + n) * ch]);
        self.pos += n;
        n
    }

    fn rewind(&mut self) -> bool {
        self.pos = 0;
        true
    }

    fn seek_ms(&mut self, ms: u32) -> bool {
        self.pos = ((u64::from(ms) * u64::from(self.pcm.rate) / 1000) as usize).min(self.pcm.frames());
        true
    }

    fn length_ms(&self) -> u32 {
        if self.pcm.rate == 0 {
            0
        } else {
            (self.pcm.frames() as u64 * 1000 / u64::from(self.pcm.rate)) as u32
        }
    }
}

/// Frames a stream voice decodes at a time.
const CHUNK: usize = 2048;
const ONE: u64 = 1 << 32;

/// One sample (`HSAMPLE`).
pub struct Voice {
    pub status: u32,
    pub volume: i32,
    pub pan: i32,
    pub rate: u32,
    pub channels: usize,
    /// Decoded frames (a stream keeps a window of them).
    pcm: Vec<i16>,
    /// Play position in `pcm`, 32.32 frames.
    pos: u64,
    /// Absolute frame number of `pcm[0]`.
    base: i64,
    /// Absolute frame number of 0 ms of the pass playing now.
    origin: i64,
    /// Absolute frame numbers where the next passes start (stream loops decoded ahead).
    marks: VecDeque<i64>,
    pub feed: Option<Box<dyn Feed>>,
    /// The feed gave its last frame (no pass left).
    feed_end: bool,
    /// Streams: passes still to play including this one; 0 = endless.
    pub loops: i32,
    /// Played to the end since the last start.
    pub ended: bool,
    pub filter: Option<Lowpass>,
    /// Filter provider set by `AIL_set_sample_processor` (0 = none).
    pub filter_provider: u32,
    /// Sample of a stream (not released by `AIL_release_sample_handle`).
    pub stream: bool,
}

impl Default for Voice {
    fn default() -> Self {
        Self::new()
    }
}

impl Voice {
    /// An allocated, initialised sample: no sound, DONE, full volume, centre.
    pub fn new() -> Self {
        Self {
            status: SMP_DONE,
            volume: MAX_VOLUME,
            pan: CENTER_PAN,
            rate: 0,
            channels: 0,
            pcm: Vec::new(),
            pos: 0,
            base: 0,
            origin: 0,
            marks: VecDeque::new(),
            feed: None,
            feed_end: true,
            loops: 1,
            ended: false,
            filter: None,
            filter_provider: 0,
            stream: false,
        }
    }

    /// `AIL_init_sample`: defaults, no sound, no filter.
    pub fn init(&mut self) {
        let stream = self.stream;
        *self = Self::new();
        self.stream = stream;
    }

    /// A whole decoded sound; DONE until started.
    pub fn set_pcm(&mut self, pcm: Pcm) {
        self.rate = pcm.rate;
        self.channels = pcm.channels;
        self.pcm = pcm.data;
        self.pos = 0;
        self.base = 0;
        self.origin = 0;
        self.marks.clear();
        self.feed = None;
        self.feed_end = true;
        self.ended = false;
        self.status = SMP_DONE;
    }

    /// The decoder of a stream; DONE until started, plays once.
    pub fn set_feed(&mut self, feed: Box<dyn Feed>) {
        self.rate = feed.rate();
        self.channels = feed.channels();
        self.pcm.clear();
        self.pos = 0;
        self.base = 0;
        self.origin = 0;
        self.marks.clear();
        self.feed = Some(feed);
        self.feed_end = false;
        self.ended = false;
        self.loops = 1;
        self.status = SMP_DONE;
    }

    fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.pcm.len() / self.channels
        }
    }

    /// Back to the start (sample: frame 0; stream: decoder rewound).
    pub fn rewind(&mut self) {
        if let Some(feed) = self.feed.as_mut() {
            feed.rewind();
            self.pcm.clear();
            self.base = 0;
            self.marks.clear();
            self.feed_end = false;
        }
        self.pos = 0;
        self.origin = self.base;
        self.ended = false;
    }

    /// `AIL_start_sample` (from the start) / `AIL_start_stream` (from where it is; from the start after the end).
    pub fn start(&mut self) {
        if self.channels == 0 || self.rate == 0 {
            return;
        }
        if self.feed.is_none() || self.ended {
            self.rewind();
        }
        self.status = SMP_PLAYING;
    }

    /// `AIL_stop_sample` / `AIL_pause_stream(1)`.
    pub fn stop(&mut self) {
        if self.status == SMP_PLAYING {
            self.status = SMP_STOPPED;
        }
    }

    /// `AIL_resume_sample` / `AIL_pause_stream(0)`.
    pub fn resume(&mut self) {
        if self.status == SMP_STOPPED {
            self.status = SMP_PLAYING;
        }
    }

    /// `AIL_end_sample`: DONE, position at the end.
    pub fn end(&mut self) {
        if self.status == SMP_PLAYING || self.status == SMP_STOPPED {
            self.status = SMP_DONE;
            self.ended = true;
        }
    }

    /// Length in ms (stream: as Miles computes it).
    pub fn length_ms(&self) -> i32 {
        if let Some(feed) = self.feed.as_ref() {
            return feed.length_ms() as i32;
        }
        if self.rate == 0 {
            0
        } else {
            (self.frames() as u64 * 1000 / u64::from(self.rate)) as i32
        }
    }

    /// Position in ms in the pass playing now (at the end: the length).
    pub fn position_ms(&mut self) -> i32 {
        if self.rate == 0 {
            return 0;
        }
        let length = self.length_ms();
        if self.ended {
            return length;
        }
        let abs = self.base + (self.pos >> 32) as i64;
        while self.marks.front().is_some_and(|&m| m <= abs) {
            self.origin = self.marks.pop_front().unwrap_or(abs);
        }
        let ms = ((abs - self.origin).max(0) as u64 * 1000 / u64::from(self.rate)) as i32;
        if self.feed.is_some() && length > 0 {
            ms.min(length)
        } else {
            ms
        }
    }

    /// `AIL_set_stream_ms_position` (stream) / sample position.
    pub fn set_position_ms(&mut self, ms: i32) {
        let ms = ms.max(0) as u32;
        match self.feed.as_mut() {
            Some(feed) => {
                feed.seek_ms(ms);
                let at = i64::from(ms) * i64::from(self.rate) / 1000;
                self.pcm.clear();
                self.marks.clear();
                self.base = at;
                self.origin = 0;
                self.pos = 0;
                self.feed_end = false;
            }
            None => {
                let at = (u64::from(ms) * u64::from(self.rate) / 1000).min(self.frames() as u64);
                self.pos = at << 32;
            }
        }
        self.ended = false;
    }

    /// Decodes more of a stream when the window holds less than frame `i + 1`; drops what was played.
    fn refill(&mut self, i: usize) {
        let ch = self.channels;
        if i > 0 {
            let drop = i.min(self.frames());
            self.pcm.drain(..drop * ch);
            self.base += drop as i64;
            self.pos -= (drop as u64) << 32;
        }
        let Some(feed) = self.feed.as_mut() else { return };
        let mut tries = 0;
        while !self.feed_end && self.pcm.len() / ch < 2 + (self.pos >> 32) as usize {
            if feed.read(&mut self.pcm, CHUNK) > 0 {
                continue;
            }
            // end of a pass
            if self.loops == 1 || tries > 0 {
                self.feed_end = true;
                break;
            }
            if self.loops > 1 {
                self.loops -= 1;
            }
            feed.rewind();
            self.marks.push_back(self.base + (self.pcm.len() / ch) as i64);
            tries += 1;
        }
    }

    /// Adds `frames` output frames of this voice to `dst` (stereo), at `out_rate`. Sets DONE at the end.
    fn render(&mut self, out_rate: u32, dst: &mut [f32], frames: usize) {
        let ch = self.channels;
        if ch == 0 || self.rate == 0 || out_rate == 0 {
            self.status = SMP_DONE;
            return;
        }
        let vol = self.volume.clamp(0, MAX_VOLUME) as f32 / MAX_VOLUME as f32;
        let pan = self.pan;
        let (gl, gr) = pan_gains(pan);
        let (gl, gr) = (gl * vol, gr * vol);
        let step = (u64::from(self.rate) << 32) / u64::from(out_rate);
        let exact = step == ONE;
        for f in 0..frames {
            let mut i = (self.pos >> 32) as usize;
            if self.feed.is_some() && i + 1 >= self.frames() && !self.feed_end {
                self.refill(i);
                i = (self.pos >> 32) as usize;
            }
            let n = self.frames();
            if i >= n {
                self.status = SMP_DONE;
                self.ended = true;
                return;
            }
            let (l, r) = if exact || i + 1 >= n {
                let a = &self.pcm[i * ch..i * ch + ch];
                (f32::from(a[0]), f32::from(a[ch - 1]))
            } else {
                let t = (self.pos & (ONE - 1)) as f32 / ONE as f32;
                let a = &self.pcm[i * ch..i * ch + ch];
                let b = &self.pcm[(i + 1) * ch..(i + 1) * ch + ch];
                let l = f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * t;
                let r = f32::from(a[ch - 1]) + (f32::from(b[ch - 1]) - f32::from(a[ch - 1])) * t;
                (l, r)
            };
            dst[2 * f] = l * gl;
            dst[2 * f + 1] = r * gr;
            self.pos += step;
        }
    }
}

/// Left / right gain of a pan 0..=127 (64 = both full).
pub fn pan_gains(pan: i32) -> (f32, f32) {
    let pan = pan.clamp(0, MAX_VOLUME);
    let left = if pan <= CENTER_PAN { 1.0 } else { (MAX_VOLUME - pan) as f32 / (MAX_VOLUME - CENTER_PAN) as f32 };
    let right = if pan >= CENTER_PAN { 1.0 } else { pan as f32 / CENTER_PAN as f32 };
    (left, right)
}

/// The mix of a driver.
pub struct Mixer {
    pub rate: u32,
    pub master: i32,
    voice: Vec<f32>,
    acc: Vec<f32>,
}

impl Mixer {
    pub const fn new(rate: u32) -> Self {
        Self { rate, master: MAX_VOLUME, voice: Vec::new(), acc: Vec::new() }
    }

    /// Mixes the playing voices into `out` (16-bit stereo, interleaved).
    pub fn mix<'a>(&mut self, voices: impl Iterator<Item = &'a mut Voice>, out: &mut [i16]) {
        let frames = out.len() / 2;
        self.acc.clear();
        self.acc.resize(frames * 2, 0.0);
        for v in voices {
            if v.status != SMP_PLAYING {
                continue;
            }
            self.voice.clear();
            self.voice.resize(frames * 2, 0.0);
            v.render(self.rate, &mut self.voice, frames);
            if let Some(filter) = v.filter.as_mut() {
                for s in self.voice.chunks_exact_mut(2) {
                    s[0] = filter.process(0, s[0]);
                    s[1] = filter.process(1, s[1]);
                }
            }
            for (a, s) in self.acc.iter_mut().zip(&self.voice) {
                *a += s;
            }
        }
        let master = self.master.clamp(0, MAX_VOLUME) as f32 / MAX_VOLUME as f32;
        for (o, a) in out.iter_mut().zip(&self.acc) {
            *o = (a * master).round().clamp(-32768.0, 32767.0) as i16;
        }
        if out.len() > frames * 2 {
            out[frames * 2..].fill(0);
        }
    }
}

/// 16-bit stereo -> the device format (`channels` 1 / 2, `bits` 8 / 16), little endian.
pub fn convert(stereo: &[i16], channels: u16, bits: u16, out: &mut Vec<u8>) {
    out.clear();
    for s in stereo.chunks_exact(2) {
        let pair = [s[0], s[1]];
        let mono = [((i32::from(s[0]) + i32::from(s[1])) / 2) as i16];
        let samples: &[i16] = if channels == 1 { &mono } else { &pair };
        for &x in samples {
            if bits == 8 {
                out.push(((i32::from(x) >> 8) + 128) as u8);
            } else {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
    }
}
