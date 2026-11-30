//! WAV images: PCM 8 / 16 bit, IMA ADPCM (the format of every sound effect of both games).

mod common;

use common::tone;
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
    let at = info.data.start;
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
    let raw = &image[info.data.clone()];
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
    let raw = &image[info.data];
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
    image[20..22].copy_from_slice(&3u16.to_le_bytes()); // IEEE float
    assert_eq!(wav::decode(&image), None);
    // truncated: data cut to what is there
    let image = wav::pcm16_encode(&tone(8000, 1, 100.0, 100.0, 10));
    let short = &image[..image.len() - 11];
    assert_eq!(wav::decode(short).unwrap().frames(), 80 - 6);
}
