//! MP4 / M4A (ISO BMFF, QuickTime) demux of the first AAC audio track.
//!
//! - Top-level boxes are walked on the file; `moov` is read whole (it may follow `mdat`).
//! - Track: `hdlr` = `soun`, sample entry `mp4a` (QuickTime sound entry versions 0 / 1 / 2; `esds` directly or
//!   inside `wave`). AudioSpecificConfig from `esds` (DecoderSpecificInfo); without one, AAC-LC is assumed from
//!   the sample entry's rate and channels.
//! - Access units: `stsz` sizes, `stco` / `co64` chunk offsets, `stsc` samples per chunk.
//! - Gapless (media timescale): `elst` (first entry with media_time >= 0: priming = media_time, length =
//!   segment_duration in the movie timescale), else iTunes `iTunSMPB` (priming, padding, length), else
//!   priming 0 and the `stts` sum.
//! - Not supported: fragmented files (`moof`), several edits, other codecs.

use crate::framed::FrameRef;
use crate::source::Source;

/// Largest `moov` read.
const MAX_MOOV: u64 = 64 << 20;

/// The AAC track of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub asc: Vec<u8>,
    pub timescale: u32,
    pub frames: Vec<FrameRef>,
    /// Media timescale units dropped at the start.
    pub priming: u64,
    /// Media timescale units of the sound after the priming; None = up to the end.
    pub length: Option<u64>,
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Boxes of `data`: (type, body).
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut v = Vec::new();
    let mut at = 0usize;
    while at + 8 <= data.len() {
        let size = be32(data, at).unwrap_or(0) as u64;
        let ty: [u8; 4] = data[at + 4..at + 8].try_into().unwrap_or([0; 4]);
        let (head, size) = match size {
            0 => (8, (data.len() - at) as u64),
            1 => (16, be64(data, at + 8).unwrap_or(0)),
            s => (8, s),
        };
        if size < head as u64 || at as u64 + size > data.len() as u64 {
            break;
        }
        v.push((ty, &data[at + head..at + size as usize]));
        at += size as usize;
    }
    v
}

fn child<'a>(data: &'a [u8], ty: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).into_iter().find(|(t, _)| t == ty).map(|(_, b)| b)
}

fn path<'a>(data: &'a [u8], tys: &[&[u8; 4]]) -> Option<&'a [u8]> {
    tys.iter().try_fold(data, |d, t| child(d, t))
}

/// `moov` of the file (read whole), and whether a top-level `moof` exists.
fn read_moov(src: &mut Source) -> Option<Vec<u8>> {
    let len = src.len();
    let mut at = 0u64;
    let mut moov = None;
    while at + 8 <= len {
        let h = src.array::<16>(at).or_else(|| {
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&src.array::<8>(at)?);
            Some(a)
        })?;
        let size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let ty = &h[4..8];
        let (head, size) = match size {
            0 => (8, len - at),
            1 => (16, u64::from_be_bytes(h[8..16].try_into().ok()?)),
            s => (8, s),
        };
        if size < head {
            return None;
        }
        match ty {
            b"moov" if size - head <= MAX_MOOV => moov = Some(src.bytes(at + head, (size - head) as usize)),
            b"moof" => return None,
            _ => {}
        }
        at = at.saturating_add(size);
    }
    moov
}

/// Descriptor (tag, body) at `at`; returns also the end.
fn descriptor(d: &[u8], at: usize) -> Option<(u8, &[u8], usize)> {
    let tag = *d.get(at)?;
    let mut len = 0usize;
    let mut i = at + 1;
    for _ in 0..4 {
        let b = *d.get(i)?;
        i += 1;
        len = len << 7 | usize::from(b & 0x7F);
        if b & 0x80 == 0 {
            break;
        }
    }
    let end = i.checked_add(len)?.min(d.len());
    Some((tag, &d[i..end], end))
}

/// AudioSpecificConfig from an `esds` body.
fn esds_asc(esds: &[u8]) -> Option<Vec<u8>> {
    let (tag, es, _) = descriptor(esds, 4)?;
    if tag != 3 {
        return None;
    }
    let flags = *es.get(2)?;
    let mut at = 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*es.get(at)?);
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    while at < es.len() {
        let (tag, body, end) = descriptor(es, at)?;
        if tag == 4 {
            // objectTypeIndication .. avgBitrate: 13 bytes, then DecoderSpecificInfo
            let mut i = 13;
            while i < body.len() {
                let (t, b, e) = descriptor(body, i)?;
                if t == 5 && !b.is_empty() {
                    return Some(b.to_vec());
                }
                i = e;
            }
            return None;
        }
        at = end;
    }
    None
}

/// AAC-LC AudioSpecificConfig for a rate and channel count.
pub fn lc_asc(rate: u32, channels: u16) -> Vec<u8> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let sf = RATES.iter().position(|&r| r == rate).unwrap_or(4) as u16;
    let v = 2u16 << 11 | sf << 7 | (channels.min(7)) << 3;
    v.to_be_bytes().to_vec()
}

/// `esds` of an `mp4a` entry body (after its sound fields), directly or inside `wave`.
fn find_esds(children: &[u8]) -> Option<&[u8]> {
    for (t, b) in boxes(children) {
        match &t {
            b"esds" => return Some(b),
            b"wave" => {
                if let Some(e) = find_esds(b) {
                    return Some(e);
                }
            }
            _ => {}
        }
    }
    None
}

/// ASC of the `stsd` body when its first entry is `mp4a`.
fn stsd_asc(stsd: &[u8]) -> Option<Vec<u8>> {
    let entries = stsd.get(8..)?;
    let (ty, e) = boxes(entries).into_iter().next()?;
    if &ty != b"mp4a" {
        return None;
    }
    let version = be16(e, 8)?;
    let channels = be16(e, 16)?;
    let rate = be32(e, 24)? >> 16;
    let fields = match version {
        1 => 28 + 16,
        2 => 28 + 36,
        _ => 28,
    };
    let rate = if version == 2 { f64::from_bits(be64(e, 32)?) as u32 } else { rate };
    let channels = if version == 2 { be32(e, 40)? as u16 } else { channels };
    let asc = e.get(fields..).and_then(find_esds).and_then(esds_asc);
    Some(asc.unwrap_or_else(|| lc_asc(rate, channels)))
}

/// Access units from the sample table.
fn sample_table(stbl: &[u8]) -> Option<Vec<FrameRef>> {
    let stsz = child(stbl, b"stsz")?;
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let size = |i: usize| if fixed != 0 { Some(fixed) } else { be32(stsz, 12 + 4 * i) };
    let offsets: Vec<u64> = if let Some(c) = child(stbl, b"stco") {
        let n = be32(c, 4)? as usize;
        (0..n).map(|i| be32(c, 8 + 4 * i).map(u64::from)).collect::<Option<_>>()?
    } else {
        let c = child(stbl, b"co64")?;
        let n = be32(c, 4)? as usize;
        (0..n).map(|i| be64(c, 8 + 8 * i)).collect::<Option<_>>()?
    };
    let stsc = child(stbl, b"stsc")?;
    let runs = be32(stsc, 4)? as usize;
    let run = |i: usize| -> Option<(usize, usize)> {
        Some((be32(stsc, 8 + 12 * i)? as usize, be32(stsc, 12 + 12 * i)? as usize))
    };
    let mut frames = Vec::with_capacity(count.min(1 << 22));
    let mut s = 0usize;
    for r in 0..runs {
        let (first, per) = run(r)?;
        let last = if r + 1 < runs { run(r + 1)?.0 } else { offsets.len() + 1 };
        for chunk in first.max(1)..last.min(offsets.len() + 1) {
            let mut at = offsets[chunk - 1];
            for _ in 0..per {
                if s >= count {
                    return Some(frames);
                }
                let n = size(s)?;
                frames.push(FrameRef { offset: at, size: n });
                at += u64::from(n);
                s += 1;
            }
        }
    }
    Some(frames)
}

/// Sum of the `stts` durations.
fn stts_sum(stbl: &[u8]) -> Option<u64> {
    let stts = child(stbl, b"stts")?;
    let n = be32(stts, 4)? as usize;
    (0..n).try_fold(0u64, |a, i| Some(a + u64::from(be32(stts, 8 + 8 * i)?) * u64::from(be32(stts, 12 + 8 * i)?)))
}

/// First `elst` entry with media_time >= 0: (segment_duration (movie timescale), media_time).
fn edit(trak: &[u8]) -> Option<(u64, u64)> {
    let elst = path(trak, &[b"edts", b"elst"])?;
    let version = *elst.first()?;
    let n = be32(elst, 4)? as usize;
    for i in 0..n {
        let (dur, time) = if version == 1 {
            (be64(elst, 8 + 20 * i)?, be64(elst, 16 + 20 * i)? as i64)
        } else {
            (u64::from(be32(elst, 8 + 12 * i)?), i64::from(be32(elst, 12 + 12 * i)? as i32))
        };
        if time >= 0 {
            return Some((dur, time as u64));
        }
    }
    None
}

/// iTunes gapless data `iTunSMPB`: (priming, padding, length).
fn itunsmpb(moov: &[u8]) -> Option<(u64, u64, u64)> {
    let udta = child(moov, b"udta")?;
    let meta = child(udta, b"meta")?;
    // ISO `meta` is a full box (4 bytes version / flags); QuickTime's is not
    let meta = if meta.get(4..8) == Some(&b"hdlr"[..]) { meta } else { meta.get(4..)? };
    let ilst = child(meta, b"ilst")?;
    for (t, item) in boxes(ilst) {
        if &t != b"----" {
            continue;
        }
        let name = child(item, b"name").and_then(|n| n.get(4..));
        if name != Some(&b"iTunSMPB"[..]) {
            continue;
        }
        let text = child(item, b"data")?.get(8..)?;
        let text = String::from_utf8_lossy(text);
        let v: Vec<u64> = text.split_whitespace().filter_map(|w| u64::from_str_radix(w, 16).ok()).collect();
        return Some((*v.get(1)?, *v.get(2)?, *v.get(3)?));
    }
    None
}

/// The first AAC track.
pub fn track(src: &mut Source) -> Option<Track> {
    let moov = read_moov(src)?;
    let movie_scale = child(&moov, b"mvhd").and_then(|m| {
        if m.first() == Some(&1) {
            be32(m, 20)
        } else {
            be32(m, 12)
        }
    });
    for (t, trak) in boxes(&moov) {
        if &t != b"trak" {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else { continue };
        if child(mdia, b"hdlr").and_then(|h| h.get(8..12)) != Some(&b"soun"[..]) {
            continue;
        }
        let Some(mdhd) = child(mdia, b"mdhd") else { continue };
        let timescale = if mdhd.first() == Some(&1) { be32(mdhd, 20) } else { be32(mdhd, 12) };
        let Some(timescale) = timescale.filter(|&t| t > 0) else { continue };
        let Some(stbl) = path(mdia, &[b"minf", b"stbl"]) else { continue };
        let Some(asc) = child(stbl, b"stsd").and_then(stsd_asc) else { continue };
        let Some(frames) = sample_table(stbl).filter(|f| !f.is_empty()) else { continue };
        let sum = stts_sum(stbl).unwrap_or(0);
        let (priming, length) = if let Some((dur, time)) = edit(trak) {
            let len = movie_scale
                .filter(|&m| m > 0 && dur > 0)
                .map(|m| (u128::from(dur) * u128::from(timescale) / u128::from(m)) as u64);
            (time, len)
        } else if let Some((p, _, n)) = itunsmpb(&moov) {
            (p, Some(n))
        } else {
            (0, None)
        };
        let length = length.or_else(|| (sum > 0).then(|| sum.saturating_sub(priming)));
        return Some(Track { asc, timescale, frames, priming, length });
    }
    None
}
