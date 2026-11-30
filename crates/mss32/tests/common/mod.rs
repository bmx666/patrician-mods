//! Helpers of the tests: test sounds and coded streams built here (silent MPEG audio frames, silent AAC
//! access units in ADTS / MP4), so no sound file is needed.
#![allow(dead_code)]

use mss32::wav::Pcm;

/// A sine of `hz` at `amp`, `ms` long; stereo: right = left / 2.
pub fn tone(rate: u32, channels: usize, hz: f64, amp: f64, ms: u32) -> Pcm {
    let frames = (u64::from(rate) * u64::from(ms) / 1000) as usize;
    let mut data = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let v = (2.0 * core::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin() * amp;
        data.push(v.round() as i16);
        if channels == 2 {
            data.push((v / 2.0).round() as i16);
        }
    }
    Pcm { rate, channels, data }
}

/// A ramp 0, 1, 2, ... (mono), to follow positions exactly.
pub fn ramp(rate: u32, frames: usize) -> Pcm {
    Pcm { rate, channels: 1, data: (0..frames).map(|i| (i % 30000) as i16).collect() }
}

/// Peak of one channel of 16-bit stereo.
pub fn peak(stereo: &[i16], ch: usize) -> i32 {
    stereo.chunks_exact(2).map(|s| i32::from(s[ch]).abs()).max().unwrap_or(0)
}

// ---- MPEG audio ----

/// A silent frame: header `h` (4 bytes), zero side information and data, `size` bytes.
pub fn mpeg_frame(h: [u8; 4], size: usize) -> Vec<u8> {
    let mut f = vec![0u8; size];
    f[..4].copy_from_slice(&h);
    f
}

/// MPEG-1 Layer III 44.1 kHz 128 kbit/s (417 bytes, 1152 samples); stereo or mono.
pub fn mp3_frame(stereo: bool) -> Vec<u8> {
    mpeg_frame([0xFF, 0xFB, 0x90, if stereo { 0x00 } else { 0xC0 }], 417)
}

/// MPEG-1 Layer II 44.1 kHz 128 kbit/s stereo (417 bytes, 1152 samples).
pub fn mp2_frame() -> Vec<u8> {
    mpeg_frame([0xFF, 0xFD, 0x80, 0x00], 417)
}

/// MPEG-2 Layer III 22.05 kHz 64 kbit/s mono (208 bytes, 576 samples).
pub fn mp3_mpeg2_frame() -> Vec<u8> {
    mpeg_frame([0xFF, 0xF3, 0x80, 0xC0], 208)
}

/// MPEG-1 Layer III free format 44.1 kHz stereo, `size` bytes.
pub fn mp3_free_frame(size: usize) -> Vec<u8> {
    mpeg_frame([0xFF, 0xFB, 0x00, 0x00], size)
}

/// `n` frames of `frame`.
pub fn repeat(frame: &[u8], n: usize) -> Vec<u8> {
    frame.repeat(n)
}

/// An Info (Xing) frame with a LAME tag: encoder delay and padding.
pub fn lame_frame(stereo: bool, delay: u16, padding: u16) -> Vec<u8> {
    let mut f = mp3_frame(stereo);
    let x = 4 + if stereo { 32 } else { 17 };
    f[x..x + 4].copy_from_slice(b"Info");
    f[x + 4..x + 8].copy_from_slice(&0x0Fu32.to_be_bytes());
    let lame = x + 8 + 4 + 4 + 100 + 4;
    f[lame..lame + 9].copy_from_slice(b"LAME3.100");
    f[lame + 21] = (delay >> 4) as u8;
    f[lame + 22] = ((delay & 15) << 4) as u8 | (padding >> 8) as u8;
    f[lame + 23] = padding as u8;
    f
}

/// An ID3v2.3 tag with `body` bytes of content.
pub fn id3v2(body: usize) -> Vec<u8> {
    let mut v = b"ID3\x03\x00\x00".to_vec();
    v.extend_from_slice(&[(body >> 21) as u8 & 0x7F, (body >> 14) as u8 & 0x7F, (body >> 7) as u8 & 0x7F, body as u8 & 0x7F]);
    v.extend(std::iter::repeat(0x55).take(body));
    v
}

/// An ID3v1 tag.
pub fn id3v1() -> Vec<u8> {
    let mut v = b"TAG".to_vec();
    v.resize(128, 0x20);
    v
}

// ---- AAC ----

struct Bits {
    v: Vec<u8>,
    n: usize,
}

impl Bits {
    fn put(&mut self, value: u32, bits: usize) {
        for i in (0..bits).rev() {
            if self.n % 8 == 0 {
                self.v.push(0);
            }
            if value >> i & 1 != 0 {
                *self.v.last_mut().unwrap() |= 0x80 >> (self.n % 8);
            }
            self.n += 1;
        }
    }
}

/// A silent AAC-LC access unit (raw_data_block): SCE (mono) or CPE (stereo), long window, max_sfb 0, END.
pub fn aac_silent_au(stereo: bool) -> Vec<u8> {
    let mut b = Bits { v: Vec::new(), n: 0 };
    let ics = |b: &mut Bits| {
        b.put(100, 8); // global_gain
        b.put(0, 1); // ics_reserved_bit
        b.put(0, 2); // ONLY_LONG_SEQUENCE
        b.put(0, 1); // window_shape
        b.put(0, 6); // max_sfb
        b.put(0, 1); // predictor_data_present
        b.put(0, 3); // pulse, tns, gain control
    };
    if stereo {
        b.put(1, 3); // ID_CPE
        b.put(0, 4);
        b.put(0, 1); // common_window
        ics(&mut b);
        ics(&mut b);
    } else {
        b.put(0, 3); // ID_SCE
        b.put(0, 4);
        ics(&mut b);
    }
    b.put(7, 3); // ID_END
    b.v
}

/// ADTS header (no CRC) of an AAC-LC frame: rate index, channels, payload bytes.
pub fn adts_header(sf: u8, channels: u8, payload: usize) -> [u8; 7] {
    let len = payload + 7;
    [
        0xFF,
        0xF1,
        (1 << 6) | (sf << 2) | (channels >> 2),
        ((channels & 3) << 6) | ((len >> 11) & 3) as u8,
        (len >> 3) as u8,
        ((len & 7) << 5) as u8 | 0x1F,
        0xFC,
    ]
}

/// `n` silent ADTS frames, 44.1 kHz.
pub fn adts_stream(stereo: bool, n: usize) -> Vec<u8> {
    let au = aac_silent_au(stereo);
    let mut v = Vec::new();
    for _ in 0..n {
        v.extend_from_slice(&adts_header(4, if stereo { 2 } else { 1 }, au.len()));
        v.extend_from_slice(&au);
    }
    v
}

fn mp4_box(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(ty);
    v.extend_from_slice(body);
    v
}

fn full(version_flags: u32, body: &[u8]) -> Vec<u8> {
    let mut v = version_flags.to_be_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

/// Gapless data of an M4A.
#[derive(Clone, Copy)]
pub enum Gapless {
    None,
    /// elst: segment duration (ms, movie timescale 1000), media time (samples).
    Edit(u32, u32),
    /// iTunSMPB: priming, padding, length.
    Itunes(u32, u32, u64),
}

/// An M4A (44.1 kHz AAC-LC, `n` silent access units, `mdat` before `moov`).
pub fn m4a(stereo: bool, n: usize, gapless: Gapless) -> Vec<u8> {
    let au = aac_silent_au(stereo);
    let ch: u16 = if stereo { 2 } else { 1 };
    let mut ftyp = b"M4A ".to_vec();
    ftyp.extend_from_slice(&0u32.to_be_bytes());
    ftyp.extend_from_slice(b"M4A isom");
    let ftyp = mp4_box(b"ftyp", &ftyp);
    let mdat_body: Vec<u8> = au.repeat(n);
    let mdat = mp4_box(b"mdat", &mdat_body);
    let data_at = (ftyp.len() + 8) as u32;

    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&44100u32.to_be_bytes());
    let mut hdlr = vec![0u8; 25];
    hdlr[8..12].copy_from_slice(b"soun");

    // esds: ES_Descriptor { DecoderConfigDescriptor { DecoderSpecificInfo }, SLConfig }
    let asc = mss32::mp4::lc_asc(44100, ch);
    let mut dsi = vec![5u8, asc.len() as u8];
    dsi.extend_from_slice(&asc);
    let mut dcd = vec![0x40u8, 0x15, 0, 0, 0];
    dcd.extend_from_slice(&128000u32.to_be_bytes());
    dcd.extend_from_slice(&128000u32.to_be_bytes());
    dcd.extend_from_slice(&dsi);
    let mut es = vec![0u8, 1, 0];
    es.push(4);
    es.push(dcd.len() as u8);
    es.extend_from_slice(&dcd);
    es.extend_from_slice(&[6, 1, 2]);
    let mut esds = vec![3u8, es.len() as u8];
    esds.extend_from_slice(&es);
    let esds = mp4_box(b"esds", &full(0, &esds));

    let mut mp4a = vec![0u8; 28];
    mp4a[7] = 1; // data reference index
    mp4a[16..18].copy_from_slice(&ch.to_be_bytes());
    mp4a[18..20].copy_from_slice(&16u16.to_be_bytes());
    mp4a[24..28].copy_from_slice(&(44100u32 << 16).to_be_bytes());
    mp4a.extend_from_slice(&esds);
    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend_from_slice(&mp4_box(b"mp4a", &mp4a));
    let stsd = mp4_box(b"stsd", &full(0, &stsd));

    let mut stts = 1u32.to_be_bytes().to_vec();
    stts.extend_from_slice(&(n as u32).to_be_bytes());
    stts.extend_from_slice(&1024u32.to_be_bytes());
    let mut stsc = 1u32.to_be_bytes().to_vec();
    for x in [1u32, n as u32, 1] {
        stsc.extend_from_slice(&x.to_be_bytes());
    }
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&(n as u32).to_be_bytes());
    for _ in 0..n {
        stsz.extend_from_slice(&(au.len() as u32).to_be_bytes());
    }
    let mut stco = 1u32.to_be_bytes().to_vec();
    stco.extend_from_slice(&data_at.to_be_bytes());
    let stbl = [
        stsd,
        mp4_box(b"stts", &full(0, &stts)),
        mp4_box(b"stsc", &full(0, &stsc)),
        mp4_box(b"stsz", &full(0, &stsz)),
        mp4_box(b"stco", &full(0, &stco)),
    ]
    .concat();
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
    let mdia = mp4_box(b"mdia", &[mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr), minf].concat());
    let mut trak = Vec::new();
    if let Gapless::Edit(ms, media_time) = gapless {
        let mut elst = 1u32.to_be_bytes().to_vec();
        elst.extend_from_slice(&ms.to_be_bytes());
        elst.extend_from_slice(&media_time.to_be_bytes());
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        trak.extend_from_slice(&mp4_box(b"edts", &mp4_box(b"elst", &full(0, &elst))));
    }
    trak.extend_from_slice(&mdia);
    let mut moov = [mp4_box(b"mvhd", &mvhd), mp4_box(b"trak", &trak)].concat();
    if let Gapless::Itunes(p, pad, len) = gapless {
        let text = format!(" 00000000 {p:08X} {pad:08X} {len:016X} 00000000 00000000");
        let mut data = 1u32.to_be_bytes().to_vec();
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(text.as_bytes());
        let item = [
            mp4_box(b"mean", &full(0, b"com.apple.iTunes")),
            mp4_box(b"name", &full(0, b"iTunSMPB")),
            mp4_box(b"data", &data),
        ]
        .concat();
        let ilst = mp4_box(b"ilst", &mp4_box(b"----", &item));
        let mut meta_hdlr = vec![0u8; 25];
        meta_hdlr[8..12].copy_from_slice(b"mdir");
        let meta = mp4_box(b"meta", &full(0, &[mp4_box(b"hdlr", &meta_hdlr), ilst].concat()));
        moov.extend_from_slice(&mp4_box(b"udta", &meta));
    }
    [ftyp, mdat, mp4_box(b"moov", &moov)].concat()
}
