//! MPEG audio (MPEG-1 / 2 / 2.5, Layer I / II / III, CBR / VBR / free format): minimp3 (CC0, SSE2 / NEON),
//! built in (the `Win32\Mp3dec.asi` codec is not used).
//!
//! Open = a scan of the whole file (frame headers only):
//! 1. ID3v2 tags at the start and ID3v1 / APEv2 tags at the end are skipped.
//! 2. First frame: a valid header whose next frame header matches (version, layer, rate), or which ends the data;
//!    its version, layer and rate are kept. Later frames follow by length; junk between frames is skipped by a
//!    resync (header with the kept parameters, followed by another one or the end). A cut last frame is dropped.
//! 3. Free format (bitrate index 0): frame size = distance to the next header with the same fixed fields.
//! 4. A Xing / Info / VBRI frame (first frame) carries no audio and is dropped. Its LAME tag gives the encoder
//!    delay and padding: start trim = delay + 529 (decoder delay), end trim = padding - 529 (minimp3_ex rule).
//!
//! Output: rate and channels of the first frame (a frame with another channel count is converted). Seek: preroll
//! of the frames holding the bit reservoir (511 bytes) + 1 (overlap), at most 16.

use crate::framed::{convert_channels, FrameDecoder, FrameRef, Framed, Layout};
use crate::source::{self, Source};

/// minimp3 `mp3dec_t`.
#[repr(C)]
#[allow(dead_code)]
struct Mp3Dec {
    mdct_overlap: [[f32; 9 * 32]; 2],
    qmf_state: [f32; 15 * 2 * 32],
    reserv: i32,
    free_format_bytes: i32,
    header: [u8; 4],
    reserv_buf: [u8; 511],
}

/// minimp3 `mp3dec_frame_info_t`.
#[repr(C)]
#[derive(Default)]
struct FrameInfo {
    frame_bytes: i32,
    frame_offset: i32,
    channels: i32,
    hz: i32,
    layer: i32,
    bitrate_kbps: i32,
}

/// `MINIMP3_MAX_SAMPLES_PER_FRAME`.
const MAX_SAMPLES: usize = 1152 * 2;

extern "C" {
    fn mp3dec_init(dec: *mut Mp3Dec);
    fn mp3dec_decode_frame(dec: *mut Mp3Dec, mp3: *const u8, bytes: i32, pcm: *mut i16, info: *mut FrameInfo) -> i32;
}

/// A frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5.
    pub version: u8,
    /// 1, 2, 3.
    pub layer: u8,
    /// kbit/s; 0 = free format.
    pub kbps: u32,
    pub rate: u32,
    pub padding: bool,
    pub channels: usize,
}

const KBPS: [[u16; 15]; 6] = [
    // MPEG-1 layer I, II, III
    [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    // MPEG-2 / 2.5 layer I, II, III
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

impl Header {
    pub fn parse(h: &[u8]) -> Option<Header> {
        if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
            return None;
        }
        let version = (h[1] >> 3) & 3;
        let layer = 4 - ((h[1] >> 1) & 3);
        let br = usize::from(h[2] >> 4);
        let sr = usize::from((h[2] >> 2) & 3);
        if version == 1 || layer == 4 || br == 15 || sr == 3 {
            return None;
        }
        let row = (if version == 3 { 0 } else { 3 }) + usize::from(layer - 1);
        let base = [44100, 48000, 32000][sr];
        let rate = match version {
            3 => base,
            2 => base / 2,
            _ => base / 4,
        };
        Some(Header {
            version,
            layer,
            kbps: u32::from(KBPS[row][br]),
            rate,
            padding: h[2] & 2 != 0,
            channels: if h[3] >> 6 == 3 { 1 } else { 2 },
        })
    }

    /// Output frames of a frame.
    pub fn samples(&self) -> u32 {
        match (self.layer, self.version) {
            (1, _) => 384,
            (3, 0 | 2) => 576,
            _ => 1152,
        }
    }

    fn slot(&self) -> u32 {
        if self.layer == 1 {
            4
        } else {
            1
        }
    }

    /// Bytes of the frame without padding for a bitrate.
    fn bytes_at(&self, kbps: u32) -> u32 {
        let per = self.samples() / 8 / self.slot();
        per * kbps * 1000 / self.rate * self.slot()
    }

    /// Frame size with padding; `free` = size of a free-format frame without padding.
    pub fn size(&self, free: u32) -> u32 {
        let pad = if self.padding { self.slot() } else { 0 };
        if self.kbps == 0 {
            if free == 0 {
                0
            } else {
                free + pad
            }
        } else {
            self.bytes_at(self.kbps) + pad
        }
    }

    /// Same stream: version, layer, rate, free format or not.
    pub fn same_stream(&self, o: &Header) -> bool {
        self.version == o.version && self.layer == o.layer && self.rate == o.rate && (self.kbps == 0) == (o.kbps == 0)
    }

    /// Offset of a Xing / Info tag in the frame (after the side information).
    fn xing_offset(&self) -> usize {
        4 + match (self.version == 3, self.channels) {
            (true, 1) => 17,
            (true, _) => 32,
            (false, 1) => 9,
            (false, _) => 17,
        }
    }
}

/// Most bytes searched for the first frame.
const SYNC_SEARCH: u64 = 1 << 20;
/// Largest free-format frame (minimp3 `MAX_FREE_FORMAT_FRAME_SIZE`).
const MAX_FREE: u64 = 2304;

/// The frames of an MPEG audio stream in `[start, end)` of `src`.
pub struct Scan {
    pub frames: Vec<FrameRef>,
    pub first: Header,
    pub free: u32,
    /// LAME encoder delay / padding (output frames), when tagged.
    pub delay: u64,
    pub padding: u64,
    /// Xing / LAME tag found (the frame is not in `frames`).
    pub tagged: bool,
}

fn header_at(src: &mut Source, at: u64) -> Option<Header> {
    Header::parse(&src.array::<4>(at)?)
}

/// Free-format frame size (without padding) of the frame at `at`: distance to the next header of the stream.
fn free_size(src: &mut Source, at: u64, h: &Header, end: u64) -> u32 {
    let Some(first) = src.array::<4>(at) else { return 0 };
    let mut k = 4;
    while k < MAX_FREE && at + k + 4 <= end {
        if let Some(b) = src.array::<4>(at + k) {
            if b[0] == 0xFF && b[1] == first[1] && (b[2] & 0xFD) == (first[2] & 0xFD) {
                let pad = if h.padding { h.slot() } else { 0 };
                return (k as u32).saturating_sub(pad);
            }
        }
        k += 1;
    }
    0
}

/// A frame of the stream `like` at `at` whose next frame is one too (or which ends at `end`).
fn frame_at(src: &mut Source, at: u64, end: u64, like: Option<&Header>, free: &mut u32) -> Option<(Header, u32)> {
    let h = header_at(src, at)?;
    if like.is_some_and(|l| !l.same_stream(&h)) {
        return None;
    }
    if h.kbps == 0 && *free == 0 {
        *free = free_size(src, at, &h, end);
    }
    let size = h.size(*free);
    if size < 4 {
        return None;
    }
    let next = at + u64::from(size);
    if next > end {
        return None;
    }
    if next + 4 > end {
        return Some((h, size));
    }
    let n = header_at(src, next)?;
    h.same_stream(&n).then_some((h, size))
}

/// Next frame of the stream from `from`, searching at most `limit` bytes.
fn resync(src: &mut Source, from: u64, end: u64, like: Option<&Header>, free: &mut u32, limit: u64) -> Option<u64> {
    let stop = end.min(from.saturating_add(limit));
    let mut at = from;
    while at + 4 <= stop {
        let saved = *free;
        if frame_at(src, at, end, like, free).is_some() {
            return Some(at);
        }
        if like.is_none() {
            *free = saved;
        }
        at += 1;
    }
    None
}

/// Scans `[start, end)`.
pub fn scan(src: &mut Source, start: u64, end: u64) -> Option<Scan> {
    let start = source::skip_id3v2(src, start);
    let end = source::trim_tail_tags(src, start, end.min(src.len()));
    let mut free = 0u32;
    let mut at = resync(src, start, end, None, &mut free, SYNC_SEARCH)?;
    let first = header_at(src, at)?;
    let mut frames = Vec::new();
    while at + 4 <= end {
        match frame_at(src, at, end, Some(&first), &mut free).or_else(|| {
            // last frame: no next header to check
            let h = header_at(src, at).filter(|h| first.same_stream(h))?;
            let size = h.size(free);
            (size >= 4 && at + u64::from(size) <= end).then_some((h, size))
        }) {
            Some((_, size)) => {
                frames.push(FrameRef { offset: at, size });
                at += u64::from(size);
            }
            None => match resync(src, at + 1, end, Some(&first), &mut free, end - at) {
                Some(next) => at = next,
                None => break,
            },
        }
    }
    let mut scan = Scan { frames, first, free, delay: 0, padding: 0, tagged: false };
    read_tag(src, &mut scan);
    (!scan.frames.is_empty()).then_some(scan)
}

/// Xing / Info (+ LAME) or VBRI tag in the first frame: the frame is dropped; LAME gives delay and padding.
fn read_tag(src: &mut Source, scan: &mut Scan) {
    let Some(&f) = scan.frames.first() else { return };
    let data = src.bytes(f.offset, f.size as usize);
    let Some(h) = Header::parse(&data) else { return };
    let x = h.xing_offset();
    let xing = data.get(x..x + 4).is_some_and(|t| t == b"Xing" || t == b"Info");
    let vbri = data.get(36..40).is_some_and(|t| t == b"VBRI");
    if !xing && !vbri {
        return;
    }
    scan.frames.remove(0);
    scan.tagged = true;
    if !xing || h.layer != 3 {
        return;
    }
    let flags = data.get(x + 4..x + 8).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let mut lame = x + 8;
    for (bit, n) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
        if flags & bit != 0 {
            lame += n;
        }
    }
    // LAME tag: 9-byte encoder string, ..., delay / padding 12 + 12 bits at +21
    if let Some(t) = data.get(lame + 21..lame + 24) {
        if data.get(lame..lame + 4).is_some_and(|e| e == b"LAME" || e == b"Lavf" || e == b"Lavc" || e == b"GOGO") {
            let delay = u64::from(t[0]) << 4 | u64::from(t[1] >> 4);
            let padding = u64::from(t[1] & 15) << 8 | u64::from(t[2]);
            scan.delay = delay + 529;
            scan.padding = padding.saturating_sub(529);
        }
    }
}

/// The minimp3 decoder of one stream.
pub struct Mp3Decoder {
    dec: Box<Mp3Dec>,
    pcm: Box<[i16; MAX_SAMPLES]>,
    channels: usize,
    spf: usize,
}

// the decoder state is plain data owned by this value
unsafe impl Send for Mp3Decoder {}

impl Mp3Decoder {
    pub fn new(channels: usize, spf: usize) -> Self {
        // SAFETY: mp3dec_t is plain data; mp3dec_init sets what it needs
        let mut dec: Box<Mp3Dec> = Box::new(unsafe { core::mem::zeroed() });
        unsafe { mp3dec_init(&mut *dec) };
        Self { dec, pcm: Box::new([0; MAX_SAMPLES]), channels, spf }
    }
}

impl FrameDecoder for Mp3Decoder {
    fn reset(&mut self) {
        unsafe { mp3dec_init(&mut *self.dec) };
    }

    fn decode(&mut self, data: &[u8], out: &mut Vec<i16>) {
        let mut fi = FrameInfo::default();
        let n = unsafe {
            mp3dec_decode_frame(&mut *self.dec, data.as_ptr(), data.len() as i32, self.pcm.as_mut_ptr(), &mut fi)
        };
        let ch = fi.channels.clamp(1, 2) as usize;
        let n = (n.max(0) as usize).min(self.spf).min(MAX_SAMPLES / ch);
        // 0 samples: no frame, or a frame without its bit reservoir (after a seek): silence (padded by the caller)
        convert_channels(&self.pcm[..n * ch], ch, self.channels, out);
    }
}

/// Opens the MPEG audio stream in `[start, end)` of `src`.
pub fn open_range(mut src: Source, start: u64, end: u64) -> Option<Framed<Mp3Decoder>> {
    let s = scan(&mut src, start, end)?;
    let spf = u64::from(s.first.samples());
    // frames holding a full bit reservoir before the target, + 1 for the overlap
    let preroll = if s.first.layer == 3 {
        let avg = s.frames.iter().take(64).map(|f| u64::from(f.size)).sum::<u64>() / s.frames.len().min(64) as u64;
        (511 / avg.max(1) + 2).min(16) as usize
    } else {
        1
    };
    let tail = if s.free > 0 { 2 * (s.free as usize + 4) + 4 } else { 0 };
    let all = s.frames.len() as u64 * spf;
    let length = s.tagged.then(|| all.saturating_sub(s.delay + s.padding));
    let dec = Mp3Decoder::new(s.first.channels, spf as usize);
    let layout = Layout { rate: s.first.rate, channels: s.first.channels, spf, delay: s.delay, length, preroll, tail };
    Framed::new(src, s.frames, dec, layout)
}

pub fn open(src: Source) -> Option<Framed<Mp3Decoder>> {
    let len = src.len();
    open_range(src, 0, len)
}
