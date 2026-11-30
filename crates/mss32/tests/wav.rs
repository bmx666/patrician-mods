//! WAV: PCM 8 / 16 / 24 / 32 bit, float, A-law, mu-law, MS / IMA ADPCM (IMA: every sound effect of both games),
//! extensible, multichannel downmix, RF64, MPEG in WAV, streaming with seek.

mod common;

use common::{mp3_frame, ramp, repeat, tone};
use mss32::decode;
use mss32::source::Source;
use mss32::wav::{self, Ima, Pcm};

fn snr_db(a: &[i16], b: &[i16]) -> f64 {
    let (mut sig, mut err) = (0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        sig += f64::from(*x).powi(2);
        err += (f64::from(*x) - f64::from(*y)).powi(2);
    }
    10.0 * (sig / err.max(1.0)).log10()
}

#[test]
fn pcm16_round_trip() {
    let pcm = tone(22050, 2, 440.0, 12000.0, 100);
    let image = wav::pcm16_encode(&pcm);
    assert_eq!(wav::riff_len(&image), Some(image.len()));
    assert_eq!(wav::decode(&image), Some(pcm));
}

#[test]
fn pcm8_is_unsigned() {
    let mut image = wav::pcm16_encode(&Pcm { rate: 11025, channels: 1, data: vec![0; 2] });
    let info = wav::parse(&image).unwrap();
    // 8-bit: block 1, bits 8; data bytes 0, 128, 255
    image[32..34].copy_from_slice(&1u16.to_le_bytes());
    image[34..36].copy_from_slice(&8u16.to_le_bytes());
    let at = info.data.start as usize;
    image[at - 4..at].copy_from_slice(&3u32.to_le_bytes());
    image.truncate(at);
    image.extend_from_slice(&[0, 128, 255, 0]);
    let riff = (image.len() - 8) as u32;
    image[4..8].copy_from_slice(&riff.to_le_bytes());
    let pcm = wav::decode(&image).unwrap();
    assert_eq!(pcm.data, vec![-32768, 0, 127 << 8]);
}

#[test]
fn ima_adpcm_mono_and_stereo_like_the_games() {
    for (channels, block) in [(1usize, 1024usize), (2, 2048)] {
        let pcm = tone(44100, channels, 1000.0, 8000.0, 300);
        let image = wav::ima_encode(&pcm, block);
        let info = wav::parse(&image).unwrap();
        assert_eq!((info.format, info.bits, info.block_align, info.block_frames), (0x11, 4, block, 2041));
        let out = wav::decode(&image).unwrap();
        assert_eq!((out.rate, out.channels, out.frames()), (44100, channels, pcm.frames()));
        assert!(snr_db(&pcm.data, &out.data) > 20.0, "IMA quality {channels} ch");
    }
}

#[test]
fn ima_blocks_restart_from_their_header() {
    // A block decodes on its own: its header carries the first sample.
    let pcm = tone(44100, 1, 300.0, 20000.0, 200);
    let image = wav::ima_encode(&pcm, 1024);
    let info = wav::parse(&image).unwrap();
    let raw = &image[info.data.start as usize..info.data.end as usize];
    let second = wav::ima_decode(&raw[1024..2048], 1, 1024, 2041).unwrap();
    let whole = wav::decode(&image).unwrap();
    assert_eq!(second[..], whole.data[2041..4082]);
    assert_eq!(second[0], pcm.data[2041]);
}

#[test]
fn ima_short_last_block_and_fact() {
    let pcm = tone(44100, 1, 500.0, 5000.0, 50); // 2205 frames: one full block + 164
    let image = wav::ima_encode(&pcm, 1024);
    assert_eq!(wav::decode(&image).unwrap().frames(), 2205);
    // without fact: the short block gives what it holds (whole groups of 8)
    let info = wav::parse(&image).unwrap();
    let raw = &image[info.data.start as usize..info.data.end as usize];
    let all = wav::ima_decode(raw, 1, 1024, 2041).unwrap();
    assert!(all.len() >= 2205 && all.len() < 2205 + 8);
}

#[test]
fn ima_step_matches_the_standard_table() {
    let mut s = Ima::default();
    // index 0 (step 7): code 7 adds 7 + 3 + 1 + 0 = 11; index + 8
    assert_eq!(s.step(7), 11);
    assert_eq!(s.index, 8);
    // index 8 (step 16), code 8+4: minus 16 + 2 = 18
    assert_eq!(s.step(12), -7);
    assert_eq!(s.index, 10);
}

#[test]
fn not_wave_or_unsupported() {
    assert_eq!(wav::decode(b"ID3\x04 not a wave file at all"), None);
    assert_eq!(wav::riff_len(b"RIFX\0\0\0\0"), None);
    let mut image = wav::pcm16_encode(&tone(8000, 1, 100.0, 100.0, 10));
    image[20..22].copy_from_slice(&3u16.to_le_bytes()); // IEEE float in 2 bytes: no such format
    assert_eq!(wav::decode(&image), None);
    image[20..22].copy_from_slice(&0x99u16.to_le_bytes()); // unknown format
    assert_eq!(wav::decode(&image), None);
    // truncated: data cut to what is there
    let image = wav::pcm16_encode(&tone(8000, 1, 100.0, 100.0, 10));
    let short = &image[..image.len() - 11];
    assert_eq!(wav::decode(short).unwrap().frames(), 80 - 6);
}

fn plain(format: u16, channels: u16, bytes: u16, data: &[u8]) -> Pcm {
    let image = wav::wave_image(format, channels, 8000, channels * bytes, bytes * 8, &[], data);
    wav::decode(&image).expect("decoded")
}

#[test]
fn pcm_24_and_32_bit_keep_the_top_16_bits() {
    assert_eq!(plain(1, 1, 3, &[0x56, 0x34, 0x12, 0x00, 0x00, 0x80]).data, [0x1234, -32768]);
    assert_eq!(plain(1, 1, 4, &[0x78, 0x56, 0x34, 0x12]).data, [0x1234]);
}

#[test]
fn float_alaw_mulaw() {
    let f32s: Vec<u8> = [0.5f32, -1.0, 1.5].iter().flat_map(|x| x.to_le_bytes()).collect();
    assert_eq!(plain(3, 1, 4, &f32s).data, [16384, -32768, 32767]);
    assert_eq!(plain(3, 1, 8, &0.25f64.to_le_bytes()).data, [8192]);
    assert_eq!(plain(6, 1, 1, &[0xD5, 0x55, 0xAA, 0x2A]).data, [8, -8, 32256, -32256]);
    assert_eq!(plain(7, 1, 1, &[0xFF, 0x7F, 0x00, 0x80]).data, [0, 0, -32124, 32124]);
}

#[test]
fn ms_adpcm_block() {
    // mono, block 11 bytes = 10 frames: predictor 0 (256, 0), delta 16, sample 1 = 100, sample 2 = 50
    let mut block = vec![0u8];
    block.extend_from_slice(&16i16.to_le_bytes());
    block.extend_from_slice(&100i16.to_le_bytes());
    block.extend_from_slice(&50i16.to_le_bytes());
    block.extend_from_slice(&[0x10, 0, 0, 0]);
    let mut ext = 10u16.to_le_bytes().to_vec();
    ext.extend_from_slice(&7u16.to_le_bytes());
    for (a, b) in wav::MS_COEFS {
        ext.extend_from_slice(&a.to_le_bytes());
        ext.extend_from_slice(&b.to_le_bytes());
    }
    let image = wav::wave_image(2, 1, 22050, 11, 4, &ext, &block);
    let info = wav::parse(&image).unwrap();
    assert_eq!((info.block_frames, info.coefs.len()), (10, 7));
    let pcm = wav::decode(&image).unwrap();
    // nibble 1: 100 + 1 * 16; delta 230 * 16 >> 8 = 14 -> 16; nibble 0: prediction only
    assert_eq!(pcm.data, [50, 100, 116, 116, 116, 116, 116, 116, 116, 116]);
    // without the extension: standard coefficients, frames from the block size
    let image = wav::wave_image(2, 1, 22050, 11, 4, &[], &block);
    assert_eq!(wav::decode(&image).unwrap().data, pcm.data);
}

#[test]
fn extensible_six_channels_downmixed() {
    let mut ext = 16u16.to_le_bytes().to_vec();
    ext.extend_from_slice(&0x3Fu32.to_le_bytes());
    ext.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
    let frame: Vec<u8> = [1000i16, 0, 0, 5000, 0, 0].iter().flat_map(|s| s.to_le_bytes()).collect();
    let image = wav::wave_image(0xFFFE, 6, 48000, 12, 16, &ext, &frame.repeat(4));
    let info = wav::parse(&image).unwrap();
    assert_eq!((info.format, info.channel_mask), (1, 0x3F));
    let pcm = wav::decode(&image).unwrap();
    assert_eq!((pcm.channels, pcm.frames()), (2, 4));
    // left: FL / (1 + 2 * 0.7071); LFE dropped
    assert_eq!(&pcm.data[..2], [414, 0]);
}

#[test]
fn rf64_with_ds64() {
    let pcm = ramp(8000, 50);
    let data: Vec<u8> = pcm.data.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut w = b"RF64\xFF\xFF\xFF\xFFWAVEds64".to_vec();
    w.extend_from_slice(&28u32.to_le_bytes());
    w.extend_from_slice(&0u64.to_le_bytes());
    w.extend_from_slice(&(data.len() as u64).to_le_bytes());
    w.extend_from_slice(&50u64.to_le_bytes());
    w.extend_from_slice(&0u32.to_le_bytes());
    let fmt = wav::pcm16_encode(&pcm);
    w.extend_from_slice(&fmt[12..36]); // "fmt " chunk
    w.extend_from_slice(b"data\xFF\xFF\xFF\xFF");
    w.extend_from_slice(&data);
    w.extend_from_slice(b"LIST\x04\0\0\0junk"); // after the data: not sound
    assert_eq!(wav::decode(&w), Some(pcm));
}

#[test]
fn mpeg_audio_in_wav() {
    let image = wav::wave_image(0x55, 2, 44100, 1, 0, &[], &repeat(&mp3_frame(true), 6));
    let pcm = wav::decode(&image).unwrap();
    assert_eq!((pcm.rate, pcm.channels, pcm.frames()), (44100, 2, 6 * 1152));
}

#[test]
fn streamed_with_exact_seek() {
    let image = wav::pcm16_encode(&ramp(44100, 44100));
    let mut f = decode::open("x.wav", Source::memory(image)).unwrap();
    assert_eq!(f.length_ms(), 1000);
    f.seek_ms(500);
    let mut v = Vec::new();
    f.read(&mut v, 3);
    assert_eq!(v, [22050, 22051, 22052]);
    // IMA: a seek inside a block decodes the block and drops the frames before
    let pcm = tone(44100, 2, 700.0, 9000.0, 400);
    let image = wav::ima_encode(&pcm, 2048);
    let whole = wav::decode(&image).unwrap();
    let mut f = decode::open("fx.wav", Source::memory(image)).unwrap();
    f.seek_ms(100);
    let mut v = Vec::new();
    while f.read(&mut v, 777) > 0 {}
    assert_eq!(v[..], whole.data[4410 * 2..]);
    assert!(f.rewind());
    let mut v = Vec::new();
    while f.read(&mut v, 4096) > 0 {}
    assert_eq!(v, whole.data);
}

#[test]
fn eight_bit_and_mono_stereo_kept() {
    let pcm = plain(1, 2, 1, &[0, 255, 128, 128]);
    assert_eq!((pcm.channels, pcm.data.clone()), (2, vec![-32768, 127 << 8, 0, 0]));
}
