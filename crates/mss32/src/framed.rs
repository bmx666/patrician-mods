//! A stream of coded frames (MP3, AAC) played from an index built at open.
//!
//! - The index lists every frame (offset, size) of the file: exact length, exact seek, true end.
//! - Every frame gives exactly [`Framed::spf`] output frames ([`FrameDecoder::decode`] pads a frame the codec
//!   could not decode with silence, and cuts a longer one), so a position is frame number * spf + offset.
//! - Gapless: `delay` output frames at the start (encoder priming + decoder delay) and the padding at the end are
//!   dropped; `total` is the length of the sound.
//! - Seek: the decoder is reset and starts [`Framed::preroll`] frames before the target (bit reservoir, overlap,
//!   SBR history); their output is dropped.

use crate::mixer::Feed;
use crate::source::Source;

/// One coded frame in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRef {
    pub offset: u64,
    pub size: u32,
}

/// A codec decoding one frame at a time.
pub trait FrameDecoder: Send {
    /// Forget the history (after a seek).
    fn reset(&mut self);
    /// Decodes `data` (one frame, plus `tail` following bytes) and appends exactly `spf * channels` samples to
    /// `out` in the output format of the stream.
    fn decode(&mut self, data: &[u8], out: &mut Vec<i16>);
}

pub struct Framed<D: FrameDecoder> {
    src: Source,
    frames: Vec<FrameRef>,
    dec: D,
    rate: u32,
    channels: usize,
    /// Output frames per coded frame.
    spf: u64,
    /// Output frames dropped at the start.
    delay: u64,
    /// Output frames of the sound (after delay and padding).
    total: u64,
    /// Frames decoded and dropped before a seek target.
    preroll: usize,
    /// Bytes after each frame handed to the codec too (free-format MP3).
    tail: usize,
    next: usize,
    skip: u64,
    pos: u64,
    pend: Vec<i16>,
    pend_at: usize,
    buf: Vec<u8>,
}

/// Stream parameters of [`Framed::new`].
pub struct Layout {
    pub rate: u32,
    pub channels: usize,
    pub spf: u64,
    pub delay: u64,
    /// Output frames after the delay; None = all the frames give, less the delay.
    pub length: Option<u64>,
    pub preroll: usize,
    pub tail: usize,
}

impl<D: FrameDecoder> Framed<D> {
    pub fn new(src: Source, frames: Vec<FrameRef>, dec: D, l: Layout) -> Option<Self> {
        if frames.is_empty() || l.rate == 0 || !(1..=2).contains(&l.channels) || l.spf == 0 {
            return None;
        }
        let all = frames.len() as u64 * l.spf;
        let available = all.saturating_sub(l.delay);
        let total = l.length.map_or(available, |n| n.min(available));
        let mut f = Self {
            src,
            frames,
            dec,
            rate: l.rate,
            channels: l.channels,
            spf: l.spf,
            delay: l.delay,
            total,
            preroll: l.preroll,
            tail: l.tail,
            next: 0,
            skip: 0,
            pos: 0,
            pend: Vec::new(),
            pend_at: 0,
            buf: Vec::new(),
        };
        f.seek(0);
        Some(f)
    }

    pub fn total_frames(&self) -> u64 {
        self.total
    }

    pub fn spf(&self) -> u64 {
        self.spf
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Position `frame` (output frames from the start of the sound).
    pub fn seek(&mut self, frame: u64) {
        let frame = frame.min(self.total);
        let abs = frame + self.delay;
        let k = (abs / self.spf) as usize;
        let start = k.saturating_sub(self.preroll);
        self.dec.reset();
        self.next = start;
        self.skip = abs - start as u64 * self.spf;
        self.pos = frame;
        self.pend.clear();
        self.pend_at = 0;
    }

    fn decode_next(&mut self) -> bool {
        let Some(&f) = self.frames.get(self.next) else { return false };
        self.next += 1;
        let n = (f.size as usize).saturating_add(self.tail);
        self.buf.resize(n, 0);
        let got = self.src.read_at(f.offset, &mut self.buf);
        self.buf.truncate(got);
        self.pend.clear();
        self.pend_at = 0;
        if got < f.size as usize {
            // the file shrank: silence keeps the timing
            self.pend.resize(self.spf as usize * self.channels, 0);
        } else {
            self.dec.decode(&self.buf, &mut self.pend);
            self.pend.resize(self.spf as usize * self.channels, 0);
        }
        true
    }
}

impl<D: FrameDecoder> Feed for Framed<D> {
    fn rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn read(&mut self, out: &mut Vec<i16>, frames: usize) -> usize {
        let ch = self.channels;
        let mut done = 0;
        while done < frames && self.pos < self.total {
            let left = (self.pend.len() - self.pend_at) / ch;
            if left == 0 {
                if !self.decode_next() {
                    self.total = self.pos;
                    break;
                }
                continue;
            }
            if self.skip > 0 {
                let d = (self.skip.min(left as u64)) as usize;
                self.pend_at += d * ch;
                self.skip -= d as u64;
                continue;
            }
            let n = left.min(frames - done).min((self.total - self.pos) as usize);
            out.extend_from_slice(&self.pend[self.pend_at..self.pend_at + n * ch]);
            self.pend_at += n * ch;
            self.pos += n as u64;
            done += n;
        }
        done
    }

    fn rewind(&mut self) -> bool {
        self.seek(0);
        true
    }

    fn seek_ms(&mut self, ms: u32) -> bool {
        self.seek(u64::from(ms) * u64::from(self.rate) / 1000);
        true
    }

    fn length_ms(&self) -> u32 {
        (self.total * 1000 / u64::from(self.rate)).min(i32::MAX as u64) as u32
    }
}

/// Converts interleaved `src` of `from` channels to `to` (1 / 2) channels, appending to `out`.
pub fn convert_channels(src: &[i16], from: usize, to: usize, out: &mut Vec<i16>) {
    if from == to || from == 0 {
        out.extend_from_slice(src);
        return;
    }
    for f in src.chunks_exact(from) {
        if to == 1 {
            out.push(((i32::from(f[0]) + i32::from(f[1])) / 2) as i16);
        } else {
            out.push(f[0]);
            out.push(f[if from > 1 { 1 } else { 0 }]);
        }
    }
}
