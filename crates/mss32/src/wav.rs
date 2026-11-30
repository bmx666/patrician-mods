//! RIFF WAVE images, decoded to interleaved 16-bit PCM.
//!
//! Formats: PCM 8 bit (unsigned) and 16 bit, IMA ADPCM (format 0x11, 4 bit; Microsoft / DVI block layout), mono or
//! stereo; the formats Miles 6 plays itself. Every sound effect of both games is IMA ADPCM, 44.1 kHz, block 1024
//! (mono) / 2048 (stereo).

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
pub const FORMAT_IMA_ADPCM: u16 = 0x11;

/// The `fmt ` and `data` chunks of an image.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub format: u16,
    pub channels: usize,
    pub rate: u32,
    pub bits: u16,
    pub block_align: usize,
    /// IMA ADPCM: frames per block (`fmt ` extension, else computed from the block size).
    pub block_frames: usize,
    /// `fact` chunk: frames of the whole sound (IMA ADPCM), when present.
    pub fact_frames: Option<usize>,
    pub data: core::ops::Range<usize>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Bytes of the image a RIFF header announces (`size` field + 8), from its first 8 bytes. `None` = not RIFF.
pub fn riff_len(head: &[u8]) -> Option<usize> {
    (head.len() >= 8 && &head[..4] == b"RIFF").then(|| le32(head, 4) as usize + 8)
}

/// Chunks of a RIFF WAVE image. `None` = not WAVE, no `fmt ` or no `data`.
pub fn parse(image: &[u8]) -> Option<Info> {
    if image.len() < 12 || &image[..4] != b"RIFF" || &image[8..12] != b"WAVE" {
        return None;
    }
    let end = riff_len(image)?.min(image.len());
    let mut fmt = None;
    let mut data = None;
    let mut fact = None;
    let mut at = 12;
    while at + 8 <= end {
        let id = &image[at..at + 4];
        let size = le32(image, at + 4) as usize;
        let body = at + 8;
        let body_end = body.saturating_add(size).min(end);
        match id {
            b"fmt " if body_end - body >= 16 => {
                let c = &image[body..body_end];
                let format = le16(c, 0);
                let channels = le16(c, 2) as usize;
                let rate = le32(c, 4);
                let block_align = le16(c, 12) as usize;
                let bits = le16(c, 14);
                let ext = if c.len() >= 20 && le16(c, 16) >= 2 { le16(c, 18) as usize } else { 0 };
                fmt = Some((format, channels, rate, bits, block_align, ext));
            }
            b"fact" if body_end - body >= 4 => fact = Some(le32(image, body) as usize),
            b"data" => data = Some(body..body_end),
            _ => {}
        }
        if data.is_some() && fmt.is_some() {
            break;
        }
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    let (format, channels, rate, bits, block_align, ext) = fmt?;
    let data = data?;
    let block_frames = if format == FORMAT_IMA_ADPCM {
        let computed = if channels > 0 && block_align > 4 * channels {
            (block_align - 4 * channels) * 2 / channels + 1
        } else {
            0
        };
        if ext > 0 && ext <= computed {
            ext
        } else {
            computed
        }
    } else {
        0
    };
    Some(Info { format, channels, rate, bits, block_align, block_frames, fact_frames: fact, data })
}

/// Decodes a whole image. `None` = not WAVE, a format Miles 6 does not play, or no channel / rate.
pub fn decode(image: &[u8]) -> Option<Pcm> {
    let info = parse(image)?;
    if !(1..=2).contains(&info.channels) || info.rate == 0 {
        return None;
    }
    let raw = &image[info.data.clone()];
    let data = match (info.format, info.bits) {
        (FORMAT_PCM, 8) => raw.iter().map(|&b| (i16::from(b) - 128) << 8).collect(),
        (FORMAT_PCM, 16) => raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect(),
        (FORMAT_IMA_ADPCM, 4) => {
            let mut v = ima_decode(raw, info.channels, info.block_align, info.block_frames)?;
            if let Some(n) = info.fact_frames {
                v.truncate(n.saturating_mul(info.channels));
            }
            v
        }
        _ => return None,
    };
    let mut pcm = Pcm { rate: info.rate, channels: info.channels, data };
    let whole = pcm.frames() * pcm.channels;
    pcm.data.truncate(whole);
    Some(pcm)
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
    if channels == 0 || block_align <= 4 * channels || block_frames == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() * 2 + 16);
    let mut frame = vec![0i16; channels * 8];
    for block in raw.chunks(block_align) {
        if block.len() < 4 * channels {
            break;
        }
        let mut st = [Ima::default(); 2];
        for (c, s) in st.iter_mut().enumerate().take(channels) {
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
            for c in 0..channels {
                for (k, &b) in group[4 * c..4 * c + 4].iter().enumerate() {
                    frame[(2 * k) * channels + c] = st[c].step(b & 15);
                    frame[(2 * k + 1) * channels + c] = st[c].step(b >> 4);
                }
            }
            let n = left.min(8);
            out.extend_from_slice(&frame[..n * channels]);
            left -= n;
        }
    }
    Some(out)
}

/// IMA ADPCM WAVE image of `pcm` (tests and tools): blocks of `block_align` bytes, `fact` chunk.
pub fn ima_encode(pcm: &Pcm, block_align: usize) -> Vec<u8> {
    let ch = pcm.channels;
    let block_frames = (block_align - 4 * ch) * 2 / ch + 1;
    let frames = pcm.frames();
    let mut data = Vec::new();
    let mut start = 0;
    // the step index carries over from block to block (stored in each header)
    let mut st = [Ima::default(); 2];
    while start < frames {
        let n = (frames - start).min(block_frames);
        for (c, s) in st.iter_mut().enumerate().take(ch) {
            let first = pcm.data[start * ch + c];
            s.predictor = i32::from(first);
            data.extend_from_slice(&first.to_le_bytes());
            data.extend_from_slice(&[s.index as u8, 0]);
        }
        let mut f = start + 1;
        while f < start + n {
            for (c, s) in st.iter_mut().enumerate().take(ch) {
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
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
    w.extend_from_slice(&20u32.to_le_bytes());
    w.extend_from_slice(&FORMAT_IMA_ADPCM.to_le_bytes());
    w.extend_from_slice(&(ch as u16).to_le_bytes());
    w.extend_from_slice(&pcm.rate.to_le_bytes());
    let avg = (pcm.rate as usize * block_align / block_frames) as u32;
    w.extend_from_slice(&avg.to_le_bytes());
    w.extend_from_slice(&(block_align as u16).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&(block_frames as u16).to_le_bytes());
    w.extend_from_slice(b"fact");
    w.extend_from_slice(&4u32.to_le_bytes());
    w.extend_from_slice(&(frames as u32).to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    if data.len() & 1 == 1 {
        w.push(0);
    }
    let riff = (w.len() - 8) as u32;
    w[4..8].copy_from_slice(&riff.to_le_bytes());
    w
}

/// PCM WAVE image (16 bit) of `pcm` (tests and tools).
pub fn pcm16_encode(pcm: &Pcm) -> Vec<u8> {
    let ch = pcm.channels as u16;
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&FORMAT_PCM.to_le_bytes());
    w.extend_from_slice(&ch.to_le_bytes());
    w.extend_from_slice(&pcm.rate.to_le_bytes());
    w.extend_from_slice(&(pcm.rate * u32::from(ch) * 2).to_le_bytes());
    w.extend_from_slice(&(ch * 2).to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&((pcm.data.len() * 2) as u32).to_le_bytes());
    for s in &pcm.data {
        w.extend_from_slice(&s.to_le_bytes());
    }
    let riff = (w.len() - 8) as u32;
    w[4..8].copy_from_slice(&riff.to_le_bytes());
    w
}
