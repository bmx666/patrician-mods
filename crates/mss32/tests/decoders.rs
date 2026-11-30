//! Built-in decoders on coded streams made by the test helpers: MPEG audio (layers, MPEG-2, free format, tags,
//! junk, LAME gapless, seek), AAC in ADTS and MP4 (elst / iTunSMPB gapless, moov after mdat), format by content.

mod common;

use common::*;
use mss32::decode::{self, Kind};
use mss32::mixer::Feed;
use mss32::source::Source;
use mss32::{aac, mp3, mp4};

fn read_all(f: &mut dyn Feed) -> Vec<i16> {
    let mut v = Vec::new();
    while f.read(&mut v, 1000) > 0 {}
    v
}

#[test]
fn mp3_frames_length_and_true_end() {
    let file = repeat(&mp3_frame(true), 20);
    let mut f = mp3::open(Source::memory(file)).expect("mp3");
    assert_eq!((f.rate(), f.channels(), f.spf(), f.frame_count()), (44100, 2, 1152, 20));
    assert_eq!(f.total_frames(), 20 * 1152);
    assert_eq!(f.length_ms(), (20 * 1152 * 1000 / 44100) as u32);
    let pcm = read_all(&mut f);
    assert_eq!(pcm.len(), 20 * 1152 * 2);
    assert!(pcm.iter().all(|&s| s == 0), "silent frames");
    assert_eq!(f.read(&mut Vec::new(), 10), 0, "end");
}

#[test]
fn mp3_layer2_mpeg2_and_mono() {
    let mut f = mp3::open(Source::memory(repeat(&mp2_frame(), 10))).expect("layer II");
    assert_eq!((f.spf(), f.total_frames()), (1152, 11520));
    assert_eq!(read_all(&mut f).len(), 11520 * 2);
    let mut f = mp3::open(Source::memory(repeat(&mp3_mpeg2_frame(), 10))).expect("MPEG-2");
    assert_eq!((f.rate(), f.channels(), f.spf()), (22050, 1, 576));
    assert_eq!(read_all(&mut f).len(), 5760);
    let f = mp3::open(Source::memory(repeat(&mp3_frame(false), 3))).unwrap();
    assert_eq!(f.channels(), 1);
}

#[test]
fn mp3_free_format() {
    let mut f = mp3::open(Source::memory(repeat(&mp3_free_frame(300), 8))).expect("free format");
    assert_eq!((f.frame_count(), f.total_frames()), (8, 8 * 1152));
    assert_eq!(read_all(&mut f).len(), 8 * 1152 * 2);
}

#[test]
fn mp3_tags_and_junk_are_skipped() {
    let mut file = id3v2(300);
    file.extend(repeat(&mp3_frame(true), 5));
    file.extend_from_slice(&[0u8; 37]); // junk between frames
    file.extend(repeat(&mp3_frame(true), 5));
    file.extend(id3v1());
    let f = mp3::open(Source::memory(file)).unwrap();
    assert_eq!(f.frame_count(), 10);
    // junk before the first frame
    let mut file = vec![0x12u8; 1000];
    file.extend(repeat(&mp3_frame(true), 4));
    assert_eq!(mp3::open(Source::memory(file)).unwrap().frame_count(), 4);
    // not MPEG audio
    assert!(mp3::open(Source::memory(vec![0u8; 5000])).is_none());
    assert!(mp3::open(Source::memory(Vec::new())).is_none());
}

#[test]
fn mp3_lame_gapless() {
    let mut file = lame_frame(true, 576, 1000);
    file.extend(repeat(&mp3_frame(true), 20));
    let mut f = mp3::open(Source::memory(file)).unwrap();
    assert_eq!(f.frame_count(), 20, "the Info frame is no audio");
    let total = 20 * 1152 - (576 + 529) - (1000 - 529);
    assert_eq!(f.total_frames(), total);
    assert_eq!(read_all(&mut f).len(), total as usize * 2);
    // an Info frame without LAME data: dropped, no trim
    let mut info = mp3_frame(true);
    info[36..40].copy_from_slice(b"Xing");
    let mut file = info;
    file.extend(repeat(&mp3_frame(true), 3));
    assert_eq!(mp3::open(Source::memory(file)).unwrap().total_frames(), 3 * 1152);
}

#[test]
fn mp3_seek_positions() {
    let mut f = mp3::open(Source::memory(repeat(&mp3_frame(true), 50))).unwrap();
    let total = f.total_frames();
    f.seek_ms(1000);
    assert_eq!(read_all(&mut f).len() as u64, (total - 44100) * 2);
    f.seek(5000);
    let mut v = Vec::new();
    assert_eq!(f.read(&mut v, 100), 100);
    f.rewind();
    assert_eq!(read_all(&mut f).len() as u64, total * 2);
    f.seek(total + 10);
    assert_eq!(f.read(&mut Vec::new(), 10), 0, "past the end");
}

#[test]
fn adts_frames_tags_and_length() {
    let au = aac_silent_au(false);
    let h = adts_header(4, 1, au.len());
    assert_eq!(aac::adts_size(&h), au.len() + 7);
    let mut file = id3v2(50);
    file.extend(adts_stream(false, 30));
    file.extend(id3v1());
    let mut f = aac::open_adts(Source::memory(file)).expect("adts");
    assert_eq!((f.rate(), f.channels(), f.spf(), f.frame_count()), (44100, 1, 1024, 30));
    assert_eq!(f.total_frames(), 30 * 1024);
    assert_eq!(read_all(&mut f).len(), 30 * 1024);
    let mut f = aac::open_adts(Source::memory(adts_stream(true, 10))).expect("stereo");
    assert_eq!(f.channels(), 2);
    assert_eq!(read_all(&mut f).len(), 10 * 1024 * 2);
}

#[test]
fn adts_seek_and_junk() {
    let mut file = adts_stream(true, 10);
    file.extend_from_slice(&[0u8; 21]);
    file.extend(adts_stream(true, 10));
    let mut f = aac::open_adts(Source::memory(file)).unwrap();
    assert_eq!(f.frame_count(), 20);
    f.seek(10 * 1024 + 3);
    assert_eq!(read_all(&mut f).len(), (10 * 1024 - 3) * 2);
}

#[test]
fn m4a_track_and_gapless() {
    let file = m4a(true, 40, Gapless::None);
    let t = mp4::track(&mut Source::memory(file.clone())).expect("track");
    assert_eq!((t.timescale, t.frames.len(), t.priming, t.length), (44100, 40, 0, Some(40 * 1024)));
    assert_eq!(t.asc, mp4::lc_asc(44100, 2));
    let mut f = aac::open_mp4(Source::memory(file)).expect("m4a");
    assert_eq!((f.rate(), f.channels(), f.total_frames()), (44100, 2, 40 * 1024));
    assert_eq!(read_all(&mut f).len(), 40 * 1024 * 2);
    // elst: 2112 samples priming, 500 ms long
    let mut f = aac::open_mp4(Source::memory(m4a(false, 40, Gapless::Edit(500, 2112)))).unwrap();
    assert_eq!(f.total_frames(), 22050);
    assert_eq!(f.length_ms(), 500);
    assert_eq!(read_all(&mut f).len(), 22050);
    // iTunSMPB
    let t = mp4::track(&mut Source::memory(m4a(false, 40, Gapless::Itunes(2112, 0x1CA, 32768)))).unwrap();
    assert_eq!((t.priming, t.length), (2112, Some(32768)));
    let f = aac::open_mp4(Source::memory(m4a(false, 40, Gapless::Itunes(2112, 0x1CA, 32768)))).unwrap();
    assert_eq!(f.total_frames(), 32768);
}

#[test]
fn format_by_content_then_extension() {
    let mp3 = repeat(&mp3_frame(true), 4);
    let adts = adts_stream(false, 4);
    let wav = mss32::wav::pcm16_encode(&ramp(8000, 100));
    let m4a = m4a(false, 4, Gapless::None);
    let kind = |data: &[u8], name: &str| decode::sniff(&mut Source::memory(data.to_vec()), name);
    assert_eq!(kind(&mp3, "x.aac"), Kind::Mp3);
    assert_eq!(kind(&adts, "x.mp3"), Kind::Adts);
    assert_eq!(kind(&wav, "x.mp3"), Kind::Wav);
    assert_eq!(kind(&m4a, "x.mp3"), Kind::Mp4);
    let mut tagged = id3v2(20);
    tagged.extend_from_slice(&adts);
    assert_eq!(kind(&tagged, "voice.mp3"), Kind::Adts, "ID3 before ADTS (voice files)");
    assert_eq!(kind(b"junk", "a.M4A"), Kind::Mp4);
    assert_eq!(kind(b"junk", "a.aac"), Kind::Adts);
    assert_eq!(kind(b"junk", "a.ogg"), Kind::Mp3);
    // each one decodes whatever its name
    for (data, frames) in [(&mp3, 4 * 1152), (&adts, 4 * 1024), (&wav, 100), (&m4a, 4 * 1024)] {
        let pcm = decode::decode_all("music.mp3", data).expect("decoded");
        assert_eq!(pcm.frames(), frames);
    }
    assert!(decode::decode_all("song.ogg", &[1, 2, 3]).is_none());
}
