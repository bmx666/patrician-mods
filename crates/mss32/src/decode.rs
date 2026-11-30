//! The built-in decoders: format by content, else by the file name's extension.
//!
//! 1. RIFF / RF64 / BW64 + WAVE -> [`crate::wav`].
//! 2. ISO BMFF box (`ftyp`, `moov`, `mdat`, `free`, `skip`, `wide`) at offset 4 -> MP4 / M4A ([`crate::aac`]).
//! 3. After ID3v2 tags: ADTS syncword (layer 0) -> AAC; MPEG audio header -> [`crate::mp3`].
//! 4. Else the extension: `.wav`; `.aac` / `.adts`; `.m4a` / `.mp4` / `.m4b` / `.3gp`; anything else MPEG audio
//!    (the scan searches the first MiB for a frame).
//!
//! A file named `.mp3` holding AAC (or the reverse) plays by its content.

use crate::mixer::Feed;
use crate::mp3::Header;
use crate::source::{self, Source};
use crate::wav::{Pcm, WavFeed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Wav,
    Mp3,
    Adts,
    Mp4,
}

/// Most samples a whole decode keeps (128 MiB: about 12 minutes of 44.1 kHz stereo).
pub const MAX_SAMPLES: usize = 64 << 20;

fn by_extension(name: &str) -> Kind {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "wav" | "wave" => Kind::Wav,
        "aac" | "adts" => Kind::Adts,
        "m4a" | "mp4" | "m4b" | "3gp" => Kind::Mp4,
        _ => Kind::Mp3,
    }
}

/// The format of `src` (`name` decides when the content does not).
pub fn sniff(src: &mut Source, name: &str) -> Kind {
    let head = src.bytes(0, 12);
    if head.len() == 12 && matches!(&head[..4], b"RIFF" | b"RF64" | b"BW64") && &head[8..12] == b"WAVE" {
        return Kind::Wav;
    }
    if head.len() >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide") {
        return Kind::Mp4;
    }
    let at = source::skip_id3v2(src, 0);
    if let Some(h) = src.array::<4>(at) {
        if h[0] == 0xFF && h[1] & 0xF6 == 0xF0 {
            return Kind::Adts;
        }
        if Header::parse(&h).is_some() {
            return Kind::Mp3;
        }
    }
    by_extension(name)
}

/// A decoder of the file `name` read from `src`; None = no audio found.
pub fn open(name: &str, mut src: Source) -> Option<Box<dyn Feed>> {
    match sniff(&mut src, name) {
        Kind::Wav => WavFeed::open(src),
        Kind::Mp3 => crate::mp3::open(src).map(|f| Box::new(f) as Box<dyn Feed>),
        Kind::Adts => crate::aac::open_adts(src).map(|f| Box::new(f) as Box<dyn Feed>),
        Kind::Mp4 => crate::aac::open_mp4(src).map(|f| Box::new(f) as Box<dyn Feed>),
    }
}

/// Everything a decoder gives (at most [`MAX_SAMPLES`]); None = nothing.
pub fn read_all(mut feed: Box<dyn Feed>) -> Option<Pcm> {
    let mut data = Vec::new();
    while data.len() < MAX_SAMPLES && feed.read(&mut data, 4096) > 0 {}
    (!data.is_empty()).then(|| Pcm { rate: feed.rate(), channels: feed.channels(), data })
}

/// A whole sound decoded from a memory image (`AIL_set_named_sample_file`).
pub fn decode_all(name: &str, image: &[u8]) -> Option<Pcm> {
    read_all(open(name, Source::memory(image.to_vec()))?)
}
