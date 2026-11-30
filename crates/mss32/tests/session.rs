//! A sound session as the games run it (P2 0x43c0f0 .. 0x43e6a0, P3 the same): start-up, effects from archive
//! images, music streams with fades, endless loop, pause, low-pass on the stream's sample, a one-shot voice
//! stream that ends, shut-down. The mix is pulled here as the output thread would. Streams are PCM WAV (exact
//! sample values) and coded MP3 / AAC files made by the test helpers.

mod common;

use common::{adts_stream, id3v2, m4a, mp3_frame, peak, ramp, repeat, tone, Gapless};
use mss32::api::{State, DEVICE_NAME, DRIVER, FILTER, SAMPLE_BASE};
use mss32::source::Source;
use mss32::wav::{self, Pcm};
use mss32::{DIG_USE_WAVEOUT, SMP_DONE, SMP_FREE, SMP_PLAYING, SMP_STOPPED, SP_FILTER};

const RATE: u32 = 44100;

/// Start-up as the games: preference, 44.1 kHz 16-bit stereo, 20 effect samples.
fn game_start() -> (State, Vec<u32>) {
    let mut s = State::new();
    s.started = true;
    assert_eq!(s.set_preference(DIG_USE_WAVEOUT as u32, 0), 0);
    assert!(!s.uses_waveout());
    let dig = s.open_driver(RATE, 2, 16).expect("driver");
    assert_eq!(dig, DRIVER);
    // the games retry with waveOut when the device name has "Emulated"
    assert!(!DEVICE_NAME.windows(8).any(|w| w == b"Emulated"));
    let samples: Vec<u32> = (0..20).map(|_| s.allocate_sample(dig)).collect();
    assert!(samples.iter().all(|&h| h >= SAMPLE_BASE));
    for &h in &samples {
        assert_eq!(s.sample_status(h), SMP_DONE);
    }
    (s, samples)
}

fn run(s: &mut State, ms: u32) -> Vec<i16> {
    let mut out = vec![0i16; (RATE * ms / 1000) as usize * 2];
    // in 25 ms buffers, as the output thread
    for chunk in out.chunks_mut((RATE / 40) as usize * 2) {
        s.mix(chunk);
    }
    out
}

/// A stream file of `pcm` (PCM WAV).
fn wave(pcm: &Pcm) -> Vec<u8> {
    wav::pcm16_encode(pcm)
}

fn open(s: &mut State, name: &str, image: Vec<u8>) -> u32 {
    let feed = State::stream_feed(name, Source::memory(image)).expect("decoder");
    let h = s.open_stream(DRIVER, feed);
    assert_ne!(h, 0);
    h
}

#[test]
fn effects_like_the_game() {
    let (mut s, samples) = game_start();
    let image = wav::ima_encode(&tone(RATE, 1, 800.0, 12000.0, 200), 1024);
    let h = samples[3];
    // 0x43d420: init, named file (archive image), pan, volume, start
    s.init_sample(h);
    let pcm = State::decode_image("musik\\MenueSounds\\klick.wav", &image);
    assert_eq!(s.set_sample_pcm(h, pcm), 1);
    assert_eq!(s.sample_status(h), SMP_DONE, "set, not started");
    s.set_sample_pan(h, 0);
    s.set_sample_volume(h, 100);
    assert_eq!((s.sample_pan(h), s.sample_volume(h)), (0, 100));
    s.start_sample(h);
    assert_eq!(s.sample_status(h), SMP_PLAYING);
    let out = run(&mut s, 100);
    assert!(peak(&out, 0) > 5000, "left plays");
    assert_eq!(peak(&out, 1), 0, "pan 0: right silent");
    assert_eq!(s.sample_ms(h), (200, 100));
    run(&mut s, 125);
    assert_eq!(s.sample_status(h), SMP_DONE, "played out");
    // 0x43c740: playing samples stopped and ended
    s.start_sample(h);
    s.stop_sample(h);
    assert_eq!(s.sample_status(h), SMP_STOPPED);
    s.end_sample(h);
    assert_eq!(s.sample_status(h), SMP_DONE);
    // a broken image: nothing to start
    assert_eq!(s.set_sample_pcm(h, State::decode_image("x.wav", b"RIFF....junk")), 0);
    s.start_sample(h);
    assert_eq!(s.sample_status(h), SMP_DONE);
    // 0x43bda0: end + release
    for &h in &samples {
        s.end_sample(h);
        assert!(s.release_sample(h).is_some());
        assert_eq!(s.sample_status(h), SMP_FREE);
    }
}

#[test]
fn effect_with_low_pass_and_ms_position_queries() {
    let (mut s, samples) = game_start();
    let h = samples[0];
    let pcm = State::decode_image("a.wav", &wav::pcm16_encode(&tone(RATE, 2, 5000.0, 10000.0, 500)));
    s.set_sample_pcm(h, pcm);
    // 0x43d420 with the filter flag: the attribute name enumerated from the filter, cutoff 400 Hz
    assert_eq!(s.set_sample_processor(h, SP_FILTER, FILTER), 0);
    let previous = s.set_filter_preference(h, b"Lowpass Cutoff", 400.0);
    assert_eq!(f32::from_bits(previous as u32), 100.0);
    s.start_sample(h);
    let out = run(&mut s, 200);
    assert!(peak(&out[RATE as usize / 10..], 0) < 300, "5 kHz muffled");
    assert_eq!(s.set_sample_processor(h, SP_FILTER, 0), FILTER, "off again");
    let out = run(&mut s, 100);
    assert!(peak(&out, 0) > 8000);
    // init clears the filter
    s.set_sample_processor(h, SP_FILTER, FILTER);
    s.init_sample(h);
    assert_eq!(s.set_filter_preference(h, b"Lowpass Cutoff", 400.0), -1);
}

#[test]
fn music_streams_fade_loop_pause_and_close() {
    let (mut s, _) = game_start();
    let song = ramp(22050, 22050); // 1 s, 22.05 kHz
    // 0x43c9a0: open, volume 0, start, endless, then the fade-in (0x43e300) raises the volume each frame
    let m = open(&mut s, "Musik\\RegionenMusic\\theme.mp3", wave(&song));
    assert_eq!(s.stream_status(m), SMP_DONE as i32, "open, not started");
    s.set_stream_volume(m, 0);
    s.start_stream(m);
    s.set_stream_loop_count(m, 0);
    assert_eq!(s.stream_status(m), SMP_PLAYING as i32);
    let (total, now) = s.stream_ms(m);
    assert_eq!((total, now), (1000, 0));
    for v in 1..=100 {
        s.set_stream_volume(m, v);
        assert_eq!(s.stream_volume(m), v, "the fade reads back what it set");
        run(&mut s, 10);
    }
    assert_eq!(s.stream_status(m), SMP_PLAYING as i32, "looping, not done after 1 s");
    let (_, now) = s.stream_ms(m);
    assert!((0..1000).contains(&now));
    run(&mut s, 1500);
    assert_eq!(s.stream_status(m), SMP_PLAYING as i32);
    // remaining (0x43cef0): total - position
    let (total, now) = s.stream_ms(m);
    assert!(total - now > 0 && total - now <= 1000);
    // low-pass on the stream's sample (the games read it at HSTREAM+0xC)
    assert_eq!(s.set_sample_processor(m, SP_FILTER, FILTER), 0);
    assert_ne!(s.set_filter_preference(m, b"Lowpass Cutoff", 400.0), -1);
    // 0x43c740 / 0x43c8b0: pause, resume
    s.pause_stream(m, true);
    assert_eq!(s.stream_status(m), SMP_STOPPED as i32);
    assert_eq!(peak(&run(&mut s, 50), 0), 0, "paused: silent");
    s.pause_stream(m, false);
    assert_eq!(s.stream_status(m), SMP_PLAYING as i32);
    assert!(peak(&run(&mut s, 50), 0) > 0);
    // a stream handle is not a sample to release
    assert!(s.release_sample(m).is_none());
    assert!(s.close_stream(m).is_some());
    assert_eq!(s.stream_status(m), -1);
    assert!(s.close_stream(m).is_none());
}

#[test]
fn one_shot_voice_stream_ends_and_restarts() {
    let (mut s, _) = game_start();
    let voice = tone(RATE, 1, 300.0, 9000.0, 400);
    // 0x43c560 (tutorial voice): open, volume, start; loop count stays 1
    let v = open(&mut s, "musik\\tutorial_de\\1_1de.aac", wave(&voice));
    s.set_stream_volume(v, 127);
    s.start_stream(v);
    let out = run(&mut s, 300);
    assert!(peak(&out, 0) > 8000);
    assert_eq!(s.stream_status(v), SMP_PLAYING as i32);
    run(&mut s, 150);
    // 0x43c460 closes streams whose status is DONE
    assert_eq!(s.stream_status(v), SMP_DONE as i32);
    assert_eq!(s.stream_ms(v).1, s.stream_ms(v).0, "at the end: the length");
    s.start_stream(v);
    assert_eq!(s.stream_status(v), SMP_PLAYING as i32, "started again from the start");
    assert!(s.stream_ms(v).1 < 50);
    s.close_stream(v);
}

#[test]
fn stream_length_and_seek_as_the_game_uses_them() {
    let (mut s, _) = game_start();
    let song = ramp(44100, 88200); // 2 s
    // 0x43cf30: open, length, close
    let probe = open(&mut s, "a.mp3", wave(&song));
    assert_eq!(s.stream_ms(probe).0, 2000);
    s.pause_stream(probe, true);
    s.close_stream(probe);
    // 0x43cce0: open, set position, read it back, start
    let m = open(&mut s, "a.mp3", wave(&song));
    s.set_stream_ms(m, 1500);
    assert_eq!(s.stream_ms(m).1, 1500);
    s.start_stream(m);
    let out = run(&mut s, 1);
    // ramp value at frame 1.5 s = 66150 % 30000
    assert_eq!(out[0], (66150 % 30000) as i16);
    assert!((1500..=1501).contains(&s.stream_ms(m).1));
    run(&mut s, 600);
    assert_eq!(s.stream_status(m), SMP_DONE as i32, "plays once");
    s.close_stream(m);
}

#[test]
fn files_without_decoder_and_shut_down() {
    let (mut s, samples) = game_start();
    assert!(State::stream_feed("song.ogg", Source::memory(vec![1, 2, 3])).is_none());
    assert!(State::stream_feed("song.mp3", Source::memory(b"ID3 tag, no audio".to_vec())).is_none());
    let image = wav::pcm16_encode(&tone(RATE, 2, 1.0, 1.0, 100));
    assert!(State::stream_feed("Musik\\SeeschlachtWaves\\k.wav", Source::memory(image)).is_some());
    // master volume (0x4b07c0)
    s.set_master_volume(DRIVER, 0);
    let m = open(&mut s, "x.mp3", wave(&tone(RATE, 1, 440.0, 9000.0, 300)));
    s.start_stream(m);
    assert_eq!(peak(&run(&mut s, 50), 0), 0);
    // 0x43bda0 / exit: waveOutClose takes every sample and stream
    let left = s.close_driver(DRIVER);
    assert_eq!(left.len(), samples.len() + 1);
    assert_eq!(s.allocate_sample(DRIVER), 0, "no driver");
    assert_eq!(s.stream_status(m), -1);
    assert!(s.open_driver(RATE, 2, 16).is_ok(), "open again");
    assert!(s.open_driver(RATE, 2, 16).is_err(), "one driver at a time");
    assert!(State::format_ok(22050, 1, 8));
    assert!(!State::format_ok(44100, 6, 16));
}

#[test]
fn coded_streams_like_the_game() {
    let (mut s, _) = game_start();
    // music MP3 (ID3 tag first), endless: plays past its end
    let mut song = id3v2(64);
    song.extend(repeat(&mp3_frame(true), 40)); // 40 * 1152 frames, about 1045 ms
    let m = open(&mut s, "Musik\\RegionenMusic\\theme.mp3", song);
    assert_eq!(s.stream_ms(m).0, (40 * 1152 * 1000 / 44100) as i32, "exact length");
    s.set_stream_loop_count(m, 0);
    s.start_stream(m);
    run(&mut s, 2500);
    assert_eq!(s.stream_status(m), SMP_PLAYING as i32);
    s.close_stream(m);
    // tutorial voice: AAC (ADTS) under an .mp3 name, ID3v2 first, plays once to DONE
    let mut voice = id3v2(20);
    voice.extend(adts_stream(false, 20)); // 20 * 1024 frames, 464 ms
    let v = open(&mut s, "musik\\tutorial_de\\1_1de.mp3", voice);
    assert_eq!(s.stream_ms(v).0, 464);
    s.start_stream(v);
    run(&mut s, 400);
    assert_eq!(s.stream_status(v), SMP_PLAYING as i32);
    run(&mut s, 100);
    assert_eq!(s.stream_status(v), SMP_DONE as i32);
    s.close_stream(v);
    // M4A with a seek
    let a = open(&mut s, "x.m4a", m4a(true, 50, Gapless::Edit(1000, 2112)));
    assert_eq!(s.stream_ms(a).0, 1000);
    s.set_stream_ms(a, 900);
    s.start_stream(a);
    run(&mut s, 50);
    assert_eq!(s.stream_status(a), SMP_PLAYING as i32);
    run(&mut s, 75);
    assert_eq!(s.stream_status(a), SMP_DONE as i32);
}
