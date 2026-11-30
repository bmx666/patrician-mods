// Compiles the built-in decoders, shared with the ASI codecs: minimp3 (../asi-mp3/c, CC0) and FAAD3
// (../asi-aac/faad3, LGPL-2.1-or-later, see faad3/UPSTREAM) as its "build without Meson" with every feature:
// MAX_CHANNELS 8 (coupling.c, downmix to stereo in the decoder), PS, DAB+ (960 frames), DRC. For 32-bit x86
// they are built for SSE2 (no x87 code, which Rosetta 2 emulates slowly); the flags come after the defaults of
// cc (-march=i686 for i686 targets), so they win. Host builds (tests) use the host's defaults.
const LIBFAAD: &[&str] = &[
    "decoder", "bits", "asc", "huffman", "syntax", "dequant", "stereo", "tns", "imdct", "sbr", "ps", "sbr_dec_tables",
    "coupling",
];
const COMMON: &[&str] = &["fft", "sbr_tables", "sfb_tables"];

fn build() -> cc::Build {
    let mut b = cc::Build::new();
    b.opt_level(2).warnings(false).flag_if_supported("-fno-stack-protector");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") {
        b.flag("-march=pentium4").flag("-msse2").flag_if_supported("-mfpmath=sse");
    }
    b
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../asi-mp3/c");
    println!("cargo:rerun-if-changed=../asi-aac/faad3");
    build().file("../asi-mp3/c/minimp3.c").include("../asi-mp3/c").compile("mss32_minimp3");
    build()
        .files(LIBFAAD.iter().map(|f| format!("../asi-aac/faad3/libfaad/{f}.c")))
        .files(COMMON.iter().map(|f| format!("../asi-aac/faad3/common/{f}.c")))
        .include("../asi-aac/faad3/include")
        .include("../asi-aac/faad3/common")
        .include("../asi-aac/faad3/libfaad")
        .define("MAX_CHANNELS", "8")
        .define("COMMON_PREFIX", "faad_")
        .define("PACKAGE", "\"faad\"")
        .define("PACKAGE_VERSION", "\"3.0.0\"")
        .compile("mss32_faad3");
}
