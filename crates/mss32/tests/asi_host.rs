//! The codec host: a codec registered through RIB (as a `Win32\*.asi` from its `DllMain`) found by file extension,
//! streams decoded, rewound, positioned; whole images decoded.

mod common;

use common::{fake_image, ramp, register_fake, tone, CLOSES, STARTS};
use mss32::asi::{self, AsiFeed, Codec, Source};
use mss32::mixer::Feed;
use mss32::rib::{self, Entry, FUNCTION};
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn fake_codec() -> Arc<Codec> {
    let p = register_fake();
    let codecs = Codec::all();
    codecs.into_iter().find(|c| c.provider == p).expect("fake codec")
}

#[test]
fn codec_found_by_extension_ignoring_case() {
    let codec = fake_codec();
    assert_eq!(codec.name, "Fake test codec");
    assert_eq!(codec.patterns, ["*.FAKE", "*.FAK2"]);
    assert!(STARTS.load(Ordering::SeqCst) >= 1, "ASI_startup called");
    for name in ["Musik\\Theme.fake", "a.FAKE", "x.y.Fak2"] {
        assert!(codec.matches(name), "{name}");
    }
    for name in ["theme.mp3", "fake", "x.fake.wav", "."] {
        assert!(!codec.matches(name), "{name}");
    }
    let codecs = vec![codec.clone()];
    assert!(asi::find(&codecs, "b.fake").is_some());
    assert!(asi::find(&codecs, "b.aac").is_none());
}

#[test]
fn stream_reads_rewinds_and_seeks() {
    let codec = fake_codec();
    let pcm = ramp(22050, 22050); // 1 s
    let mut feed = AsiFeed::open(codec, Source::memory(fake_image(&pcm))).expect("open");
    assert_eq!((feed.rate(), feed.channels()), (22050, 1));
    // length as Miles: file bytes * 8000 / bit rate (header included: a little over 1 s)
    assert_eq!(feed.length_ms(), ((22050 * 2 + 10) * 8000 / (22050 * 16)) as u32);
    let mut out = Vec::new();
    assert_eq!(feed.read(&mut out, 1000), 1000);
    assert_eq!(out[..], pcm.data[..1000]);
    let mut rest = Vec::new();
    while feed.read(&mut rest, 4096) > 0 {}
    assert_eq!(rest[..], pcm.data[1000..], "to the true end");
    assert_eq!(feed.read(&mut rest, 10), 0, "end");
    assert!(feed.rewind());
    let mut again = Vec::new();
    feed.read(&mut again, 5);
    assert_eq!(again, [0, 1, 2, 3, 4]);
    feed.seek_ms(500);
    let mut mid = Vec::new();
    feed.read(&mut mid, 1);
    assert_eq!(mid, [11025]);
    let closes = CLOSES.load(Ordering::SeqCst);
    drop(feed);
    assert!(CLOSES.load(Ordering::SeqCst) > closes, "ASI_stream_close at drop");
}

#[test]
fn stream_from_a_file() {
    let codec = fake_codec();
    let pcm = tone(44100, 2, 220.0, 9000.0, 300);
    let dir = std::env::temp_dir().join(format!("mss32-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("song.fake");
    std::fs::write(&path, fake_image(&pcm)).unwrap();
    let source = Source::file(std::fs::File::open(&path).unwrap()).unwrap();
    let mut feed = AsiFeed::open(codec, source).unwrap();
    let mut out = Vec::new();
    while feed.read(&mut out, 1000) > 0 {}
    assert_eq!(out, pcm.data);
    drop(feed);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn refused_files() {
    let codec = fake_codec();
    assert!(AsiFeed::open(codec.clone(), Source::memory(b"ID3 not fake".to_vec())).is_none());
    assert!(AsiFeed::open(codec, Source::memory(Vec::new())).is_none());
}

#[test]
fn whole_image_decode() {
    let codec = fake_codec();
    let pcm = tone(22050, 2, 1000.0, 3000.0, 100);
    assert_eq!(asi::decode_all(codec, fake_image(&pcm)), Some(pcm));
}

#[test]
fn registry_add_and_remove() {
    let p = rib::new_provider();
    let e = [Entry { ty: FUNCTION, name: b"F\0".as_ptr(), token: 7, subtype: 0 }];
    unsafe {
        rib::register(p, b"Test iface\0".as_ptr(), 1, e.as_ptr());
        rib::register(p, b"Test iface\0".as_ptr(), 1, e.as_ptr());
    }
    assert_eq!(rib::interface(p, "Test iface").unwrap().len(), 2);
    assert_eq!(rib::token(&rib::interface(p, "Test iface").unwrap(), FUNCTION, "F"), Some(7));
    assert!(rib::providers("Test iface").contains(&p));
    unsafe { rib::unregister(p, core::ptr::null(), 0, core::ptr::null()) };
    assert!(rib::interface(p, "Test iface").is_none());
    // a provider without "ASI stream" is no codec
    unsafe { rib::register(p, b"ASI codec\0".as_ptr(), 1, e.as_ptr()) };
    assert!(Codec::from_provider(p).is_none());
    unsafe { rib::unregister(p, b"ASI codec\0".as_ptr(), 0, core::ptr::null()) };
    assert!(rib::interface(p, "ASI codec").is_none());
}

#[test]
fn library_handle_during_load() {
    let p = rib::new_provider();
    rib::set_loading(p);
    assert_eq!(rib::library_handle(), p);
    rib::set_loading(0);
    assert_ne!(rib::library_handle(), p, "outside a load: a new provider");
}
