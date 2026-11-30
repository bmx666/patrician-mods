//! RIFF WAVE (also RF64 / BW64), decoded to interleaved 16-bit PCM, streamed from the file with exact seek.
//!
//! Formats: PCM 8 (unsigned) / 16 / 24 / 32 bit and any container in between (top 16 bits kept), IEEE float 32 /
//! 64, A-law, mu-law, Microsoft ADPCM (own or standard coefficients), IMA ADPCM (format 0x11, 4 bit; Microsoft /
//! DVI block layout), MPEG audio in WAV (0x50, 0x55; [`crate::mp3`]), WAVE_FORMAT_EXTENSIBLE (subformat GUID).
//! Any channel count: more than 2 are downmixed to stereo ([`Downmix`], channel mask or the WAVE default
//! order). Every sound effect of both games is IMA ADPCM, 44.1 kHz, block 1024 (mono) / 2048 (stereo).
//!
//! Length: PCM-like = data bytes / block align; ADPCM = whole blocks + the frames of a short last block, cut to
//! the `fact` frame count when that is smaller.

use crate::framed::convert_channels;
use crate::mixer::Feed;
use crate::source::Source;

/// Decoded sound: interleaved 16-bit samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: usize,
    pub data: Vec<i16>,
}

impl Pcm {
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.data.len() / self.channels
        }
    }
}

pub const FORMAT_PCM: u16 = 1;
pub const FORMAT_MS_ADPCM: u16 = 2;
pub const FORMAT_FLOAT: u16 = 3;
pub const FORMAT_ALAW: u16 = 6;
pub const FORMAT_MULAW: u16 = 7;
pub const FORMAT_IMA_ADPCM: u16 = 0x11;
pub const FORMAT_MPEG: u16 = 0x50;
pub const FORMAT_MPEG_LAYER3: u16 = 0x55;
pub const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Standard Microsoft ADPCM coefficient pairs.
pub const MS_COEFS: [(i16, i16); 7] = [(256, 0), (512, -256), (0, 0), (192, 64), (240, 0), (460, -208), (392, -232)];

/// The `fmt ` and `data` chunks.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Format tag (EXTENSIBLE resolved to its subformat).
    pub format: u16,
    pub channels: usize,
    pub rate: u32,
    pub bits: u16,
    pub block_align: usize,
    /// Frames per block (ADPCM: `fmt ` extension, else computed from the block size; others 1).
    pub block_frames: usize,
    /// `fact` chunk: frames of the whole sound, when present.
    pub fact_frames: Option<u64>,
    /// Speaker mask (EXTENSIBLE); 0 = WAVE default order.
    pub channel_mask: u32,
    /// Microsoft ADPCM coefficients.
    pub coefs: Vec<(i16, i16)>,
    pub data: core::ops::Range<u64>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from(le32(b, at)) | u64::from(le32(b, at + 4)) << 32
}

/// Bytes of the image a RIFF header announces (`size` field + 8), from its first 8 bytes. `None` = not RIFF.
pub fn riff_len(head: &[u8]) -> Option<usize> {
    (head.len() >= 8 && &head[..4] == b"RIFF").then(|| le32(head, 4) as usize + 8)
}

/// Chunks of a WAVE file. `None` = not WAVE, no `fmt ` or no `data`.
pub fn parse_source(src: &mut Source) -> Option<Info> {
    let len = src.len();
    let head = src.array::<12>(0)?;
    let rf64 = &head[..4] == b"RF64" || &head[..4] == b"BW64";
    if !(&head[..4] == b"RIFF" || rf64) || &head[8..12] != b"WAVE" {
        return None;
    }
    let riff = u64::from(le32(&head, 4)) + 8;
    let end = if !rf64 && riff >= 12 && riff <= len { riff } else { len };
    let mut fmt: Option<Vec<u8>> = None;
    let mut data = None;
    let mut fact = None;
    let mut ds64_data = None;
    let mut at = 12u64;
    while at + 8 <= end {
        let h = src.array::<8>(at)?;
        let size = u64::from(le32(&h, 4));
        let body = at + 8;
        let body_end = body.saturating_add(size).min(end);
        match &h[..4] {
            b"fmt " if body_end - body >= 16 => fmt = Some(src.bytes(body, (body_end - body).min(4096) as usize)),
            b"fact" if body_end - body >= 4 => fact = src.array::<4>(body).map(|b| u64::from(le32(&b, 0))),
            b"ds64" if body_end - body >= 16 => ds64_data = src.array::<16>(body).map(|b| le64(&b, 8)),
            b"data" => {
                let size = match ds64_data {
                    Some(n) if size == 0xFFFF_FFFF => n,
                    _ if size == 0xFFFF_FFFF || size == 0 => end - body,
                    _ => size,
                };
                data = Some(body..body.saturating_add(size).min(end));
            }
            _ => {}
        }
        if data.is_some() && fmt.is_some() {
            break;
        }
        if &h[..4] == b"data" {
            let d = data.clone()?;
            at = d.end + (d.end - d.start) % 2;
            continue;
        }
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    let c = fmt?;
    let data = data?;
    let mut format = le16(&c, 0);
    let channels = le16(&c, 2) as usize;
    let rate = le32(&c, 4);
    let block_align = le16(&c, 12) as usize;
    let bits = le16(&c, 14);
    let cb = if c.len() >= 18 { (le16(&c, 16) as usize).min(c.len() - 18) } else { 0 };
    let ext = c.get(18..18 + cb).unwrap_or(&[]);
    let mut channel_mask = 0;
    if format == FORMAT_EXTENSIBLE && ext.len() >= 22 {
        channel_mask = le32(ext, 2);
        format = le16(ext, 6);
    }
    let mut coefs = Vec::new();
    let block_frames = match format {
        FORMAT_IMA_ADPCM => {
            let computed = if channels > 0 && block_align > 4 * channels {
                (block_align - 4 * channels) * 2 / channels + 1
            } else {
                0
            };
            let given = if ext.len() >= 2 { le16(ext, 0) as usize } else { 0 };
            if given > 0 && given <= computed {
                given
            } else {
                computed
            }
        }
        FORMAT_MS_ADPCM => {
            let computed = if channels > 0 && block_align > 7 * channels {
                (block_align - 7 * channels) * 2 / channels + 2
            } else {
                0
            };
            if ext.len() >= 4 {
                let n = le16(ext, 2) as usize;
                coefs = (0..n)
                    .take_while(|i| 4 + 4 * i + 4 <= ext.len())
                    .map(|i| (le16(ext, 4 + 4 * i) as i16, le16(ext, 6 + 4 * i) as i16))
                    .collect();
            }
            let given = if ext.len() >= 2 { le16(ext, 0) as usize } else { 0 };
            if given > 0 && given <= computed {
                given
            } else {
                computed
            }
        }
        _ => 1,
    };
    if coefs.is_empty() {
        coefs = MS_COEFS.to_vec();
    }
    Some(Info { format, channels, rate, bits, block_align, block_frames, fact_frames: fact, channel_mask, coefs, data })
}

/// Chunks of a WAVE image.
pub fn parse(image: &[u8]) -> Option<Info> {
    parse_source(&mut Source::memory(image.to_vec()))
}

// ---- sample formats ----

fn alaw(a: u8) -> i16 {
    let a = a ^ 0x55;
    let mut t = i32::from(a & 0x0F) << 4;
    let seg = (a & 0x70) >> 4;
    match seg {
        0 => t += 8,
        1 => t += 0x108,
        _ => t = (t + 0x108) << (seg - 1),
    }
    (if a & 0x80 != 0 { t } else { -t }) as i16
}

fn mulaw(u: u8) -> i16 {
    let u = !u;
    let t = ((i32::from(u & 0x0F) << 3) + 0x84) << ((u & 0x70) >> 4);
    (if u & 0x80 != 0 { 0x84 - t } else { t - 0x84 }) as i16
}

fn float_to_i16(x: f64) -> i16 {
    (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// Samples of PCM-like data (whole frames), all channels.
fn decode_plain(info: &Info, raw: &[u8], out: &mut Vec<i16>) -> bool {
    let ch = info.channels;
    let size = info.block_align / ch.max(1);
    if size == 0 {
        return false;
    }
    let raw = &raw[..raw.len() / info.block_align * info.block_align];
    match (info.format, size) {
        (FORMAT_PCM, 1) => out.extend(raw.iter().map(|&b| (i16::from(b) - 128) << 8)),
        (FORMAT_PCM, _) => out.extend(raw.chunks_exact(size).map(|c| i16::from_le_bytes([c[size - 2], c[size - 1]]))),
        (FORMAT_FLOAT, 4) => out.extend(
            raw.chunks_exact(4).map(|c| float_to_i16(f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]])))),
        ),
        (FORMAT_FLOAT, 8) => {
            out.extend(raw.chunks_exact(8).map(|c| float_to_i16(f64::from_le_bytes(c.try_into().unwrap_or([0; 8])))))
        }
        (FORMAT_ALAW, 1) => out.extend(raw.iter().map(|&b| alaw(b))),
        (FORMAT_MULAW, 1) => out.extend(raw.iter().map(|&b| mulaw(b))),
        _ => return false,
    }
    true
}

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
    118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
    1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
    6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];
const INDEX: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// One IMA ADPCM channel state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ima {
    pub predictor: i32,
    pub index: i32,
}

impl Ima {
    /// Next sample from a 4-bit code.
    pub fn step(&mut self, code: u8) -> i16 {
        let step = STEPS[self.index as usize];
        let mut diff = step >> 3;
        if code & 4 != 0 {
            diff += step;
        }
        if code & 2 != 0 {
            diff += step >> 1;
        }
        if code & 1 != 0 {
            diff += step >> 2;
        }
        self.predictor = if code & 8 != 0 { self.predictor - diff } else { self.predictor + diff }.clamp(-32768, 32767);
        self.index = (self.index + INDEX[usize::from(code & 15)]).clamp(0, 88);
        self.predictor as i16
    }

    /// The 4-bit code nearest to `sample` (encoder; tests and synthetic sounds), state advanced as the decoder.
    pub fn encode(&mut self, sample: i16) -> u8 {
        let step = STEPS[self.index as usize];
        let mut diff = i32::from(sample) - self.predictor;
        let mut code = 0u8;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        let mut s = step;
        for bit in [4u8, 2, 1] {
            if diff >= s {
                code |= bit;
                diff -= s;
            }
            s >>= 1;
        }
        self.step(code);
        code
    }
}

/// IMA ADPCM blocks (per channel: header predictor i16, index u8, reserved u8 = first sample; then groups of 4
/// bytes per channel = 8 samples, low nibble first). A short last block gives what it holds.
pub fn ima_decode(raw: &[u8], channels: usize, block_align: usize, block_frames: usize) -> Option<Vec<i16>> {
    let mut out = Vec::with_capacity(raw.len() * 2 + 16);
    ima_blocks(raw, channels, block_align, block_frames, &mut out).then_some(out)
}

fn ima_blocks(raw: &[u8], channels: usize, block_align: usize, block_frames: usize, out: &mut Vec<i16>) -> bool {
    if channels == 0 || block_align <= 4 * channels || block_frames == 0 {
        return false;
    }
    let mut frame = vec![0i16; channels * 8];
    let mut st = vec![Ima::default(); channels];
    for block in raw.chunks(block_align) {
        if block.len() < 4 * channels {
            break;
        }
        for (c, s) in st.iter_mut().enumerate() {
            let h = &block[4 * c..4 * c + 4];
            s.predictor = i32::from(i16::from_le_bytes([h[0], h[1]]));
            s.index = i32::from(h[2]).min(88);
            out.push(s.predictor as i16);
        }
        let mut left = block_frames - 1;
        let body = &block[4 * channels..];
        for group in body.chunks_exact(4 * channels) {
            if left == 0 {
                break;
            }
            for (c, s) in st.iter_mut().enumerate() {
                for (k, &b) in group[4 * c..4 * c + 4].iter().enumerate() {
                    frame[(2 * k) * channels + c] = s.step(b & 15);
                    frame[(2 * k + 1) * channels + c] = s.step(b >> 4);
                }
            }
            let n = left.min(8);
            out.extend_from_slice(&frame[..n * channels]);
            left -= n;
        }
    }
    true
}

const MS_ADAPT: [i32; 16] = [230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230];

/// Microsoft ADPCM blocks (per channel: predictor index, delta, sample 1, sample 2; output sample 2, sample 1,
/// then nibbles high first, channels alternating). A short last block gives what it holds.
pub fn ms_adpcm_decode(
    raw: &[u8],
    channels: usize,
    block_align: usize,
    block_frames: usize,
    coefs: &[(i16, i16)],
    out: &mut Vec<i16>,
) -> bool {
    if channels == 0 || block_align <= 7 * channels || block_frames < 2 || coefs.is_empty() {
        return false;
    }
    let ch = channels;
    let mut c1 = vec![0i32; ch];
    let mut c2 = vec![0i32; ch];
    let mut delta = vec![0i32; ch];
    let mut s1 = vec![0i32; ch];
    let mut s2 = vec![0i32; ch];
    for block in raw.chunks(block_align) {
        if block.len() < 7 * ch {
            break;
        }
        for c in 0..ch {
            let (a, b) = coefs[usize::from(block[c]).min(coefs.len() - 1)];
            c1[c] = i32::from(a);
            c2[c] = i32::from(b);
            delta[c] = i32::from(le16(block, ch + 2 * c) as i16);
            s1[c] = i32::from(le16(block, 3 * ch + 2 * c) as i16);
            s2[c] = i32::from(le16(block, 5 * ch + 2 * c) as i16);
        }
        out.extend(s2.iter().map(|&s| s as i16));
        out.extend(s1.iter().map(|&s| s as i16));
        let mut left = (block_frames - 2) * ch;
        let mut c = 0;
        'block: for &b in &block[7 * ch..] {
            for n in [b >> 4, b & 15] {
                if left == 0 {
                    break 'block;
                }
                let signed = i32::from(((n << 4) as i8) >> 4);
                let pred = (s1[c] * c1[c] + s2[c] * c2[c]) >> 8;
                let s = (pred + signed * delta[c]).clamp(-32768, 32767);
                s2[c] = s1[c];
                s1[c] = s;
                delta[c] = (MS_ADAPT[usize::from(n)] * delta[c] >> 8).max(16);
                out.push(s as i16);
                left -= 1;
                c = (c + 1) % ch;
            }
        }
        // a short block: whole frames only
        let extra = (out.len()) % ch;
        out.truncate(out.len() - extra);
    }
    true
}

// ---- downmix ----

const K: f32 = core::f32::consts::FRAC_1_SQRT_2;

/// Weights of more than 2 channels onto stereo; each side sums to 1 (no clipping).
#[derive(Clone, Debug)]
pub struct Downmix {
    w: Vec<(f32, f32)>,
}

/// WAVE default speakers of a channel count.
fn default_mask(channels: usize) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x70F,
        8 => 0x63F,
        _ => 0x63F,
    }
}

impl Downmix {
    pub fn new(channels: usize, mask: u32) -> Self {
        let mask = if mask != 0 && mask.count_ones() as usize >= channels { mask } else { default_mask(channels) };
        let mut bits = (0..32).filter(|b| mask & (1 << b) != 0);
        let mut w: Vec<(f32, f32)> = (0..channels)
            .map(|_| match bits.next() {
                Some(0 | 6) => (1.0, 0.0),    // FL, FLC
                Some(1 | 7) => (0.0, 1.0),    // FR, FRC
                Some(2) => (K, K),            // FC
                Some(3) => (0.0, 0.0),        // LFE
                Some(4 | 9 | 12 | 15) => (K, 0.0), // BL, SL, TFL, TBL
                Some(5 | 10 | 14 | 17) => (0.0, K), // BR, SR, TFR, TBR
                _ => (0.5, 0.5),              // BC, TC, TFC, TBC, others
            })
            .collect();
        let (sl, sr) = w.iter().fold((0.0, 0.0), |(a, b), &(l, r)| (a + l, b + r));
        for x in &mut w {
            x.0 /= sl.max(1e-6);
            x.1 /= sr.max(1e-6);
        }
        Self { w }
    }

    /// Interleaved frames of all channels -> stereo, appended.
    pub fn apply(&self, src: &[i16], out: &mut Vec<i16>) {
        for f in src.chunks_exact(self.w.len()) {
            let (mut l, mut r) = (0f32, 0f32);
            for (&x, &(a, b)) in f.iter().zip(&self.w) {
                l += f32::from(x) * a;
                r += f32::from(x) * b;
            }
            out.push(l.round().clamp(-32768.0, 32767.0) as i16);
            out.push(r.round().clamp(-32768.0, 32767.0) as i16);
        }
    }
}

// ---- stream ----

/// Frames decoded at a time.
const CHUNK_FRAMES: usize = 4096;

/// A WAVE file played from its `data` chunk.
pub struct WavFeed {
    src: Source,
    info: Info,
    out_channels: usize,
    downmix: Option<Downmix>,
    total: u64,
    pos: u64,
    next_block: u64,
    skip: u64,
    raw: Vec<u8>,
    all: Vec<i16>,
    pend: Vec<i16>,
    pend_at: usize,
}

impl WavFeed {
    /// Frames of the sound.
    fn length(info: &Info) -> u64 {
        let bytes = info.data.end - info.data.start;
        let ba = info.block_align as u64;
        let ch = info.channels as u64;
        match info.format {
            FORMAT_IMA_ADPCM | FORMAT_MS_ADPCM => {
                let head = if info.format == FORMAT_IMA_ADPCM { 4 * ch } else { 7 * ch };
                let whole = bytes / ba * info.block_frames as u64;
                let r = bytes % ba;
                let part = if r < head {
                    0
                } else if info.format == FORMAT_IMA_ADPCM {
                    1 + (r - head) / (4 * ch) * 8
                } else {
                    2 + (r - head) * 2 / ch
                };
                (whole + part.min(info.block_frames as u64)).min(info.fact_frames.unwrap_or(u64::MAX))
            }
            _ => bytes / ba,
        }
    }

    pub fn open(mut src: Source) -> Option<Box<dyn Feed>> {
        let info = parse_source(&mut src)?;
        if info.channels == 0 || info.rate == 0 {
            return None;
        }
        if info.format == FORMAT_MPEG_LAYER3 || info.format == FORMAT_MPEG {
            let (start, end) = (info.data.start, info.data.end);
            return crate::mp3::open_range(src, start, end).map(|f| Box::new(f) as Box<dyn Feed>);
        }
        let ok = match info.format {
            FORMAT_PCM => (1..=4).contains(&(info.block_align / info.channels)),
            FORMAT_FLOAT => [4, 8].contains(&(info.block_align / info.channels)),
            FORMAT_ALAW | FORMAT_MULAW => info.block_align / info.channels == 1,
            FORMAT_IMA_ADPCM => info.block_frames > 0 && info.block_align > 4 * info.channels,
            FORMAT_MS_ADPCM => info.block_frames >= 2 && info.block_align > 7 * info.channels,
            _ => false,
        };
        if !ok || info.block_align == 0 || info.block_align % info.channels != 0 && info.block_frames == 1 {
            return None;
        }
        let total = Self::length(&info);
        let out_channels = info.channels.min(2);
        let downmix = (info.channels > 2).then(|| Downmix::new(info.channels, info.channel_mask));
        Some(Box::new(Self {
            src,
            info,
            out_channels,
            downmix,
            total,
            pos: 0,
            next_block: 0,
            skip: 0,
            raw: Vec::new(),
            all: Vec::new(),
            pend: Vec::new(),
            pend_at: 0,
        }))
    }

    fn seek_frame(&mut self, frame: u64) {
        let frame = frame.min(self.total);
        let bf = self.info.block_frames as u64;
        self.next_block = frame / bf;
        self.skip = frame % bf;
        self.pos = frame;
        self.pend.clear();
        self.pend_at = 0;
    }

    fn fill(&mut self) -> bool {
        let i = &self.info;
        let blocks = (CHUNK_FRAMES / i.block_frames).max(1) as u64;
        let ba = i.block_align as u64;
        let at = i.data.start + self.next_block * ba;
        if at >= i.data.end {
            return false;
        }
        let n = (blocks * ba).min(i.data.end - at) as usize;
        self.raw.resize(n, 0);
        let got = self.src.read_at(at, &mut self.raw);
        self.raw.truncate(got);
        self.next_block += blocks;
        self.all.clear();
        let ok = match i.format {
            FORMAT_IMA_ADPCM => ima_blocks(&self.raw, i.channels, i.block_align, i.block_frames, &mut self.all),
            FORMAT_MS_ADPCM => {
                ms_adpcm_decode(&self.raw, i.channels, i.block_align, i.block_frames, &i.coefs, &mut self.all)
            }
            _ => decode_plain(i, &self.raw, &mut self.all),
        };
        if !ok || self.all.len() < i.channels {
            return false;
        }
        self.pend.clear();
        self.pend_at = 0;
        match &self.downmix {
            Some(d) => d.apply(&self.all, &mut self.pend),
            None => convert_channels(&self.all, i.channels, self.out_channels, &mut self.pend),
        }
        true
    }
}

impl Feed for WavFeed {
    fn rate(&self) -> u32 {
        self.info.rate
    }

    fn channels(&self) -> usize {
        self.out_channels
    }

    fn read(&mut self, out: &mut Vec<i16>, frames: usize) -> usize {
        let ch = self.out_channels;
        let mut done = 0;
        while done < frames && self.pos < self.total {
            let left = (self.pend.len() - self.pend_at) / ch;
            if left == 0 {
                if !self.fill() {
                    self.total = self.pos;
                    break;
                }
                continue;
            }
            if self.skip > 0 {
                let d = self.skip.min(left as u64) as usize;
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
        self.seek_frame(0);
        true
    }

    fn seek_ms(&mut self, ms: u32) -> bool {
        self.seek_frame(u64::from(ms) * u64::from(self.info.rate) / 1000);
        true
    }

    fn length_ms(&self) -> u32 {
        (self.total * 1000 / u64::from(self.info.rate)).min(i32::MAX as u64) as u32
    }
}

/// Decodes a whole image. `None` = not WAVE, an unknown format, or no channel / rate.
pub fn decode(image: &[u8]) -> Option<Pcm> {
    crate::decode::read_all(WavFeed::open(Source::memory(image.to_vec()))?)
}

// ---- encoders (tests and tools) ----

#[allow(clippy::too_many_arguments)]
fn wave(format: u16, channels: u16, rate: u32, block_align: u16, bits: u16, ext: &[u8], extra: &[u8], data: &[u8]) -> Vec<u8> {
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
    let fmt_len = 16 + if ext.is_empty() { 0 } else { 2 + ext.len() };
    w.extend_from_slice(&(fmt_len as u32).to_le_bytes());
    w.extend_from_slice(&format.to_le_bytes());
    w.extend_from_slice(&channels.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
    w.extend_from_slice(&block_align.to_le_bytes());
    w.extend_from_slice(&bits.to_le_bytes());
    if !ext.is_empty() {
        w.extend_from_slice(&(ext.len() as u16).to_le_bytes());
        w.extend_from_slice(ext);
    }
    w.extend_from_slice(extra);
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(data);
    if data.len() & 1 == 1 {
        w.push(0);
    }
    let riff = (w.len() - 8) as u32;
    w[4..8].copy_from_slice(&riff.to_le_bytes());
    w
}

/// WAVE image of raw sample data in any format (tests and tools); `ext` = `fmt ` extension after cbSize.
pub fn wave_image(format: u16, channels: u16, rate: u32, block_align: u16, bits: u16, ext: &[u8], data: &[u8]) -> Vec<u8> {
    wave(format, channels, rate, block_align, bits, ext, &[], data)
}

/// IMA ADPCM WAVE image of `pcm` (tests and tools): blocks of `block_align` bytes, `fact` chunk.
pub fn ima_encode(pcm: &Pcm, block_align: usize) -> Vec<u8> {
    let ch = pcm.channels;
    let block_frames = (block_align - 4 * ch) * 2 / ch + 1;
    let frames = pcm.frames();
    let mut data = Vec::new();
    let mut start = 0;
    // the step index carries over from block to block (stored in each header)
    let mut st = vec![Ima::default(); ch];
    while start < frames {
        let n = (frames - start).min(block_frames);
        for (c, s) in st.iter_mut().enumerate() {
            let first = pcm.data[start * ch + c];
            s.predictor = i32::from(first);
            data.extend_from_slice(&first.to_le_bytes());
            data.extend_from_slice(&[s.index as u8, 0]);
        }
        let mut f = start + 1;
        while f < start + n {
            for (c, s) in st.iter_mut().enumerate() {
                let mut bytes = [0u8; 4];
                for (k, b) in bytes.iter_mut().enumerate() {
                    let get = |i: usize| if i < start + n { pcm.data[i * ch + c] } else { 0 };
                    let lo = s.encode(get(f + 2 * k));
                    let hi = s.encode(get(f + 2 * k + 1));
                    *b = lo | hi << 4;
                }
                data.extend_from_slice(&bytes);
            }
            f += 8;
        }
        start += n;
    }
    let mut fact = b"fact".to_vec();
    fact.extend_from_slice(&4u32.to_le_bytes());
    fact.extend_from_slice(&(frames as u32).to_le_bytes());
    let ext = (block_frames as u16).to_le_bytes();
    wave(FORMAT_IMA_ADPCM, ch as u16, pcm.rate, block_align as u16, 4, &ext, &fact, &data)
}

/// PCM WAVE image (16 bit) of `pcm` (tests and tools).
pub fn pcm16_encode(pcm: &Pcm) -> Vec<u8> {
    let ch = pcm.channels as u16;
    let data: Vec<u8> = pcm.data.iter().flat_map(|s| s.to_le_bytes()).collect();
    wave(FORMAT_PCM, ch, pcm.rate, ch * 2, 16, &[], &[], &data)
}
