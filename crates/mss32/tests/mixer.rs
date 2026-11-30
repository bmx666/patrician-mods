//! Voices and the mix: rates, volume, pan, master volume, end of a sound, low-pass filter.

mod common;

use common::{peak, ramp, tone};
use mss32::filter::Lowpass;
use mss32::mixer::{convert, pan_gains, Mixer, Voice};
use mss32::wav::Pcm;
use mss32::{SMP_DONE, SMP_PLAYING, SMP_STOPPED};

fn playing(pcm: Pcm) -> Voice {
    let mut v = Voice::new();
    v.set_pcm(pcm);
    v.start();
    v
}

fn mix(m: &mut Mixer, voices: &mut [&mut Voice], frames: usize) -> Vec<i16> {
    let mut out = vec![0i16; frames * 2];
    m.mix(voices.iter_mut().map(|v| &mut **v), &mut out);
    out
}

#[test]
fn same_rate_is_an_exact_copy() {
    let pcm = ramp(44100, 1000);
    let mut v = playing(pcm.clone());
    let mut m = Mixer::new(44100);
    let out = mix(&mut m, &mut [&mut v], 1000);
    let left: Vec<i16> = out.chunks(2).map(|s| s[0]).collect();
    let right: Vec<i16> = out.chunks(2).map(|s| s[1]).collect();
    assert_eq!(left, pcm.data);
    assert_eq!(right, pcm.data, "mono at the centre: both channels full");
    assert_eq!(v.status, SMP_PLAYING, "last frame not passed yet");
    mix(&mut m, &mut [&mut v], 1);
    assert_eq!(v.status, SMP_DONE);
    assert!(v.ended);
}

#[test]
fn half_rate_takes_twice_the_frames() {
    let mut v = playing(ramp(22050, 100));
    let mut m = Mixer::new(44100);
    let out = mix(&mut m, &mut [&mut v], 199);
    assert_eq!(v.status, SMP_PLAYING);
    // interpolated between the source frames
    assert_eq!((out[2], out[4], out[6]), (1, 1, 2));
    assert_eq!(out[0], 0);
    mix(&mut m, &mut [&mut v], 2);
    assert_eq!(v.status, SMP_DONE);
}

#[test]
fn volume_pan_and_master() {
    let pcm = Pcm { rate: 44100, channels: 1, data: vec![12700; 64] };
    let mut v = playing(pcm.clone());
    let mut m = Mixer::new(44100);
    v.volume = 64;
    v.pan = 0;
    let out = mix(&mut m, &mut [&mut v], 8);
    assert_eq!((out[0], out[1]), (6400, 0), "pan 0: left only");
    v.pan = 127;
    let out = mix(&mut m, &mut [&mut v], 8);
    assert_eq!((out[0], out[1]), (0, 6400), "pan 127: right only");
    v.pan = 96;
    let (l, r) = pan_gains(96);
    assert!((l - 31.0 / 63.0).abs() < 1e-6 && r == 1.0);
    v.volume = 127;
    v.pan = 64;
    m.master = 0;
    assert_eq!(peak(&mix(&mut m, &mut [&mut v], 8), 0), 0, "master 0");
}

#[test]
fn voices_sum_and_clip() {
    let loud = Pcm { rate: 44100, channels: 2, data: vec![30000, -30000].repeat(32) };
    let mut a = playing(loud.clone());
    let mut b = playing(loud);
    let mut m = Mixer::new(44100);
    let out = mix(&mut m, &mut [&mut a, &mut b], 4);
    assert_eq!((out[0], out[1]), (32767, -32768));
}

#[test]
fn stopped_resumed_and_ended_voices() {
    let mut v = playing(ramp(44100, 100));
    let mut m = Mixer::new(44100);
    mix(&mut m, &mut [&mut v], 10);
    v.stop();
    assert_eq!(v.status, SMP_STOPPED);
    assert_eq!(peak(&mix(&mut m, &mut [&mut v], 10), 0), 0, "stopped: silent");
    v.resume();
    let out = mix(&mut m, &mut [&mut v], 1);
    assert_eq!(out[0], 10, "goes on where it stopped");
    v.end();
    assert_eq!(v.status, SMP_DONE);
    v.start();
    assert_eq!(mix(&mut m, &mut [&mut v], 1)[0], 0, "start: from the beginning");
}

#[test]
fn sample_positions_in_ms() {
    let mut v = playing(ramp(44100, 44100));
    let mut m = Mixer::new(44100);
    assert_eq!((v.length_ms(), v.position_ms()), (1000, 0));
    mix(&mut m, &mut [&mut v], 22050);
    assert_eq!(v.position_ms(), 500);
    v.set_position_ms(250);
    assert_eq!(v.position_ms(), 250);
    mix(&mut m, &mut [&mut v], 44100);
    assert_eq!(v.position_ms(), 1000, "at the end: the length");
}

#[test]
fn lowpass_passes_low_and_cuts_high() {
    let mut f = Lowpass::new(44100);
    assert_eq!(f.cutoff, 100.0);
    assert_eq!(f.set_cutoff(400.0), 100.0);
    // DC passes (gain 1)
    let mut y = 0.0;
    for _ in 0..20000 {
        y = f.process(0, 10000.0);
    }
    assert!((y - 10000.0).abs() <= 1.0, "DC gain: {y}");
    // 5 kHz: far above 400 Hz (12 dB / octave): below 1 %
    let mut f = Lowpass::new(44100);
    f.set_cutoff(400.0);
    let hi = tone(44100, 1, 5000.0, 10000.0, 200);
    // filtered from the start, measured after 100 ms: the switch-on transient has decayed (steady peak ~59)
    let out: Vec<f32> = hi.data.iter().map(|&x| f.process(1, f32::from(x))).collect();
    let max = out[4410..].iter().map(|y| y.abs()).fold(0.0f32, f32::max);
    assert!(max < 100.0, "5 kHz through 400 Hz low-pass: {max}");
    // channels keep separate states
    let mut f = Lowpass::new(44100);
    f.process(0, 30000.0);
    assert_eq!(f.process(1, 0.0), 0.0);
}

#[test]
fn lowpass_cutoff_limits() {
    let mut f = Lowpass::new(22050);
    f.set_cutoff(1.0e6);
    assert_eq!(f.cutoff, 22050.0 * 0.5 - 1.0);
    f.set_cutoff(5.0);
    assert_eq!(f.cutoff, 20.0);
    f.set_cutoff(f32::NAN);
    assert_eq!(f.cutoff, 20.0);
}

#[test]
fn filter_on_a_voice() {
    let mut plain = playing(tone(44100, 1, 6000.0, 10000.0, 100));
    let mut filtered = playing(tone(44100, 1, 6000.0, 10000.0, 100));
    let mut f = Lowpass::new(44100);
    f.set_cutoff(400.0);
    filtered.filter = Some(f);
    let mut m = Mixer::new(44100);
    let a = mix(&mut m, &mut [&mut plain], 4000);
    let b = mix(&mut m, &mut [&mut filtered], 4000);
    assert!(peak(&a[2000..], 0) > 9000);
    assert!(peak(&b[2000..], 0) < 200);
}

#[test]
fn device_formats() {
    let mut out = Vec::new();
    convert(&[1000, -1000, 32767, 32767], 2, 16, &mut out);
    assert_eq!(out, [0xe8, 0x03, 0x18, 0xfc, 0xff, 0x7f, 0xff, 0x7f]);
    convert(&[1000, -1000, 32767, 32767], 1, 16, &mut out);
    assert_eq!(out, [0, 0, 0xff, 0x7f]);
    convert(&[-32768, -32768, 32767, 0], 1, 8, &mut out);
    assert_eq!(out, [0, 128 + 63]);
}
