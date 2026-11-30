//! AAC: FAAD3 (LGPL-2.1-or-later, `crates/asi-aac/faad3`), built in (the `Win32\Aacdec.asi` codec is not used).
//!
//! - Profiles: AAC-LC, HE-AAC v1 (SBR), HE-AAC v2 (PS); up to 8 channels (coupling channels included), downmixed
//!   by FAAD3 to stereo; 960-sample frames (DAB+); DRC data read, not applied.
//! - Containers: ADTS (`.aac`, ID3v2 / ID3v1 / APEv2 tags skipped; frames indexed by their headers) and MP4 / M4A
//!   ([`crate::mp4`], raw access units + AudioSpecificConfig).
//! - Open: the index is built; frames are decoded until the first PCM to learn rate, channels, frame size and
//!   decoder delay (implicit SBR / PS show only there); the decoder is then flushed.
//! - Gapless: start trim = container priming (MP4; at the output rate) + FAAD3 decoder delay (SBR 962); length
//!   from the container (MP4), else frames * frame size - start trim. ADTS has no priming data.
//! - Seek: preroll 3 frames (overlap, SBR history).

use crate::framed::{convert_channels, FrameDecoder, FrameRef, Framed, Layout};
use crate::mp4;
use crate::source::{self, Source};
use core::ffi::c_void;

/// FAAD3 `faad_config`.
#[repr(C)]
#[allow(dead_code)]
struct Config {
    struct_size: u32,
    stream_format: u32,
    output_format: u32,
    downmix_mode: u32,
    drc_cut: u8,
    drc_boost: u8,
    drc_target_level: f32,
}

/// FAAD3 `faad_stream_info`.
#[repr(C)]
#[derive(Default)]
struct Info {
    struct_size: u32,
    sample_rate: u32,
    channels: u32,
    object_type: u32,
    decoder_delay: u32,
    frame_samples: u32,
    max_output_bytes: u32,
    channel_mask: u32,
    flags: u32,
    drc_ref_level: f32,
}

impl Info {
    fn new() -> Self {
        Info { struct_size: core::mem::size_of::<Info>() as u32, ..Default::default() }
    }
}

const FAAD_OK: i32 = 0;
const STREAM_RAW: u32 = 0;
const STREAM_ADTS: u32 = 1;
const OUTPUT_16BIT: u32 = 1;
const DOWNMIX_STEREO: u32 = 3;

extern "C" {
    fn faad_config_init(config: *mut Config, size: u32) -> i32;
    fn faad_decoder_open(config: *const Config, asc: *const u8, asc_len: u32, out: *mut *mut c_void) -> i32;
    fn faad_decoder_close(dec: *mut *mut c_void) -> i32;
    fn faad_decoder_get_info(dec: *const c_void, info: *mut Info) -> i32;
    fn faad_decoder_flush(dec: *mut c_void) -> i32;
    fn faad_decode_frame(
        dec: *mut c_void,
        input: *const u8,
        in_bytes: u32,
        used: *mut u32,
        out: *mut c_void,
        out_cap: u32,
        wrote: *mut u32,
        flags: *mut u32,
    ) -> i32;
}

/// Frames tried at open for the first PCM.
const PROBE: usize = 16;
/// Frames decoded and dropped before a seek target.
const PREROLL: usize = 3;
/// PCM buffer floor: 2048 samples x 8 channels x 2 bytes.
const MIN_OUT: usize = 2048 * 8;

/// One FAAD3 decoder.
pub struct Faad {
    dec: *mut c_void,
    out: Vec<i16>,
    /// Output frames per frame and channels the stream plays at (set after the probe).
    spf: usize,
    channels: usize,
}

// the decoder handle belongs to this value alone
unsafe impl Send for Faad {}

impl Drop for Faad {
    fn drop(&mut self) {
        unsafe { faad_decoder_close(&mut self.dec) };
    }
}

/// Output format found by the probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: usize,
    pub frame_samples: usize,
    pub delay: u32,
}

impl Faad {
    /// ADTS (`asc` None) or raw access units with their AudioSpecificConfig.
    pub fn open(asc: Option<&[u8]>) -> Option<Self> {
        // SAFETY: faad_config is plain data; faad_config_init fills it
        let mut cfg: Config = unsafe { core::mem::zeroed() };
        let mut info = Info::new();
        let mut f = Faad { dec: core::ptr::null_mut(), out: Vec::new(), spf: 0, channels: 0 };
        unsafe {
            if faad_config_init(&mut cfg, core::mem::size_of::<Config>() as u32) != FAAD_OK {
                return None;
            }
            cfg.stream_format = if asc.is_some() { STREAM_RAW } else { STREAM_ADTS };
            cfg.output_format = OUTPUT_16BIT;
            cfg.downmix_mode = DOWNMIX_STEREO;
            let (p, n) = asc.map_or((core::ptr::null(), 0), |a| (a.as_ptr(), a.len() as u32));
            if faad_decoder_open(&cfg, p, n, &mut f.dec) != FAAD_OK || f.dec.is_null() {
                return None;
            }
            if faad_decoder_get_info(f.dec, &mut info) != FAAD_OK {
                return None;
            }
        }
        f.out = vec![0; (info.max_output_bytes as usize / 2).max(MIN_OUT)];
        Some(f)
    }

    /// One frame: the PCM samples (interleaved) and their channel count; None = nothing emitted.
    fn run(&mut self, data: &[u8]) -> Option<(usize, usize)> {
        let (mut used, mut wrote, mut flags) = (0u32, 0u32, 0u32);
        let st = unsafe {
            faad_decode_frame(
                self.dec,
                data.as_ptr(),
                data.len() as u32,
                &mut used,
                self.out.as_mut_ptr().cast(),
                (self.out.len() * 2) as u32,
                &mut wrote,
                &mut flags,
            )
        };
        if st != FAAD_OK || wrote == 0 {
            return None;
        }
        let mut info = Info::new();
        if unsafe { faad_decoder_get_info(self.dec, &mut info) } != FAAD_OK || info.channels == 0 {
            return None;
        }
        Some(((wrote as usize / 2).min(self.out.len()), info.channels as usize))
    }

    /// Decodes frames until PCM comes out: the format. The decoder is flushed afterwards.
    fn probe(&mut self, src: &mut Source, frames: &[FrameRef]) -> Option<Format> {
        let mut found = None;
        for f in frames.iter().take(PROBE) {
            let data = src.bytes(f.offset, f.size as usize);
            if self.run(&data).is_some() {
                let mut info = Info::new();
                if unsafe { faad_decoder_get_info(self.dec, &mut info) } == FAAD_OK {
                    found = Some(Format {
                        rate: info.sample_rate,
                        channels: info.channels as usize,
                        frame_samples: if info.frame_samples > 0 { info.frame_samples as usize } else { 1024 },
                        delay: info.decoder_delay,
                    });
                }
                break;
            }
        }
        unsafe { faad_decoder_flush(self.dec) };
        let f = found.filter(|f| f.rate > 0 && (1..=2).contains(&f.channels))?;
        self.spf = f.frame_samples;
        self.channels = f.channels;
        Some(f)
    }
}

impl FrameDecoder for Faad {
    fn reset(&mut self) {
        unsafe { faad_decoder_flush(self.dec) };
    }

    fn decode(&mut self, data: &[u8], out: &mut Vec<i16>) {
        let Some((n, ch)) = self.run(data) else { return };
        let n = (n / ch).min(self.spf) * ch;
        let pcm = core::mem::take(&mut self.out);
        convert_channels(&pcm[..n], ch, self.channels, out);
        self.out = pcm;
    }
}

/// ADTS header fields that stay the same in a stream: profile, rate index, channel configuration.
fn adts_key(h: &[u8]) -> Option<(u8, u8, u8)> {
    if h.len() < 7 || h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
        return None; // syncword, layer 0
    }
    let sf = (h[2] >> 2) & 15;
    if sf > 12 {
        return None;
    }
    Some((h[2] >> 6, sf, (h[2] & 1) << 2 | h[3] >> 6))
}

/// Size of the ADTS frame whose header is `h` (header included); 0 = not a header.
pub fn adts_size(h: &[u8]) -> usize {
    if adts_key(h).is_none() {
        return 0;
    }
    let n = usize::from(h[3] & 3) << 11 | usize::from(h[4]) << 3 | usize::from(h[5] >> 5);
    let header = if h[1] & 1 != 0 { 7 } else { 9 };
    if n > header {
        n
    } else {
        0
    }
}

/// An ADTS frame of the stream `key` at `at`, followed by another one or the end.
fn adts_at(src: &mut Source, at: u64, end: u64, key: Option<(u8, u8, u8)>) -> Option<(u32, (u8, u8, u8))> {
    let h = src.array::<7>(at)?;
    let k = adts_key(&h)?;
    if key.is_some_and(|key| key != k) {
        return None;
    }
    let size = adts_size(&h) as u64;
    if size == 0 || at + size > end {
        return None;
    }
    if at + size + 7 > end {
        return Some((size as u32, k));
    }
    let n = src.array::<7>(at + size)?;
    (adts_key(&n) == Some(k)).then_some((size as u32, k))
}

/// Most bytes searched for the first ADTS frame.
const SYNC_SEARCH: u64 = 1 << 20;

/// The ADTS frames of `src`.
pub fn adts_frames(src: &mut Source) -> Option<Vec<FrameRef>> {
    let start = source::skip_id3v2(src, 0);
    let end = source::trim_tail_tags(src, start, src.len());
    let mut at = start;
    let mut key = None;
    while at + 7 <= end && at < start + SYNC_SEARCH {
        if let Some((_, k)) = adts_at(src, at, end, None) {
            key = Some(k);
            break;
        }
        at += 1;
    }
    let key = key?;
    let mut frames = Vec::new();
    while at + 7 <= end {
        let found = adts_at(src, at, end, Some(key)).map(|(s, _)| s).or_else(|| {
            // a frame followed by junk
            let h = src.array::<7>(at)?;
            let size = adts_size(&h) as u64;
            (adts_key(&h) == Some(key) && size > 0 && at + size <= end).then_some(size as u32)
        });
        match found {
            Some(size) => {
                frames.push(FrameRef { offset: at, size });
                at += u64::from(size);
            }
            None => {
                at += 1;
                while at + 7 <= end && adts_at(src, at, end, Some(key)).is_none() {
                    at += 1;
                }
            }
        }
    }
    (!frames.is_empty()).then_some(frames)
}

/// `priming` / `length` in container units at a timescale (MP4); None = none (ADTS).
fn open_frames(
    mut src: Source,
    frames: Vec<FrameRef>,
    asc: Option<&[u8]>,
    priming: Option<(u64, u32)>,
    length: Option<u64>,
) -> Option<Framed<Faad>> {
    let mut dec = Faad::open(asc)?;
    let f = dec.probe(&mut src, &frames)?;
    // container units -> output frames
    let scale = |n: u64, ts: u32| (u128::from(n) * u128::from(f.rate) / u128::from(ts.max(1))) as u64;
    let prime = priming.map_or(0, |(p, ts)| scale(p, ts));
    let length = length.and_then(|n| priming.map(|(_, ts)| scale(n, ts)));
    let layout = Layout {
        rate: f.rate,
        channels: f.channels,
        spf: f.frame_samples as u64,
        delay: prime + u64::from(f.delay),
        length,
        preroll: PREROLL,
        tail: 0,
    };
    Framed::new(src, frames, dec, layout)
}

/// An ADTS stream.
pub fn open_adts(mut src: Source) -> Option<Framed<Faad>> {
    let frames = adts_frames(&mut src)?;
    open_frames(src, frames, None, None, None)
}

/// The AAC track of an MP4 / M4A file.
pub fn open_mp4(mut src: Source) -> Option<Framed<Faad>> {
    let t = mp4::track(&mut src)?;
    open_frames(src, t.frames, Some(&t.asc), Some((t.priming, t.timescale)), t.length)
}
