//! Fixes of original game bugs and small display improvements.
use crate::util::*;
use pcore::game::Base;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Music, ambience and tutorial voice (port of the exe fixes, `crates/exe/src/sound.rs`). Audio manager: streams +0
/// ambience / +4 old ambience / +8 music / +0Ch old music / +10h building sound / +14h jingle, volumes +1B8h music /
/// +1BCh effects, percent +1D8h.. per stream, +1C6h / +1C7h fade flags, +1E0h title flag. The original:
/// - plays the tutorial voice in the slot of the building sound with the title flag set: no music or ambience until a
///   building is left, and leaving one raises the music under the voice; opening the options closes the voice
/// - ends the fade-in of the new track with the fade-out of the old one (one flag), and derives the step of the
///   fade-out from the current slider: a low slider = minutes of the old track
/// - fades the menu music in a thread that changes and closes whatever +8 holds, and refuses music meanwhile (for good
///   when the thread ends before its pointer +120h is stored)
/// - keeps the title flag of a game that was left: no menu music; P2 also none after a start with volume 0
///
/// Here the voice has its own stream; while it is heard everything else goes down to `DUCK_PCT` percent.
pub fn music_fade(p: &mut Plan, base: Base) -> Result<(), String> {
    let p2 = base == Base::P2;
    let a = SND.set(match base {
        Base::P2 => Snd {
            p2,
            audio: 0x66c4c8,
            time: 0x676968,
            menu_name: 0x268,
            copy: 0x5fa4b4,
            music_play: 0x43c9a0,
            begin_thread: 0x600cfb,
            sample_volume: 0x61a720,
            set_sample_volume: 0x61a724,
            sample_status: 0x61a750,
            open: 0x61a754,
            start: 0x61a748,
            pause: 0x61a7a4,
            close: 0x61a7a8,
            status: 0x61a7c4,
            volume: 0x61a728,
            set_volume: 0x61a76c,
        },
        Base::P3 => Snd {
            p2,
            audio: 0x6cbdb8,
            time: 0x6dccf0,
            menu_name: 0x288,
            copy: 0x64efc8,
            music_play: 0x4426c0,
            begin_thread: 0x654296,
            sample_volume: 0x66a598,
            set_sample_volume: 0x66a59c,
            sample_status: 0x66a5c8,
            open: 0x66a5cc,
            start: 0x66a5c0,
            pause: 0x66a61c,
            close: 0x66a620,
            status: 0x66a63c,
            volume: 0x66a5a0,
            set_volume: 0x66a5e4,
        },
    });
    let at = |f2: u32, f3: u32| if p2 { f2 } else { f3 };
    // whole functions: thread start, fades per frame
    p.detour(at(0x43ccb0, 0x4429d0), &hex("568bf18b4668"), thread_start as *const () as usize as u32)?;
    p.detour(at(0x43e300, 0x444030), &hex("5355568bf1"), fade_update as *const () as usize as u32)?;
    // calls of the game's functions: (site, original target, ours)
    let title_play = at(0x43c560, 0x442280);
    let title_close = at(0x43db70, 0x4438a0);
    let menu_music = if p2 { menu_music_p2 as *const () } else { menu_music_p3 as *const () };
    for (site, from, to) in [
        (at(0x5de324, 0x637e14), title_play, voice_play as *const ()),
        (at(0x5dd20b, 0x636cfb), title_close, tutorial_clear as *const ()),
        (at(0x422596, 0x423a9e), title_close, options_open as *const ()),
        (at(0x42bbd5, 0x42f237), a.music_play, menu_music),
    ] {
        p.patch(site, &call_bytes(site, from), &call_bytes(site, to as usize as u32))?;
    }
    // `call [slot]` (6 bytes) of volume functions
    for (site, slot, to) in [
        (at(0x43d863, 0x443593), a.set_sample_volume, sample_set as *const ()), // play
        (at(0x43d364, 0x443094), a.sample_volume, sample_get as *const ()),     // new sample volume
        (at(0x43d378, 0x4430a8), a.set_sample_volume, sample_set as *const ()),
        (at(0x43d390, 0x4430c0), a.set_sample_volume, sample_set as *const ()),
        (at(0x43c633, 0x442353), a.set_volume, stream_set as *const ()), // building sound start
        (at(0x43caf5, 0x44281a), a.set_volume, stream_set as *const ()), // music start without fade
        (at(0x43d0e2, 0x442e12), a.set_volume, slider_music as *const ()),
        (at(0x43d281, 0x442fb1), a.set_volume, slider_effects as *const ()),
    ] {
        let new = cat(&[&call_bytes(site, to as usize as u32), &[0x90]]);
        p.patch(site, &cat(&[&hex("ff15"), &le(slot)]), &new)?;
    }
    // music start: fade thread +120h not tested (`jne` -> nops)
    let (site, to) = (at(0x43ca03, 0x442725), at(0x43cb71, 0x442896));
    p.patch(site, &jcc_bytes(0x85, site, to), &[0x90; 6])?;
    // play sound: the title flag refuses in the tutorial too (`sete cl` -> `mov cl,1`)
    p.patch(at(0x43d472, 0x4431a2), &hex("0f94c1"), &hex("b10190"))?;
    // tutorial page layout: close the voice only for a new page
    let site = at(0x5de49a, 0x637f8a);
    p.mid(site, 5, &call_bytes(site, title_close), &[], &[], tutorial_layout, 0)?;
    // back from the options: `mov eax,[map view]`
    let ins: &'static [u8] = if p2 { &[0xa1, 0x28, 0x2c, 0x75, 0x00] } else { &[0xa1, 0xac, 0x51, 0x6e, 0x00] };
    p.mid(at(0x4227a0, 0x423cb2), 5, ins, &[Ins::Bytes(ins)], &[], options_closed, 0)?;
    // main menu per frame (shared with the language selector of localization.dll)
    let ins: &'static [u8] = if p2 { &[0xa0, 0x53, 0x68, 0x67, 0x00] } else { &[0xa0, 0xdb, 0xcb, 0x6d, 0x00] };
    p.mid(at(0x42be90, 0x42f4f0), 5, ins, &[Ins::Bytes(ins)], &[], menu_frame, 0)
}

/// Addresses: globals, game functions, import slots of the Miles functions.
struct Snd {
    p2: bool,
    /// Pointer to the audio manager.
    audio: u32,
    /// Frame time (ms).
    time: u32,
    /// Menu music file name (`CString`) in the main menu object.
    menu_name: u32,
    /// `CString` copy constructor.
    copy: u32,
    music_play: u32,
    begin_thread: u32,
    sample_volume: u32,
    set_sample_volume: u32,
    sample_status: u32,
    open: u32,
    start: u32,
    pause: u32,
    close: u32,
    status: u32,
    volume: u32,
    set_volume: u32,
}

static SND: Cell<Snd> = Cell::new();
/// Tutorial voice (HSTREAM, 0 none).
static VOICE: AtomicU32 = AtomicU32::new(0);
/// Frame time at which the voice was last heard.
static VOICE_HEARD: AtomicU32 = AtomicU32::new(0);
/// Everything but the voice is lowered.
static DUCKED: AtomicBool = AtomicBool::new(false);
/// Frame time of the last volume step of the building sound.
static TITLE_STEP: AtomicU32 = AtomicU32::new(0);
/// Music stream handed over to `fade_thread` (0 none).
static FADE_OUT: AtomicU32 = AtomicU32::new(0);
/// The last start of the menu music worked.
static MENU_MUSIC: AtomicBool = AtomicBool::new(false);

/// Miles status of samples and streams.
const DONE: u32 = 2;
const PLAYING: u32 = 4;
const MAX_VOLUME: i32 = 0x7f;
const FADE_MS: i32 = 5000;
const DUCK_PCT: i32 = 25;
/// Lowering: ms per volume unit.
const DUCK_STEP_MS: u32 = 8;
/// The volumes stay low so long after the voice (the pause between two pages is shorter).
const DUCK_HOLD_MS: u32 = 1000;

unsafe fn ail1(slot: u32, a: u32) -> u32 {
    let f: unsafe extern "system" fn(u32) -> u32 = core::mem::transmute(rd32(slot) as usize);
    f(a)
}

unsafe fn ail2(slot: u32, a: u32, b: u32) -> u32 {
    let f: unsafe extern "system" fn(u32, u32) -> u32 = core::mem::transmute(rd32(slot) as usize);
    f(a, b)
}

unsafe fn now() -> u32 {
    rd32(SND.get().time)
}

fn duck(v: i32) -> i32 {
    if DUCKED.load(Ordering::Relaxed) { v * DUCK_PCT / 100 } else { v }
}

unsafe fn stream_close(stream: u32) {
    ail2(SND.get().pause, stream, 1);
    ail1(SND.get().close, stream);
}

/// Stream in the manager field `field`: closed, 0.
unsafe fn field_close(field: u32) {
    let stream = rd32(field);
    if stream != 0 {
        stream_close(stream);
        wr32(field, 0);
    }
}

unsafe fn voice_close() {
    let voice = VOICE.swap(0, Ordering::Relaxed);
    if voice != 0 {
        stream_close(voice);
    }
}

/// Volumes lowered / raised: playing samples at once, streams by the fades.
unsafe fn duck_set(s: u32, on: bool) {
    let a = SND.get();
    if DUCKED.swap(on, Ordering::Relaxed) == on {
        return;
    }
    for i in 0..20 {
        let sample = rd32(s + 0x18 + 4 * i);
        if ail1(a.sample_status, sample) == PLAYING {
            let v = ail1(a.sample_volume, sample) as i32;
            let v = if on { duck(v) } else { (v * 100 / DUCK_PCT).min(MAX_VOLUME) };
            ail2(a.set_sample_volume, sample, v as u32);
        }
    }
    for (flag, time) in [(0x1c6, 0x1c8), (0x1c7, 0x1d0)] {
        wr8(s + flag, 1);
        wr32(s + time, now());
    }
}

/// Per frame: finished voice closed, volumes by the state of the voice.
unsafe fn duck_update(s: u32) {
    let voice = VOICE.load(Ordering::Relaxed);
    let status = if voice != 0 { ail1(SND.get().status, voice) } else { DONE };
    if status == DONE {
        voice_close();
    }
    if status == PLAYING && rd32(s + 0x1bc) != 0 {
        VOICE_HEARD.store(now(), Ordering::Relaxed);
        duck_set(s, true);
    } else if now().wrapping_sub(VOICE_HEARD.load(Ordering::Relaxed)) >= DUCK_HOLD_MS {
        duck_set(s, false);
    }
}

/// Tutorial voice instead of 43C560 / 442280 `(FFFFh, name, 0)`.
unsafe extern "thiscall" fn voice_play(s: u32, _index: u32, name: u32, _flag: u32) {
    let a = SND.get();
    voice_close();
    let volume = rd32(s + 0x1bc) as i32;
    if rd32(s + 0x68) == 0 || volume == 0 {
        return;
    }
    let open: unsafe extern "system" fn(u32, u32, u32) -> u32 = core::mem::transmute(rd32(a.open) as usize);
    let stream = open(rd32(s + 0x68), name, 0x3e800);
    if stream == 0 {
        return;
    }
    ail2(a.set_volume, stream, volume.clamp(0, MAX_VOLUME) as u32);
    ail1(a.start, stream);
    VOICE.store(stream, Ordering::Relaxed);
    duck_update(s);
}

/// Tutorial texts freed.
unsafe extern "thiscall" fn tutorial_clear(_s: u32) {
    voice_close();
}

/// Tutorial page layout `(restart)` (at `[esp+1Ch]`): 0 (display mode set, also after the options) keeps the voice.
unsafe extern "C" fn tutorial_layout(ctx: *mut Ctx, _: u32) {
    if *(*ctx).stack(0x1c) as u8 != 0 {
        voice_close();
    }
}

/// Voice and building sound paused (1) / continued (0).
unsafe fn talk_pause(s: u32, on: u32) {
    for stream in [VOICE.load(Ordering::Relaxed), rd32(s + 0x10)] {
        if stream != 0 {
            ail2(SND.get().pause, stream, on);
        }
    }
}

/// Options opened in the game: normal volumes for the sliders.
unsafe extern "thiscall" fn options_open(s: u32) {
    talk_pause(s, 1);
    duck_set(s, false);
}

unsafe extern "C" fn options_closed(_: *mut Ctx, _: u32) {
    let a = SND.get();
    let s = rd32(a.audio);
    let voice = VOICE.load(Ordering::Relaxed);
    if voice != 0 {
        ail2(a.set_volume, voice, (rd32(s + 0x1bc) as i32).clamp(0, MAX_VOLUME) as u32);
    }
    talk_pause(s, 0);
}

unsafe extern "system" fn sample_set(sample: u32, v: i32) -> u32 {
    ail2(SND.get().set_sample_volume, sample, duck(v) as u32)
}

/// Current sample volume, compared with the new one before that is set; lowered: never equal.
unsafe extern "system" fn sample_get(sample: u32) -> u32 {
    if DUCKED.load(Ordering::Relaxed) {
        return u32::MAX;
    }
    ail1(SND.get().sample_volume, sample)
}

unsafe extern "system" fn stream_set(stream: u32, v: i32) -> u32 {
    TITLE_STEP.store(now(), Ordering::Relaxed);
    ail2(SND.get().set_volume, stream, duck(v) as u32)
}

/// Volume of the music slider: the old track (also the one held quiet in a building) is never raised, a fade-in goes on.
unsafe extern "system" fn slider_music(stream: u32, v: i32) -> u32 {
    let s = rd32(SND.get().audio);
    slider_set(stream, v, stream == rd32(s + 0xc) || rd8(s + 0x1c7) != 0)
}

/// The same for the ambience and the effects slider.
unsafe extern "system" fn slider_effects(stream: u32, v: i32) -> u32 {
    let s = rd32(SND.get().audio);
    slider_set(stream, v, stream == rd32(s + 4) || rd8(s + 0x1c6) != 0)
}

unsafe fn slider_set(stream: u32, v: i32, fading: bool) -> u32 {
    let a = SND.get();
    let v = duck(v);
    if fading && v > ail1(a.volume, stream) as i32 {
        return 0;
    }
    ail2(a.set_volume, stream, v as u32)
}

/// Volume of `stream` toward `percent` * `volume` / 100 (up in 5 s, down one unit per `DUCK_STEP_MS`), `time` = frame
/// time of the last step; true: not there yet.
unsafe fn fade_in(stream: u32, percent: u32, volume: u32, time: *mut u32) -> bool {
    let a = SND.get();
    let target = duck((percent.wrapping_mul(volume) as i32 / 100).clamp(0, MAX_VOLUME));
    let cur = ail1(a.volume, stream) as i32;
    let down = cur > target;
    let step = if down { DUCK_STEP_MS } else { (FADE_MS / target.max(1)) as u32 };
    let d = now().wrapping_sub(*time) / step;
    if d == 0 {
        return true;
    }
    let v = if down { cur.saturating_sub_unsigned(d).max(target) } else { cur.saturating_add_unsigned(d).min(target) };
    ail2(a.set_volume, stream, v as u32);
    *time = now();
    v != target
}

/// Old stream in `field`: down to 0 within 5 s and closed, or to `hold` and kept; true: not there yet.
unsafe fn fade_out(field: u32, time: u32, hold: Option<i32>) -> bool {
    let a = SND.get();
    let stream = rd32(field);
    let d = now().wrapping_sub(rd32(time)) / (FADE_MS / MAX_VOLUME) as u32;
    if d == 0 {
        return true;
    }
    let cur = ail1(a.volume, stream) as i32;
    let v = cur.saturating_sub_unsigned(d);
    match hold {
        Some(hold) if v <= hold => {
            if cur > hold {
                ail2(a.set_volume, stream, hold as u32);
            }
            false
        }
        _ if v <= 0 => {
            field_close(field);
            false
        }
        _ => {
            ail2(a.set_volume, stream, v as u32);
            wr32(time, now());
            true
        }
    }
}

/// 43E300 / 444030 `()` per frame: each flag stays set until both fades are over.
unsafe extern "thiscall" fn fade_update(s: u32) {
    duck_update(s);
    if rd8(s + 0x1c6) != 0 {
        let mut on = false;
        if rd32(s) != 0 {
            on = fade_in(rd32(s), rd8(s + 0x1d8) as u32, rd32(s + 0x1bc), (s + 0x1c8) as *mut u32);
        }
        if rd32(s + 4) != 0 {
            on |= fade_out(s + 4, s + 0x1cc, None);
        }
        wr8(s + 0x1c6, on as u8);
    }
    if rd8(s + 0x1c7) != 0 {
        let mut on = false;
        if rd32(s + 8) != 0 {
            on = fade_in(rd32(s + 8), rd8(s + 0x1da) as u32, rd32(s + 0x1b8), (s + 0x1d0) as *mut u32);
        }
        if rd32(s + 0xc) != 0 {
            let hold = (rd8(s + 0x1dc) == 0).then(|| rd8(s + 0x1c4) as i32);
            on |= fade_out(s + 0xc, s + 0x1d4, hold);
        }
        wr8(s + 0x1c7, on as u8);
    }
    if rd32(s + 0x10) != 0 {
        let mut time = TITLE_STEP.load(Ordering::Relaxed);
        fade_in(rd32(s + 0x10), 100, rd32(s + 0x1bc), &mut time);
        TITLE_STEP.store(time, Ordering::Relaxed);
    }
}

/// 43CCB0 / 4429D0 `()` menu music out: its stream leaves the manager before the thread starts.
unsafe extern "thiscall" fn thread_start(s: u32) -> u32 {
    let music = rd32(s + 8);
    if rd32(s + 0x68) == 0 || music == 0 {
        return 0;
    }
    wr32(s + 8, 0);
    let old = FADE_OUT.swap(music, Ordering::AcqRel);
    if old != 0 {
        stream_close(old);
    }
    let begin: unsafe extern "system" fn(u32, u32, i32, u32, u32, u32) -> u32 =
        core::mem::transmute(SND.get().begin_thread as usize);
    begin(fade_thread as *const () as usize as u32, s, 0, 0, 0, 0)
}

/// MFC thread procedure: the stream of `thread_start` from its volume to 0 in 5 s, closed.
unsafe extern "C" fn fade_thread(_s: u32) -> u32 {
    let music = FADE_OUT.swap(0, Ordering::AcqRel);
    if music == 0 {
        return 0;
    }
    let a = SND.get();
    let volume = ail1(a.volume, music) as i32;
    for v in (1..volume).rev() {
        std::thread::sleep(std::time::Duration::from_millis((FADE_MS / volume) as u64));
        ail2(a.set_volume, music, v as u32);
    }
    stream_close(music);
    0
}

/// Main menu entered: everything of the last game closed, its flags cleared.
unsafe fn session_end(s: u32) {
    if rd32(s + 0x68) == 0 {
        return;
    }
    voice_close();
    DUCKED.store(false, Ordering::Relaxed);
    for field in [0, 4, 8, 0xc, 0x10, 0x14] {
        field_close(s + field);
    }
    // inside a building, fades, jingle, title
    for flag in [0x1c5, 0x1c6, 0x1c7, 0x1df, 0x1e0] {
        wr8(s + flag, 0);
    }
}

/// Menu music `name` (`CString`, destroyed by the callee) at once and looped, with volume 0 too: the slider then raises
/// the running stream. P3 has a parameter for that.
unsafe fn menu_play(s: u32, name: u32) {
    let a = SND.get();
    if a.p2 {
        let play: unsafe extern "thiscall" fn(u32, u32, u32, u32, u32) -> u32 = core::mem::transmute(a.music_play as usize);
        let volume = rd32(s + 0x1b8);
        if volume == 0 {
            wr32(s + 0x1b8, 1);
        }
        play(s, name, 100, 1, 1);
        if volume == 0 {
            wr32(s + 0x1b8, 0);
            if rd32(s + 8) != 0 {
                ail2(a.set_volume, rd32(s + 8), 0);
            }
        }
    } else {
        let play: unsafe extern "thiscall" fn(u32, u32, u32, u32, u32, u32) -> u32 =
            core::mem::transmute(a.music_play as usize);
        play(s, name, 100, 1, 1, 1);
    }
    MENU_MUSIC.store(rd32(s + 8) != 0, Ordering::Relaxed);
}

/// Call of the music start on entering the main menu.
unsafe extern "thiscall" fn menu_music_p2(s: u32, name: u32, _percent: u32, _now: u32, _looped: u32) -> u32 {
    session_end(s);
    menu_play(s, name);
    0
}

unsafe extern "thiscall" fn menu_music_p3(s: u32, name: u32, _percent: u32, _now: u32, _looped: u32, _silent: u32) -> u32 {
    session_end(s);
    menu_play(s, name);
    0
}

/// Main menu frame (ecx = menu): music faded out for a game that did not start, or closed by the options: again.
unsafe extern "C" fn menu_frame(ctx: *mut Ctx, _: u32) {
    let a = SND.get();
    let s = rd32(a.audio);
    if s == 0 || rd32(s + 8) != 0 || !MENU_MUSIC.load(Ordering::Relaxed) {
        return;
    }
    let copy: unsafe extern "thiscall" fn(*mut u32, u32) -> u32 = core::mem::transmute(a.copy as usize);
    let mut name = 0u32;
    copy(&mut name, (*ctx).ecx + a.menu_name);
    menu_play(s, name);
}

/// New single game screen: the top right title used the "Game settings" string pointer (same as the Details screen).
/// Use the "Single player" pointer of the main menu.
pub fn single_game_title(p: &mut Plan, base: Base) -> Result<(), String> {
    let (va, old, new) = match base {
        Base::P2 => (0x486b75, 0x647df0, 0x647a50),
        Base::P3 => (0x498135, 0x69a950, 0x69a5c4),
    };
    p.patch(va, &cat(&[&hex("8b0d"), &le(old)]), &cat(&[&hex("8b0d"), &le(new)]))
}

/// Building ambience stuck during the tutorial. Ambience (musik\Gebaeude\*.mp3) and the tutorial voice share stream
/// slot +10h; while the tutorial object exists (`[esi+1DEh]` = 1) leaving a building does not close the slot, so the
/// ambience keeps playing and no other building's ambience starts. Remember who owns the slot (OWN = building
/// ambience): on leaving a building close it whenever it is ambience, and let ambience loop as outside the tutorial.
///
/// - A (slot opened past this point, `cmp di,0FFFFh; jne`): OWN = id != 0FFFFh (tutorial voice id)
/// - B (`cmp [esi+1DEh],bl; jne` skip "loop count 0"): loop if no tutorial (original) or OWN
/// - C (`mov al,[esi+1DEh]; test al,al; jne` skip close): close if no tutorial (original) or OWN
pub fn tutorial_ambience(p: &mut Plan, base: Base) -> Result<(), String> {
    let a = match base {
        Base::P2 => Amb { a: 0x43c598, a_jne: 0x43c5b5, b: 0x43c71e, b_loop: 0x43c726, c: 0x43db23, c_skip: 0x43db4f },
        Base::P3 => Amb { a: 0x4422b8, a_jne: 0x4422d5, b: 0x44243e, b_loop: 0x442446, c: 0x443857, c_skip: 0x443883 },
    };
    p.mid(a.a, 7, &hex("6681ffffff7516"), &[], &[], amb_a, 0)?;
    p.mid(a.b, 8, &hex("389ede010000750b"), &[], &[], amb_b, 0)?;
    p.mid(a.c, 10, &hex("8a86de01000084c07522"), &[], &[], amb_c, 0)?;
    AMB.set(a);
    Ok(())
}

struct Amb {
    a: u32,
    a_jne: u32,
    b: u32,
    b_loop: u32,
    c: u32,
    c_skip: u32,
}

static AMB: Cell<Amb> = Cell::new();
static OWN: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn amb_a(ctx: *mut Ctx, _: u32) {
    let (c, a) = (&mut *ctx, AMB.get());
    let own = c.edi as u16 != 0xffff;
    OWN.store(own, Ordering::Relaxed);
    c.set_zf(!own);
    c.resume = if own { a.a_jne } else { a.a + 7 };
}

unsafe extern "C" fn amb_b(ctx: *mut Ctx, _: u32) {
    let (c, a) = (&mut *ctx, AMB.get());
    let tutorial = rd8(c.esi + 0x1de);
    // b_loop = b + 8 (original fall-through: set loop count 0), b + 13h = original jne target (skip it)
    c.resume = if tutorial == c.ebx as u8 || OWN.load(Ordering::Relaxed) { a.b_loop } else { a.b + 0x13 };
}

unsafe extern "C" fn amb_c(ctx: *mut Ctx, _: u32) {
    let (c, a) = (&mut *ctx, AMB.get());
    let tutorial = rd8(c.esi + 0x1de);
    c.eax = (c.eax & !0xff) | tutorial as u32;
    c.resume = if tutorial != 0 && !OWN.load(Ordering::Relaxed) { a.c_skip } else { a.c + 10 };
}

/// Tutorial church crash (P2): the animated panel (update 58DE20, flag `[+1D5F]` 0) streams the next frame of set 6
/// (`461B00`) into the shared animation object `[66CEBC]` unless its current set `[+38h]` is 7 (then `462100`:
/// allocate the frame array, set 6, first frame). Closing the panel (591930 -> 461AB0) frees the array and sets
/// `[+38h]` FF; opening it again (58D610, e.g. leave and re-enter the tutorial, click the church) -> `461B00` writes
/// frame 0 through the null array (crash at 461E8D). Set FF takes the `462100` path too.
pub fn panel_frames(p: &mut Plan, _: Base) -> Result<(), String> {
    // 58DF5A: xor eax,eax; mov al,[ecx+38h]; cmp eax,esi; jne 58DF6C (falls through to 58DF63: 462100 call)
    p.mid(0x58df5a, 9, &hex("33c08a41383bc67509"), &[], &[], panel_a, 0)
}

unsafe extern "C" fn panel_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let set = rd8(c.ecx + 0x38);
    c.eax = set as u32;
    c.resume = if set == c.esi as u8 || set == 0xff { 0x58df63 } else { 0x58df6c };
}

/// Stray priest frame (P2): the panel mode `[+1D30h]` (0 = start view; 1..3 tabs; 4 / 5 set by the action handlers
/// 58F9EE / 5900F6) survives a close that does not run 58DCD0 (which sets -1). Opening again (58D610) keeps it, and
/// the panel tab restore (572D2F) calls `58E6C0` only for tab 0, so a mode > 0 shows the priest frame and its animation
/// over the bare building view. Fix: the end of 58D610 sets the start view with the game's own `58E6C0(0)` (as
/// 572E10 does after an action): mode 0, tab controls and the priest frame hidden.
pub fn panel_view(p: &mut Plan, _: Base) -> Result<(), String> {
    // 58DCB1: mov byte [esi+1D5Fh],0 (replayed after the handler)
    const SITE: &[u8] = &[0xc6, 0x86, 0x5f, 0x1d, 0x00, 0x00, 0x00];
    p.mid(0x58dcb1, 7, SITE, &[Ins::Bytes(SITE)], &[], panel_view_a, 0)
}

unsafe extern "C" fn panel_view_a(ctx: *mut Ctx, _: u32) {
    let set_mode: extern "thiscall" fn(u32, u32) = core::mem::transmute(0x58e6c0usize);
    set_mode((*ctx).esi, 0);
}

/// Shipyard row "knots": the byte table (P2 6/7/4/5, P3 6/6/5/5 for snaikka / crayer / cog / holk) differs from the
/// real base speed (sailing table = knots * 115.5: 5.5 / 6 / 4.5 / 5). Table := knots * 2 (11 / 12 / 9 / 10); its only
/// reader (sprintf "%i") goes through [`knots_sprintf`]: v / 2, odd -> "%i.5". The default 0Ah is doubled too.
pub fn shipyard_knots(p: &mut Plan, base: Base) -> Result<(), String> {
    let (table, site, sprintf, default) = match base {
        Base::P2 => {
            p.check(0x623490, &hex("06070405"))?;
            (0x623490, 0x5aa409, 0x5f85f0, 0x5a8b8b)
        }
        Base::P3 => {
            p.check(0x673668, &hex("06060505 7b02b50208024202"))?;
            p.check(0x5f5843, &cat(&[&hex("68"), &le(0x6c7470), &hex("50")]))?;
            (0x673668, 0x5f5849, 0x64df80, 0x5f3ed9)
        }
    };
    let def_bytes = match base {
        Base::P2 => hex("c686dc0c00000a"),
        Base::P3 => hex("c686f00c00000a"),
    };
    p.check(site, &call_bytes(site, sprintf))?;
    p.patch(default, &def_bytes, &cat(&[&def_bytes[..6], &[0x14]]))?;
    p.write(table, vec![11, 12, 9, 10]);
    p.write(site, call_bytes(site, knots_sprintf as *const () as usize as u32));
    SPRINTF.store(sprintf, Ordering::Relaxed);
    Ok(())
}

static SPRINTF: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn knots_sprintf(buf: u32, fmt: *const u8, v: u32) -> i32 {
    let f: Sprintf = core::mem::transmute(SPRINTF.load(Ordering::Relaxed) as usize);
    if v & 1 != 0 {
        f(buf, b"%i.5\0".as_ptr(), v >> 1)
    } else {
        f(buf, fmt, v >> 1)
    }
}

/// Campaign start keeps the speed index of the settings but never sends message 0A0h, so the game runs with the tick
/// stored in the campaign savegame. `mov eax,[66CAF0h]; mov edx,[ecx+15Ch]; mov [eax+4],edx` (ecx = [66C50Ch]) ->
/// `push dword [ecx+15Ch]; call 4584F0` (speed setter, thiscall: writes the index and sends 0A0h). Patrician II only
/// (Patrician III changes the speed with message 0C9h).
pub fn campaign_speed(p: &mut Plan, _: Base) -> Result<(), String> {
    p.check(0x497ea8, &hex("8b0d0cc56600"))?;
    let new = cat(&[&hex("ffb15c010000"), &rel5(0xe8, 0x497eae + 6, 0x4584f0), &hex("909090")]);
    p.patch(0x497eae, &hex("a1f0ca66008b915c010000895004"), &new)
}

/// Ship panel: current speed in tenths of a knot. Field `[ship+30h]` (i32) is the speed in 1/16 knot; the game printed
/// v >> 4 with "%u". The sailing code stores (raw << 6) / 115 + 4 (P2 4F0EDC, 4E8FAE, 4E04AB; P3 516F5E, 50C741,
/// 502525): the quarter knot is there for that cut, so it is taken off (not below 0) in the states +134h moved by that
/// code (`PATH_P2`, `PATH_P3`). The harbour value (raw >> 1) has no addition. The hook prints t = (v*10 + 15) / 16
/// (rounded up: a snaikka at full speed would show 5.4 instead of 5.5) as "%u" when t % 10 = 0 (harbour "0"), else
/// "%u.%u". Full speed of the 4 ship types in both games: 5.5 / 6.0 / 4.5 / 5.0. The original pushed 3 sprintf
/// arguments (cleaned up later with other values): the hook site keeps that stack with 3 dummy pushes.
pub fn ship_speed(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, sprintf, fu, path) = match base {
        Base::P2 => (0x481224, 0x5f85f0, 0x65a630, PATH_P2),
        Base::P3 => (0x491db2, 0x64df80, 0x6ba468, PATH_P3),
    };
    // mov ecx,[eax+30h]; sar ecx,4; push ecx; push "%u"; push edx; call sprintf
    let expect = cat(&[&hex("8b4830c1f9045168"), &le(fu), &hex("52"), &call_bytes(site + 13, sprintf)]);
    p.check(fu, &hex("257500"))?;
    p.mid(site, 18, &expect, &[], &hex("6a006a006a00"), ship_speed_hook, 0)?;
    SHIP.set((sprintf, fu, path));
    Ok(())
}

/// Ship states (+134h) with a path speed: 0Dh sea, 0Eh sea (old saves), 10h pirate.
const PATH_P2: &[u16] = &[0x0d, 0x0e, 0x10];
/// Patrician III numbers: 0Fh sea (ship 506C90, convoy 50789B), 12h pirate (507B52), 16h convoy (50789B).
const PATH_P3: &[u16] = &[0x0f, 0x12, 0x16];

static SHIP: Cell<(u32, u32, &[u16])> = Cell::new();

/// eax = ship, edx = buffer.
unsafe extern "C" fn ship_speed_hook(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (sprintf, fu, path) = *SHIP.get();
    let f: Sprintf = core::mem::transmute(sprintf as usize);
    let mut v = rd32(c.eax + 0x30) as i32;
    if path.contains(&pcore::mem::rd16(c.eax + 0x134)) {
        v = v.wrapping_sub(4).max(0);
    }
    let t = (v.wrapping_mul(10).wrapping_add(15) >> 4) as u32;
    let (int, frac) = (t / 10, t % 10);
    let fmt = if frac == 0 { fu as *const u8 } else { b"%u.%u\0".as_ptr() };
    c.eax = f(c.edx, fmt, int, frac) as u32;
}

// ---- fixes ported from the exe port (crates/exe BUG: comments) ----

/// Addresses of [`convoy_speed`].
struct Convoy {
    /// Address of the ship array pointer.
    ships: u32,
    /// Ship size, address of the ship count (u16).
    size: u32,
    count: u32,
    /// Ship state (+134h) set by the branch of the other owners.
    pirate: u16,
    /// The group is in esi (P3), not ebx (P2).
    esi: bool,
}

static CONVOY: Cell<Convoy> = Cell::new();

/// Convoy of a merchant after a battle (P2 4E8990, P3 50BFD0): the group speed (+0Ch) was copied as it is to the ships
/// (+30h; P2 4E8DA8, P3 50C50C), about 1.8 times the path speed until the next route point, and not 0 for a convoy
/// without a path (+24h of the leader), which the map then takes for a sailing one. Now as the convoy code does (P2
/// 4E048F, P3 502509): (raw << 6) / 115 + 4, or 0 without a path.
///
/// Mid hook P2 4E8DBC / P3 50C538 (7): after the ship loop and the choice of a new leader (P2 4DFA00 in the loop, P3
/// 5017F0 at 50C52F). The other owners' branch comes here too (P2 4E8CB9, 4E8CC6; P3 50C3B9, 50C3C6): it does not
/// touch the speed. It sets the ship state (+134h) to pirate (P2 4E8C69 10h, P3 50C364 12h), the merchants' branch to
/// sea (P2 4E8D94 0Dh) or the group state (P3 50C4FA 0Fh / 16h), so the hook passes over the pirate ships. The owner
/// is no safe test: the choice of a leader can change it (P2 4DFD98, P3 501B9A).
pub fn convoy_speed(p: &mut Plan, base: Base) -> Result<(), String> {
    const NEXT_P2: &[u8] = &[0x66, 0x8b, 0x8f, 0xda, 0x00, 0x00, 0x00]; // mov cx,[edi+0DAh]
    const NEXT_P3: &[u8] = &[0x66, 0x8b, 0x95, 0xec, 0x00, 0x00, 0x00]; // mov dx,[ebp+0ECh]
    let (site, next, copy, copy_bytes, c) = match base {
        Base::P2 => (
            0x4e8dbc,
            NEXT_P2,
            0x4e8da2,
            "8b430c8d6e06894630",
            Convoy { ships: 0x677b8c, size: 0x17c, count: 0x677c6a, pirate: 0x10, esi: false },
        ),
        Base::P3 => (
            0x50c538,
            NEXT_P3,
            0x50c506,
            "8b4b0c8d7e06894e30",
            Convoy { ships: 0x6dd7a4, size: 0x180, count: 0x6dd894, pirate: 0x12, esi: true },
        ),
    };
    p.check(copy, &hex(copy_bytes))?;
    p.mid(site, next.len(), next, &[Ins::Bytes(next)], &[], convoy_speed_hook, 0)?;
    CONVOY.set(c);
    Ok(())
}

unsafe extern "C" fn convoy_speed_hook(ctx: *mut Ctx, _: u32) {
    use pcore::mem::rd16;
    let (c, k) = (&*ctx, CONVOY.get());
    let group = if k.esi { c.esi } else { c.ebx };
    let count = rd16(k.count) as u32;
    let ship = |i: u32| rd32(k.ships).wrapping_add(i.wrapping_mul(k.size));
    let lead = rd16(group + 0x10) as u32;
    let v = if lead < count && rd32(ship(lead) + 0x24) != 0 { (rd32(group + 0x0c) << 6) / 115 + 4 } else { 0 };
    let mut i = rd16(group + 0x0a) as u32;
    // at most `count` steps: a damaged (closed) chain cannot hang the game
    for _ in 0..count {
        if i >= count {
            return;
        }
        if rd16(ship(i) + 0x134) != k.pirate {
            wr32(ship(i) + 0x30, v);
        }
        i = rd16(ship(i) + 0x06) as u32;
    }
}

/// Kind 2Ch event 4C8DA0 (P2): the yearly rate `42D56000h / (7 * sum of town +2C0)` at 4C8E97 faults (#DE) when the
/// sum is 0. Mid hook 4C8E95 (`xor edx,edx; div ecx; add eax,1`): divisor 0 -> quotient 0, so the rate +0C = 1.
pub fn ev_kind2c_div(p: &mut Plan, _: Base) -> Result<(), String> {
    p.mid(0x4c8e95, 7, &hex("33d2f7f183c001"), &[], &[], ev_kind2c_div_a, 0)
}

unsafe extern "C" fn ev_kind2c_div_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (q, r) = if c.ecx == 0 { (0, 0) } else { (c.eax / c.ecx, c.eax % c.ecx) };
    c.eax = q.wrapping_add(1);
    c.edx = r;
}

/// Kind 2Ch event 4C8DA0 (P2): the town score `(count of full warehouses << 10) / office count [ebp-13Ch]` at
/// 4C9658 faults (#DE) for a town without offices. Mid hook 4C9656 (`xor edx,edx; div [ebp-13Ch]`): count 0 ->
/// score 0.
pub fn ev_kind2c_office_div(p: &mut Plan, _: Base) -> Result<(), String> {
    p.mid(0x4c9656, 8, &hex("33d2f7b5c4feffff"), &[], &[], ev_kind2c_office_a, 0)
}

unsafe extern "C" fn ev_kind2c_office_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let n = rd32(c.ebp.wrapping_sub(0x13c));
    let (q, r) = if n == 0 { (0, 0) } else { (c.eax / n, c.eax % n) };
    c.eax = q;
    c.edx = r;
}

/// Kind 20h council election start (P2 4C68C0, P3 4DBBD0): the seat shares `share * rest / sum` (P2 4C6B06 `idiv
/// ebx`, P3 4DBEA3 `idiv ebp`) fault (#DE) when the candidate weights sum to 0. Mid hook over `imul; cdq; idiv`
/// (P2 4C6B00, multiplier [esp+1Ch]; P3 4DBE9F, multiplier edi): sum 0 -> share 0.
pub fn ev_kind20_div(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4c6b00, 8, &hex("0faf44241c99f7fb"), &[], &[], ev_kind20_div_a, 0),
        Base::P3 => p.mid(0x4dbe9f, 6, &hex("0fafc799f7fd"), &[], &[], ev_kind20_div_a, 1),
    }
}

unsafe extern "C" fn ev_kind20_div_a(ctx: *mut Ctx, p3: u32) {
    let c = &mut *ctx;
    let (mul, sum) = if p3 == 0 { (*c.stack(0x1c), c.ebx) } else { (c.edi, c.ebp) };
    let v = (c.eax as i32).wrapping_mul(mul as i32);
    let sum = sum as i32;
    let (q, r) = if sum == 0 { (0, 0) } else { (v.wrapping_div(sum), v.wrapping_rem(sum)) };
    c.eax = q as u32;
    c.edx = r as u32;
}

/// Kind 21h guild election start 4C6DC0 (P2): votes c = 38 - seats - weight are clamped to >= 10 with an unsigned
/// `jae` (4C6F28), so a negative c (weight above the free seats) wraps and the vote bytes +0C / +0D are garbage.
/// `jae` -> `jge`: signed clamp to 10. (P3 4DC1F0 clamps correctly: weight + seats >= 1Ch -> 10.)
pub fn ev_kind21_clamp(p: &mut Plan, _: Base) -> Result<(), String> {
    p.patch(0x4c6f25, &hex("83f90a7305"), &hex("83f90a7d05"))
}

/// Kind 28h object purchase (P2 4C8360, P3 4DDF40): the record search `cmp eax,ebp/edi; jne` jumps back onto the
/// cmp (P2 4C8483, P3 4DE062) when a record's chain object +42 is not the entry k: endless loop, game freeze. The jne
/// target -> the original "chain start out of range" path (P2 4C8460, P3 4DE041): next record; none matches ->
/// return 0.
pub fn ev_kind28_loop(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4c8481, &hex("3bc575fc"), &hex("3bc575db")),
        Base::P3 => p.patch(0x4de060, &hex("3bc775fc"), &hex("3bc775dd")),
    }
}

struct K27 {
    /// Site (`mov esi,[esp+10h]`) and overwritten length.
    site: u32,
    len: u32,
    /// Original "next record" test (`test ebx,ebx; jne loop`).
    next: u32,
    /// Ship size, address of the ship count (u16).
    size: u32,
    count: u32,
    /// Person array pointer, person size, offset of the "retiring" flag.
    persons: u32,
    person_size: u32,
    retiring: u32,
    /// Original "return 0" exit.
    ret0: u32,
}

static K27_SITE: Cell<K27> = Cell::new();

/// EXTRA. Kind 27h, a captain retires (P2 4C8020, P3 4DDC00): when the ship of the event no longer has the captain k,
/// the merchants' ships are searched, but `cmp ecx,ebp; jne` jumps back onto the cmp (P2 4C80D3, P3 4DDCB2) when the
/// first ship of a record (+0Eh) has another captain: endless loop, game freeze. The block reuses the counter esi for
/// the ship array, so it is replaced as a whole.
///
/// - A, mid hook P2 4C80BE (23) / P3 4DDC9F (21), eax = first ship of the record, ebp = k, [esp+10h] = ship array:
///   walk the owner chain (ship +04h, as the creator of the event does: P2 4C7B44, P3 4DD19B) for the ship with +42h
///   = k. Found: eax = that ship, resume at the fall-through (event +08 = eax; esi, ebx, ecx, edx are reloaded from
///   there on). Else the next record (P2 4C80B8, P3 4DDC99; counter esi kept); none matches -> return 0.
/// - B, mid hook P2 4C8050 (9) / P3 4DDC2D (6), after the range check of k: both creators set the flag "retiring" of
///   the person (P2 +12h, P3 +0Eh), a new person clears it. Flag 0 = the captain is gone and his index was given to a
///   new person: return 0, otherwise the new captain would be released.
pub fn ev_kind27_loop(p: &mut Plan, base: Base) -> Result<(), String> {
    const COUNT_P2: &[u8] = &[0x33, 0xc9, 0x66, 0x8b, 0x0d, 0x6a, 0x7c, 0x67, 0x00]; // xor ecx,ecx; mov cx,[677C6A]
    const COUNT_P3: &[u8] = &[0x8b, 0x0d, 0x94, 0xd8, 0x6d, 0x00]; // mov ecx,[6DD894]
    let (k, bytes, flag_site, count) = match base {
        Base::P2 => (
            K27 {
                site: 0x4c80be,
                len: 23,
                next: 0x4c80b8,
                size: 0x17c,
                count: 0x677c6a,
                persons: 0x677b88,
                person_size: 0x14,
                retiring: 0x12,
                ret0: 0x4c8253,
            },
            hex("8b7424108d1440c1e2052bd033c9668b4c96423bcd75fc"),
            0x4c8050,
            COUNT_P2,
        ),
        Base::P3 => (
            K27 {
                site: 0x4ddc9f,
                len: 21,
                next: 0x4ddc99,
                size: 0x180,
                count: 0x6dd894,
                persons: 0x6dd7a0,
                person_size: 0x10,
                retiring: 0x0e,
                ret0: 0x4dde2d,
            },
            hex("8b7424108d1440c1e20733c9668b4c32423bcd75fc"),
            0x4ddc2d,
            COUNT_P3,
        ),
    };
    p.check(k.ret0, &hex("5f5e5d33c05b59c3"))?;
    p.mid(k.site, k.len as usize, &bytes, &[], &[], ev_kind27_a, 0)?;
    p.mid(flag_site, count.len(), count, &[Ins::Bytes(count)], &[], ev_kind27_b, 0)?;
    K27_SITE.set(k);
    Ok(())
}

unsafe extern "C" fn ev_kind27_a(ctx: *mut Ctx, _: u32) {
    let (c, k) = (&mut *ctx, K27_SITE.get());
    let ships = *c.stack(0x10);
    let count = pcore::mem::rd16(k.count) as u32;
    let mut i = c.eax;
    c.resume = k.next;
    // at most `count` steps: a damaged (closed) chain cannot hang the game
    for _ in 0..count {
        if i >= count {
            return;
        }
        let ship = ships.wrapping_add(i.wrapping_mul(k.size));
        if pcore::mem::rd16(ship + 0x42) as u32 == c.ebp {
            c.eax = i;
            c.resume = k.site + k.len;
            return;
        }
        i = pcore::mem::rd16(ship + 0x04) as u32;
    }
}

/// ebp = k, below the person count.
unsafe extern "C" fn ev_kind27_b(ctx: *mut Ctx, _: u32) {
    let (c, k) = (&mut *ctx, K27_SITE.get());
    if rd8(rd32(k.persons) + c.ebp * k.person_size + k.retiring) == 0 {
        c.resume = k.ret0;
    }
}

static BULK: AtomicBool = AtomicBool::new(false);

/// Kind 1Eh partner goods transfer (P2 4C9E5A, P3 4DFD44 case 4): the bulk flag edx (`setge dl`, P2 4C9F4F, P3
/// 4E0243) is overwritten for every one of the 24 goods, so only good 23 decides letter 43h. Mid hook on `setge
/// dl; add [..],reg` (add replayed): flag = OR over the goods (reset at good ebp = 0).
pub fn ev_kind1e_bulk(p: &mut Plan, base: Base) -> Result<(), String> {
    const ADD_P2: &[u8] = &[0x01, 0x34, 0x08];
    const ADD_P3: &[u8] = &[0x01, 0x3c, 0x01];
    let (site, add) = match base {
        Base::P2 => (0x4c9f4f, ADD_P2),
        Base::P3 => (0x4e0243, ADD_P3),
    };
    p.mid(site, 6, &cat(&[&hex("0f9dc2"), add]), &[Ins::Bytes(add)], &[], ev_kind1e_bulk_a, 0)
}

unsafe extern "C" fn ev_kind1e_bulk_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let ge = (c.eflags >> 7) & 1 == (c.eflags >> 11) & 1;
    let any = ge || (c.ebp != 0 && BULK.load(Ordering::Relaxed));
    BULK.store(any, Ordering::Relaxed);
    c.edx = (c.edx & !0xff) | any as u32;
}

struct K1e {
    /// Node register is esi (P3) instead of edi (P2).
    node_esi: bool,
    /// Stack slot of the record index at the site.
    slot: u32,
}

static K1E_REC: Cell<K1e> = Cell::new();

/// Kind 1Eh case 2 (P2 4C9E5A, P3 4DFD44): on a ship found near the merchant town the node +16 receives the object
/// index (P2 4CA186 `mov [edi+16h],dl`, P3 4DFF97 `mov [esi+16h],bl`), but case 3 uses +16 as the record index
/// (letters 41h / 42h, record +00 / +308 += 4000 to the wrong or no merchant). Mid hook over `mov byte [node+10h],3;
/// mov [node+16h],reg8` (P2 4CA182, P3 4DFF93): +10 = 3, +16 = record index from the search loop slot (P2
/// [esp+14h], P3 [esp+18h]).
pub fn ev_kind1e_record(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, bytes, k) = match base {
        Base::P2 => (0x4ca182, hex("c6471003885716"), K1e { node_esi: false, slot: 0x14 }),
        Base::P3 => (0x4dff93, hex("c6461003885e16"), K1e { node_esi: true, slot: 0x18 }),
    };
    p.mid(site, 7, &bytes, &[], &[], ev_kind1e_record_a, 0)?;
    K1E_REC.set(k);
    Ok(())
}

unsafe extern "C" fn ev_kind1e_record_a(ctx: *mut Ctx, _: u32) {
    let (c, k) = (&mut *ctx, K1E_REC.get());
    let nd = if k.node_esi { c.esi } else { c.edi };
    wr8(nd + 0x10, 3);
    wr8(nd + 0x16, *c.stack(k.slot) as u8);
}

/// Event kind 0Eh contest (P2 4CCF5A / P3 4E4A44): a period index above the table (P2 > 0Eh, P3 > 12h and the unused
/// P3 slots 0Eh / 0Fh) loaded the period from an uninitialised stack slot (`mov edi,[esp+10h]`, P2 4CD04F / P3
/// 4E4B50). Patched to `xor edi,edi`: period 0; the flag that forces the "before deadline" branch is still set.
pub fn ev_e_period(p: &mut Plan, base: Base) -> Result<(), String> {
    let va = match base {
        Base::P2 => 0x4cd04f,
        Base::P3 => 0x4e4b50,
    };
    p.check(va + 4, &hex("c644241401"))?;
    p.patch(va, &hex("8b7c2410"), &hex("33ff9090"))
}

/// Event kind 0Eh contest type 3 (P2 4CD610 / P3 4E5178): no queue node of kind 20h -> `xor eax,eax; mov eax,[eax]`
/// (null read). The 12-byte block is rewritten: found: eax = [node] directly; not found: eax = [ebp] - 1, so the
/// following `inc eax; mov [ebp],eax` keeps the due time (then the original flag / deadline clamp).
pub fn ev_e_home_node(p: &mut Plan, base: Base) -> Result<(), String> {
    let (va, old, new) = match base {
        Base::P2 => (0x4cd610, hex("8d14408d04d6eb0233c08b00"), hex("8d14408b04d6eb048b450048")),
        Base::P3 => (0x4e5178, hex("8d04408d04c6eb0233c08b00"), hex("8d04408b04c6eb048b450048")),
    };
    p.check(va + 12, &hex("8a4c241440"))?;
    p.patch(va, &old, &new)
}

/// Event kind 0Eh contest type 5 (P2 4CD854 / P3 4E53C9): the town of the message came from eax = the LAST record
/// checked (no merchant: `mov eax,[esp+34h]` = index byte + garbage = wild pointer). Hook at the join: eax = record
/// of the winner index byte [esp+34h] (game record function, 0 when no candidate), ecx = [now], edx = 0.
pub fn ev_e_best_town(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, expect, rec, holder, now) = match base {
        Base::P2 => (0x4cd854, hex("8b0de4356800"), 0x505260, 0x6835d0, 0x6835e4),
        Base::P3 => (0x4e53c9, hex("33d28b0db4e46d00"), 0x5303c0, 0x6de4a0, 0x6de4b4),
    };
    p.check(rec, &hex("8b442404"))?;
    p.mid(site, expect.len(), &expect, &[], &[], ev_e_best_town_a, 0)?;
    EV_E5.set((rec, holder, now));
    Ok(())
}

static EV_E5: Cell<(u32, u32, u32)> = Cell::new();

unsafe extern "C" fn ev_e_best_town_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (rec, holder, now) = *EV_E5.get();
    let f: extern "thiscall" fn(u32, u32) -> u32 = core::mem::transmute(rec as usize);
    c.eax = f(holder, rd8(c.sp() + 0x34) as u32);
    c.ecx = rd32(now);
    c.edx = 0;
}

/// Event kind 05h letter 4Ah (P2 4CE06C / P3 4E5EC3): record byte +0Ah of the node was used as a merchant index
/// without the `< count` check the other two paths of the handler do (out of the record table). Hook over
/// `xor r,r; mov ecx,holder; mov rl,[esi+0Ah]`: index = +0Ah, >= count ([holder+0Ah]) -> +09h, as those paths.
pub fn ev_5_rec_bound(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, expect, holder, edx) = match base {
        Base::P2 => (0x4ce06c, hex("33c0b9d03568008a460a50"), 0x6835d0, false),
        Base::P3 => (0x4e5ec3, hex("33d2b9a0e46d008a560a52"), 0x6de4a0, true),
    };
    p.mid(site, 10, &expect, &[], &[], ev_5_rec_bound_a, 0)?;
    EV_5.set((holder, edx));
    Ok(())
}

static EV_5: Cell<(u32, bool)> = Cell::new();

unsafe extern "C" fn ev_5_rec_bound_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (holder, edx) = *EV_5.get();
    let mut j = rd8(c.esi + 0x0a) as u32;
    if j >= pcore::mem::rd16(holder + 0x0a) as u32 {
        j = rd8(c.esi + 0x09) as u32;
    }
    c.ecx = holder;
    if edx {
        c.edx = j;
    } else {
        c.eax = j;
    }
}

/// Event kind 18h (P2 4D027C / P3 4E8886): the quarter table (P2 622BCC / P3 672D78, 6-byte entries, days 0 / 90 /
/// 181 / 273 / 365) was scanned without a bound for the first quarter >= due. Hook over `add ebp,edx; shl ebp,8;
/// cmp ebp,edi; jb loop`: loops only while the 5 entries are not exhausted; ZF set for the following `jne`.
pub fn ev_18_quarter_bound(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, table) = match base {
        Base::P2 => (0x4d027c, 0x622bcc),
        Base::P3 => (0x4e8886, 0x672d78),
    };
    p.check(table, &hex("00001f003b005a0078009700b500d400f300110130014e016d01"))?;
    p.mid(site, 9, &hex("03eac1e5083bef72ef"), &[], &[], ev_18_quarter_bound_a, 0)?;
    EV_18.set((site - 8, table + 0x1e));
    Ok(())
}

static EV_18: Cell<(u32, u32)> = Cell::new();

unsafe extern "C" fn ev_18_quarter_bound_a(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (top, end) = *EV_18.get();
    c.ebp = c.ebp.wrapping_add(c.edx) << 8;
    if c.ebp < c.edi && c.ecx < end {
        c.resume = top;
    } else {
        c.set_zf(c.ebp == c.edi);
    }
}

/// Queued letter display (P2 4C38F0 / P3 4D7D50): when the CString array allocation failed (ebx = 0), every text was
/// still stored through the null array (`CString::operator=` on [ebx + n*4], P2 4C3B00 / P3 4D7F60). Hook: ebx = 0
/// skips the store and the count (no texts shown, no delete); else the 3 instructions + the call are replayed.
pub fn letters_replay_null(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, set) = match base {
        Base::P2 => (0x4c3b00, 0x5fa878),
        Base::P3 => (0x4d7f60, 0x64f340),
    };
    const HEAD: &[u8] = &[0x8d, 0x54, 0x24, 0x28, 0x45, 0x52];
    let expect = cat(&[HEAD, &call_bytes(site + 6, set)]);
    p.mid(site, 11, &expect, &[Ins::Bytes(HEAD), Ins::Call(set)], &[], letters_replay_null_a, site + 11)
}

unsafe extern "C" fn letters_replay_null_a(ctx: *mut Ctx, after: u32) {
    let c = &mut *ctx;
    if c.ebx == 0 {
        c.resume = after;
    }
}

/// Route stop delete (P2 4C1350 / P3 4D4E80): the stop is retowned with the next field of the free-list end f
/// (`mov cx,[ecx+f*220]`, past the entries) instead of the next stop of i that the preceding `cmp [ebx+ecx],dx`
/// checked. Same-length patch (P2 4C13A0 / P3 4D4ED0): `mov cx,[ebx+ecx]` + 9 nops.
pub fn route_del_next(p: &mut Plan, base: Base) -> Result<(), String> {
    let va = match base {
        Base::P2 => 0x4c13a0,
        Base::P3 => 0x4d4ed0,
    };
    p.check(va - 6, &hex("6639140b7327"))?;
    p.patch(va, &hex("8d14808d04508d0480668b0c81"), &hex("668b0c0b909090909090909090"))
}

/// Credits fade (P2 40D7E0 / P3 40E3B0): alpha = v * 255 / d with d = entry fade-in +2Ch / fade-out +34h; d = 0
/// raised #DE. Hook over `sub eax,ecx; cdq; idiv [esi+off]` (P2 40D81B / 40D8D3, P3 40E3EB / 40E4A3): d = 0 or
/// MIN / -1 -> eax = edx = 0.
pub fn credits_fade_div(p: &mut Plan, base: Base) -> Result<(), String> {
    let sites: [(u32, u32); 2] = match base {
        Base::P2 => [(0x40d81b, 0x2c), (0x40d8d3, 0x34)],
        Base::P3 => [(0x40e3eb, 0x2c), (0x40e4a3, 0x34)],
    };
    for (site, off) in sites {
        p.mid(site, 6, &cat(&[&hex("2bc199f77e"), &[off as u8]]), &[], &[], credits_fade_div_a, off)?;
    }
    Ok(())
}

unsafe extern "C" fn credits_fade_div_a(ctx: *mut Ctx, off: u32) {
    let c = &mut *ctx;
    let n = c.eax.wrapping_sub(c.ecx) as i32;
    let d = rd32(c.esi + off) as i32;
    c.eax = n.checked_div(d).unwrap_or(0) as u32;
    c.edx = n.checked_rem(d).unwrap_or(0) as u32;
}

/// Mouse clip rectangle (P2 4A9720 / P3 4BD4E0): y + h > screen height stored height - y into w (edx) and kept h,
/// so the bottom passed the screen and the right edge took the vertical size. `mov edx,edi` -> `mov esi,edi`
/// (P2 4A977E / P3 4BD53E).
pub fn mouse_clip_h(p: &mut Plan, base: Base) -> Result<(), String> {
    let va = match base {
        Base::P2 => 0x4a977e,
        Base::P3 => 0x4bd53e,
    };
    p.check(va - 2, &hex("2bf9"))?;
    p.patch(va, &hex("8bd7"), &hex("8bf7"))
}

/// Signed `idiv` of the script VM without faults: (quotient, remainder) wrapping (MIN / -1 = MIN, 0); divisor 0 =
/// None.
fn vm_idiv(a: u32, d: u32) -> Option<(u32, u32)> {
    let (a, d) = (a as i32, d as i32);
    if d == 0 {
        None
    } else {
        Some((a.wrapping_div(d) as u32, a.wrapping_rem(d) as u32))
    }
}

/// Script VM (event kind 1Bh, P2 4D141A / P3 4ECF64) op 04h: k = seed % n with n = free records (u8 as i8);
/// n = 0 divides by zero. P2 4D2AA8 (`mov eax,[677F98h]; movsx edi,bl; cdq; idiv edi`) / P3 4EEBD7
/// (`mov eax,[edx+eax*8+2D4h]; cdq; idiv ecx`): emulated, divisor 0 -> k = 0 (no record matches: R1 = count).
pub fn ev_vm_op04_div(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4d2aa8, 11, &hex("a1987f67000fbefb99f7ff"), &[], &[], vm_op04_p2, 0),
        Base::P3 => p.mid(0x4eebd7, 10, &hex("8b84c2d402000099f7f9"), &[], &[], vm_op04_p3, 0),
    }
}

unsafe extern "C" fn vm_op04_p2(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    c.edi = c.ebx as u8 as i8 as i32 as u32;
    let (q, r) = vm_idiv(rd32(0x677f98), c.edi).unwrap_or((0, 0));
    c.eax = q;
    c.edx = r;
}

unsafe extern "C" fn vm_op04_p3(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let a = rd32(c.edx.wrapping_add(c.eax.wrapping_mul(8)).wrapping_add(0x2d4));
    let (q, r) = vm_idiv(a, c.ecx).unwrap_or((0, 0));
    c.eax = q;
    c.edx = r;
}

/// Script VM op 08h: with options +0C > 1 and no candidate record the selection byte (P2 [esp+74h], P3 [esp+64h])
/// is never written (R1 = stack garbage). Hook `mov edi,80000000h` (P2 4D2BD8 / P3 4EED8A): also preset the byte
/// to the player (P2 684620 / P3 6DFC14).
pub fn ev_vm_op08_sel(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, slot, player) = match base {
        Base::P2 => (0x4d2bd8, 0x74, 0x684620),
        Base::P3 => (0x4eed8a, 0x64, 0x6dfc14),
    };
    p.mid(site, 5, &hex("bf00000080"), &[], &[], vm_op08, slot)?;
    VM_PLAYER.set(player);
    Ok(())
}

static VM_PLAYER: Cell<u32> = Cell::new();

unsafe extern "C" fn vm_op08(ctx: *mut Ctx, slot: u32) {
    let c = &mut *ctx;
    c.edi = 0x8000_0000;
    wr8(c.sp() + slot, rd8(*VM_PLAYER.get()));
}

/// Script VM op 09h: R2 = sum % R1 faults for R1 = 0. P2 4D2CED (`cdq; idiv [edi+ebx*4]; mov [edi+ecx],edx`) /
/// P3 4EEE9E (`cdq; idiv [ecx+ebx*4]; mov [ecx+edi],edx`): emulated, divisor 0 keeps R2 (the sum).
pub fn ev_vm_op09_div(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4d2ced, 7, &hex("99f73c9f89140f"), &[], &[], vm_op09, 0),
        Base::P3 => p.mid(0x4eee9e, 7, &hex("99f73c99891439"), &[], &[], vm_op09, 1),
    }
}

unsafe extern "C" fn vm_op09(ctx: *mut Ctx, p3: u32) {
    let c = &mut *ctx;
    // P2: registers edi, slot offset ecx; P3: registers ecx, slot offset edi
    let (regs, off) = if p3 == 0 { (c.edi, c.ecx) } else { (c.ecx, c.edi) };
    if let Some((q, r)) = vm_idiv(c.eax, rd32(regs.wrapping_add(c.ebx.wrapping_mul(4)))) {
        c.eax = q;
        c.edx = r;
        wr32(regs.wrapping_add(off), r);
    }
}

/// Script VM op 0Eh: R3 = R1 / R2 faults for R2 = 0 and MIN / -1. P2 4D2DEE (`mov eax,[edi+eax*4]; cdq;
/// idiv [edi+ebx*4]`) / P3 4EEF46 (`mov ebx,edx; cdq; idiv [ecx+ebx*4]`): emulated, divisor 0 -> 0, MIN / -1 ->
/// MIN.
pub fn ev_vm_op0e_div(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4d2dee, 7, &hex("8b048799f73c9f"), &[], &[], vm_op0e, 0),
        Base::P3 => p.mid(0x4eef46, 6, &hex("8bda99f73c99"), &[], &[], vm_op0e, 1),
    }
}

unsafe extern "C" fn vm_op0e(ctx: *mut Ctx, p3: u32) {
    let c = &mut *ctx;
    let regs = if p3 == 0 {
        c.eax = rd32(c.edi.wrapping_add(c.eax.wrapping_mul(4)));
        c.edi
    } else {
        c.ebx = c.edx;
        c.ecx
    };
    let (q, r) = vm_idiv(c.eax, rd32(regs.wrapping_add(c.ebx.wrapping_mul(4)))).unwrap_or((0, 0));
    c.eax = q;
    c.edx = r;
}

/// Script VM op 16h: R2 = event node(R1) +08; event_node accepts i = capacity (reads one node past) and returns 0
/// above it ([0+8] faults). P2 (inlined) 4D3173 `jbe; xor eax,eax; jmp 4D3185` -> `jb; xor edx,edx; jmp 4D318B`
/// (R2 = 0). P3 4EF2C6 `push eax; call 4D8DB0` (shared callee kept): emulated, i < [6DD73Ch+0Ch] -> node, else
/// R2 = 0 and continue at 4EF2DA.
pub fn ev_vm_op16_range(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4d3173, &hex("7604 33c0 eb0c"), &hex("7204 33d2 eb12")),
        Base::P3 => p.mid(0x4ef2c6, 6, &hex("50e8e49afeff"), &[], &[], vm_op16_p3, 0x4ef2da),
    }
}

unsafe extern "C" fn vm_op16_p3(ctx: *mut Ctx, skip: u32) {
    let c = &mut *ctx;
    let queue = c.ecx;
    if c.eax < pcore::mem::rd16(queue + 0x0c) as u32 {
        c.ecx = rd32(queue);
        c.eax = c.ecx.wrapping_add(c.eax.wrapping_mul(0x18));
    } else {
        // R(p2) = 0: ebx = registers, edi = op bytes
        wr32(c.ebx.wrapping_add(rd8(c.edi + 2) as u32 * 4), 0);
        c.resume = skip;
    }
}

/// Script VM op 1Eh: R1 < ship count compared signed (negative R1 reads before the ship array). P2 4D336E
/// `jge` -> `jae`, P3 4EF43F `jge` (near) -> `jae`.
pub fn ev_vm_op1e_sign(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4d336e, &hex("7d26"), &hex("7326")),
        Base::P3 => p.patch(0x4ef43f, &hex("0f8d4e380000"), &hex("0f834e380000")),
    }
}

/// Script VM op 25h: R1 < record count compared signed (negative R1 reads before the record array). P2 4D3649
/// `jl` -> `jb`, P3 4EF73B `jl` -> `jb`.
pub fn ev_vm_op25_sign(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4d3649, &hex("7c14"), &hex("7214")),
        Base::P3 => p.patch(0x4ef73b, &hex("7c15"), &hex("7215")),
    }
}

/// Script VM op 36h (P2 only; P3 4F0A6F checks the end): the step loop follows ship +04 links without checking
/// the end of the chain (reads past the ship array). Hook the loop head 4D4392 (`xor edi,edi; mov di,[eax+4]`):
/// next >= [677C6Ah] -> R2 = -1 (continue at 4D43D6, store edi).
pub fn ev_vm_op36_end(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4d4392, 6, &hex("33ff668b7804"), &[], &[], vm_op36, 0x4d43d6),
        Base::P3 => Err("P2 only".into()),
    }
}

unsafe extern "C" fn vm_op36(ctx: *mut Ctx, store: u32) {
    let c = &mut *ctx;
    c.edi = pcore::mem::rd16(c.eax + 4) as u32;
    if c.edi >= pcore::mem::rd16(0x677c6a) as u32 {
        c.edi = u32::MAX;
        c.resume = store;
    }
}

/// Script VM letter op F7h, text spec `%k` (stars): q = v / 5, r = v % 5 used as u16 loop counts; negative v
/// appends ~64K strings into the 1000h text buffer (heap overflow). Hook the load (P2 4D1BC6 `mov ecx,[ecx+eax*4];
/// mov eax,66666667h`, P3 4ED981 `mov eax,66666667h; mov ecx,[edx+ecx*4]`): v < 0 -> append nothing (continue at
/// the spec's tail jump P2 4D1C66 / P3 4EDA2B, which appends the preset empty string).
pub fn ev_vm_stars_neg(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.mid(0x4d1bc6, 8, &hex("8b0c81b867666666"), &[], &[], vm_stars_p2, 0x4d1c66),
        Base::P3 => p.mid(0x4ed981, 8, &hex("b8676666668b0c8a"), &[], &[], vm_stars_p3, 0x4eda2b),
    }
}

unsafe extern "C" fn vm_stars_p2(ctx: *mut Ctx, skip: u32) {
    let c = &mut *ctx;
    let v = rd32(c.ecx.wrapping_add(c.eax.wrapping_mul(4)));
    vm_stars(c, v, skip);
}

unsafe extern "C" fn vm_stars_p3(ctx: *mut Ctx, skip: u32) {
    let c = &mut *ctx;
    let v = rd32(c.edx.wrapping_add(c.ecx.wrapping_mul(4)));
    vm_stars(c, v, skip);
}

fn vm_stars(c: &mut Ctx, v: u32, skip: u32) {
    if (v as i32) < 0 {
        c.resume = skip;
    } else {
        c.ecx = v;
        c.eax = 0x6666_6667;
    }
}

/// Script VM letter op F7h, text spec `%s` (ship name, P2 only; P3 4ED5D2 compares the u16 unsigned): v < ship
/// count compared signed (negative v reads before the ship array). P2 4D19F1 `jge` -> `jae` (out of range: text 0).
pub fn ev_vm_ship_sign(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4d19f1, &hex("7d19"), &hex("7319")),
        Base::P3 => Err("P2 only".into()),
    }
}

/// Script VM unknown op (P2 only; P3 4F2D44 unloads the node): ops 39h..E9h use jump table entry 4D4834 = 4D44FC
/// (re-dispatch without ip + 1: the same op forever, game hangs). Entry -> 4D44F8 (`inc word [esi+14h]`: skipped).
pub fn ev_vm_bad_op(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => p.patch(0x4d4834, &le(0x4d44fc), &le(0x4d44f8)),
        Base::P3 => Err("P2 only".into()),
    }
}

// ---- sea navigation map (P2 440000..44FFFF and the P3 counterparts) ----

/// Static copy of hex bytes for `Ins::Bytes` replays.
fn nav_st(h: &str) -> &'static [u8] {
    Box::leak(hex(h).into_boxed_slice())
}

/// Register by x86 number (0 eax, 1 ecx, 2 edx, 3 ebx, 5 ebp, 6 esi, 7 edi).
fn nav_reg(c: &mut Ctx, r: u32) -> &mut u32 {
    match r & 7 {
        0 => &mut c.eax,
        1 => &mut c.ecx,
        2 => &mut c.edx,
        3 => &mut c.ebx,
        5 => &mut c.ebp,
        6 => &mut c.esi,
        _ => &mut c.edi,
    }
}

/// Frame-zero hook at `site` (right after the function's `sub esp,N` / pushes): zero `[esp + off, + len)` (all
/// locals), then replay `code` (position independent) and, if given, `call to` that follows it.
fn nav_zero(p: &mut Plan, site: u32, code: &str, call: Option<u32>, off: u32, len: u32) -> Result<(), String> {
    let b = nav_st(code);
    let mut expect = b.to_vec();
    let mut replay = vec![Ins::Bytes(b)];
    if let Some(to) = call {
        expect.extend_from_slice(&call_bytes(site + b.len() as u32, to));
        replay.push(Ins::Call(to));
    }
    p.mid(site, expect.len(), &expect, &replay, &[], nav_zero_h, off | len << 16)
}

unsafe extern "C" fn nav_zero_h(ctx: *mut Ctx, data: u32) {
    let at = (*ctx).sp() + (data & 0xffff);
    core::ptr::write_bytes(at as *mut u8, 0, (data >> 16) as usize);
}

/// Hull-low test (P2 44DB61 / 44DFEF in 44D920 / 44DCE0, P3 454DF2 / 455401): `shl eax,2; cdq; idiv [edi|esi+14h]`
/// faults when the hull max is 0 (or i32::MIN / -1). Hook emulates the division; on fault: eax = 20 (not low).
pub fn nav_hull_div(p: &mut Plan, base: Base) -> Result<(), String> {
    let (a, b) = match base {
        Base::P2 => (0x44db61, 0x44dfef),
        Base::P3 => (0x454df2, 0x455401),
    };
    p.mid(a, 7, &hex("c1e00299f77f14"), &[], &[], nav_hull_h, 7)?;
    p.mid(b, 7, &hex("c1e00299f77e14"), &[], &[], nav_hull_h, 6)
}

unsafe extern "C" fn nav_hull_h(ctx: *mut Ctx, reg: u32) {
    let c = &mut *ctx;
    let v = (c.eax << 2) as i32;
    let max = rd32((*nav_reg(c, reg)).wrapping_add(0x14)) as i32;
    c.eax = match v.checked_div(max) {
        Some(q) => q as u32,
        None => 20,
    };
}

/// Map mouse handler (P2 442B60, P3 4499D0). Locals zeroed at P2 442B67 / P3 4499D7 (marker / sprite rect read
/// uninitialised when the sprite rect is missing). Kind > 3 at P2 442ED2 / P3 449D78 (`cmp eax,3; ja; jmp [table]`):
/// the ja path used the kind as the sprite object (fault); hook resumes at the no-hit path (P2 443011, P3 449EB7).
pub fn nav_mouse(p: &mut Plan, base: Base) -> Result<(), String> {
    let (zero, init, kind, table, nohit) = match base {
        Base::P2 => (0x442b67, 0x49e5e0, 0x442ed2, 0x443334, 0x443011),
        Base::P3 => (0x4499d7, 0x4b2200, 0x449d78, 0x44a2c4, 0x449eb7),
    };
    nav_zero(p, zero, "8bf1", Some(init), 0x10, 0x5c)?;
    let site = cat(&[&hex("83f8037731ff2485")[..], &le(table)[..]]);
    p.mid(kind, 12, &site, &[], &[], nav_mouse_h, 0)?;
    NAV_MOUSE.set((table, nohit));
    Ok(())
}

static NAV_MOUSE: Cell<(u32, u32)> = Cell::new();

unsafe extern "C" fn nav_mouse_h(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (table, nohit) = *NAV_MOUSE.get();
    c.resume = if c.eax > 3 { nohit } else { rd32(table + c.eax * 4) };
}

/// Route detour 4411F0 (P3 447580): the up / down buffer (`operator new`((v + 1) * 4), v = n + ring var + count -
/// at) is too small when idx < at (writes count - from + at + m + 1 points). Hooks at P2 44181B / 441AF4, P3
/// 447E0D / 447F21: v = max(v, count - at + 2 * at + 16) (bound of the written count, m <= 16), size = v * 4 + 4.
pub fn nav_path_size(p: &mut Plan, base: Base) -> Result<(), String> {
    // data nibbles: sum a, sum b, count - at, at, v out, size out (x86 register numbers)
    let s: [(u32, &str, u32); 2] = match base {
        Base::P2 => [(0x44181b, "03c18d148504000000", 0x20_3210), (0x441af4, "03da8d049d04000000", 0x03_0123)],
        Base::P3 => [(0x447e0d, "03c18d148504000000", 0x20_5210), (0x447f21, "03ea8d04ad04000000", 0x05_0125)],
    };
    for (site, code, data) in s {
        p.mid(site, 9, &hex(code), &[], &[], nav_path_h, data)?;
    }
    Ok(())
}

unsafe extern "C" fn nav_path_h(ctx: *mut Ctx, data: u32) {
    let c = &mut *ctx;
    let r = |k: u32| (data >> (4 * k)) & 0xf;
    let (a, b, rest, at) = (*nav_reg(c, r(0)), *nav_reg(c, r(1)), *nav_reg(c, r(2)), *nav_reg(c, r(3)));
    let sum = a.wrapping_add(b);
    let need = rest.wrapping_add(at.wrapping_mul(2)).wrapping_add(16);
    let v = if (need as i32) > (sum as i32) { need } else { sum };
    *nav_reg(c, r(4)) = v;
    *nav_reg(c, r(5)) = v.wrapping_mul(4).wrapping_add(4);
}

/// Map draw 443BE0 (P3 44AB70): label rect 7 absent -> blit from an uninitialised stack rect. Locals zeroed at P2
/// 443BF8 / P3 44AB88 (SEH frame, [esp, +4Ch)); source = dest kept.
pub fn nav_label_rect(p: &mut Plan, base: Base) -> Result<(), String> {
    let site = match base {
        Base::P2 => 0x443bf8,
        Base::P3 => 0x44ab88,
    };
    nav_zero(p, site, "538b5c2468", None, 0, 0x4c)
}

/// Town markers 444D60 (P3 44BCC0): texture / rect (w / h) read uninitialised. Locals zeroed at P2 444D67 / P3
/// 44BCC7 (texture 0 + 0 x 0 rect: nothing drawn before the first pick).
pub fn nav_town_marks(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x444d67, "6aff8bf1", Some(0x4a7a90), 0x10, 0x24),
        Base::P3 => nav_zero(p, 0x44bcc7, "6aff8bf1", Some(0x4bb870), 0x10, 0x28),
    }
}

/// Town icons 444EE0 (P3 44BFD0): texture / rect read uninitialised. Locals zeroed at P2 444EE7 / P3 44BFD3.
pub fn nav_town_icons(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x444ee7, "6aff8be9", Some(0x4a7a90), 0x10, 0x24),
        Base::P3 => nav_zero(p, 0x44bfd3, "556aff8be9", None, 0, 0x28),
    }
}

/// Route ship sprites 445860 (P3 44CBF0): texture / rect start uninitialised. Locals zeroed at P2 44587C / P3
/// 44CC0C ([esp+10h, +44h)).
pub fn nav_ships_draw(p: &mut Plan, base: Base) -> Result<(), String> {
    let site = match base {
        Base::P2 => 0x44587c,
        Base::P3 => 0x44cc0c,
    };
    nav_zero(p, site, "6a008d442438", None, 0x10, 0x44)
}

/// Map frame 4468A0 (P3 44DCE0): sprite rect, blink / selected frame height ([esp+34h]), event record dword 5 and
/// texture info buffer uninitialised: locals zeroed at P2 4468A7 / P3 44DCE7. Single-ship hover with kind > 3 left
/// the renderer local unset and passed it to 4A7D20: hook at P2 446CE8 / P3 44E0A4, local 0 -> no-hit exit (P2
/// 446E3E, P3 44E204).
pub fn nav_frame(p: &mut Plan, base: Base) -> Result<(), String> {
    let (zero, len, site, code, off, nohit) = match base {
        Base::P2 => (0x4468a7, 0xdc, 0x446ce8, "8b4c24608d442474", 0x60, 0x446e3e),
        Base::P3 => (0x44dce7, 0xb8, 0x44e0a4, "8b4424788d9424b4000000", 0x78, 0x44e204),
    };
    nav_zero(p, zero, "5556578bf1", None, 4, len)?;
    let b = nav_st(code);
    p.mid(site, b.len(), b, &[Ins::Bytes(b)], &[], nav_frame_h, 0)?;
    NAV_FRAME.set((off, nohit));
    Ok(())
}

static NAV_FRAME: Cell<(u32, u32)> = Cell::new();

unsafe extern "C" fn nav_frame_h(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (off, nohit) = *NAV_FRAME.get();
    if *c.stack(off) == 0 {
        c.resume = nohit;
    }
}

/// Ship order 448690 (P3 44FB40): sprite rect uninitialised before the first frame rect: locals zeroed at P2
/// 448696 / P3 44FB46. Kind -2 list with no route ships (n == 0) leaked the `operator new` id copy: hook on `cmp
/// [esp+n],eax; je` (P2 44924F, P3 4506C3) deletes it (P2 ebx / 5FAE39, P3 ebp / 64F7E2) before the je target.
pub fn nav_order(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, code, n) = match base {
        Base::P2 => {
            nav_zero(p, 0x448696, "33c05366a16a7c6700", None, 0, 0xa4)?;
            (0x44924f, "39442440743b", (0x40, 3, 0x5fae39, 0x449290, 0x449255))
        }
        Base::P3 => {
            nav_zero(p, 0x44fb46, "a194d86d00", None, 0, 0xa8)?;
            (0x4506c3, "39442444743b", (0x44, 5, 0x64f7e2, 0x450704, 0x4506c9))
        }
    };
    p.mid(site, 6, &hex(code), &[], &[], nav_order_h, 0)?;
    NAV_ORDER.set(n);
    Ok(())
}

/// (n stack offset, ids register, operator delete, je target, fallthrough)
static NAV_ORDER: Cell<(u32, u32, u32, u32, u32)> = Cell::new();

unsafe extern "C" fn nav_order_h(ctx: *mut Ctx, _: u32) {
    let c = &mut *ctx;
    let (n, reg, del, empty, next) = *NAV_ORDER.get();
    if *c.stack(n) == c.eax {
        let delete: extern "C" fn(u32) = core::mem::transmute(del as usize);
        delete(*nav_reg(c, reg));
        c.resume = empty;
    } else {
        c.resume = next;
    }
}

/// Map ship list 44A290 (P3 4516B0): entry rect (no rect 0) / frame variable start uninitialised. Locals zeroed at
/// P2 44A296 / P3 4516B3.
pub fn nav_ships_list(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x44a296, "66a16a7c6700", None, 4, 0x6c),
        Base::P3 => nav_zero(p, 0x4516b3, "a194d86d00", None, 0, 0x60),
    }
}

/// Seen foreign ships 44C050 (P3 4530B0): texture / rect start uninitialised. Locals zeroed at P2 44C068 / P3
/// 4530C8 (SEH frame).
pub fn nav_seen_draw(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x44c068, "5355568bf133db", None, 0, 0x50),
        Base::P3 => nav_zero(p, 0x4530c8, "5355568bf157", None, 0, 0x54),
    }
}

/// Map icon rects 44CE70 (P3 453EE0): icon rect read uninitialised. Locals zeroed at P2 44CE75 / P3 453EE3.
pub fn nav_icon_rects(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x44ce75, "56576aff8bf1", None, 8, 0x48),
        Base::P3 => nav_zero(p, 0x453ee3, "53565732db", None, 0, 0x50),
    }
}

/// Map icon tooltips 44D280 (P3 454430): tooltip rect read uninitialised. Locals zeroed at P2 44D285 / P3 454433.
pub fn nav_icon_tips(p: &mut Plan, base: Base) -> Result<(), String> {
    match base {
        Base::P2 => nav_zero(p, 0x44d285, "56578bf9c644241300", None, 8, 0x68),
        Base::P3 => nav_zero(p, 0x454433, "a1b0e46d00", None, 0, 0x58),
    }
}

/// Group message 44F7D0 (P3 456F80): kind 5 or past the table (P2 > 9, P3 > 0Ch) sent an uninitialised record via
/// 41A850. The `ja` (P2 44F819, P3 456FC5) and table entry 5 (P2 45042C, P3 457C60) now go to the cleanup after
/// the send (P2 4503E5, P3 457C17): no message.
pub fn nav_groups_msg(p: &mut Plan, base: Base) -> Result<(), String> {
    let (ja, send, done, entry) = match base {
        Base::P2 => (0x44f819, 0x4503c9, 0x4503e5, 0x45042c),
        Base::P3 => (0x456fc5, 0x457bfb, 0x457c17, 0x457c60),
    };
    p.patch(ja, &jcc_bytes(0x87, ja, send), &jcc_bytes(0x87, ja, done))?;
    p.patch(entry, &le(send), &le(done))
}

// ---- fixes ported from the exe port: messages, letters, start, sea map groups ----

/// P2. A convoy joins a pirate hideout (4EF4D0): the captain of each other ship moves to the lead ship, but 4EF5D9
/// loads the index of the next person before 4EF5E9 ends the link, so the link of the next one was ended. A captain
/// normally has none (FFFFh): the store went 65535 records past the start of the person table. Same-length patch of
/// 4EF5D5..4EF5EE (ecx = person table, eax = index * 5, edi = captain field of the ship): `lea edx,[ecx+eax*4]; mov
/// ax,[edx]; mov [edi],ax; mov word [edx],0FFFFh`, nops. P3 has no such code (its join 514B80 moves no captain, 502C00
/// keeps the index).
pub fn captain_link(p: &mut Plan, _: Base) -> Result<(), String> {
    let old = hex("668b0481 668907 25ffff0000 8d1480 a1887b6700 66c70490ffff");
    let mut new = hex("8d1481 668b02 668907 66c702ffff");
    new.resize(old.len(), 0x90);
    p.patch(0x4ef5d5, &old, &new)
}

/// P2. Search of the own hideout of a damaged pirate group (4E36F0): the record cursor starts at record 0, the counter
/// at the clock value & 0Fh left in eax, so the last hideouts were never checked and the group waited at its own one.
/// Same-length patch of 4E38AF (16): `xor eax,eax; cmp [esp+28h],eax; je 4E39C5; cmp eax,ebx; jae 4E393A`. edx (was
/// [esp+28h]) is loaded again on every path. The P3 counterpart (505C90) has no such loop.
pub fn hideout_search(p: &mut Plan, _: Base) -> Result<(), String> {
    p.patch(0x4e38af, &hex("8b542428 85d2 0f840a010000 3bc3 737b"), &hex("33c0 39442428 0f840a010000 3bc3 737b"))
}

/// Queue of waiting messages (count +3D8h, `CString` arrays +3D0h / +3D4h; pop P2 460780, P3 469700; push P2 460B70,
/// P3 469AF0): the arrays are moved to new ones with `memcpy`, without counting the new references, then the old
/// arrays are destroyed: with two or more waiting messages their texts were freed while in use. The `memcpy` calls of
/// the two text arrays go to [`message_move`]: the moved elements of the old array become empty strings, so its
/// destruction frees nothing (pop: element 0 is not moved and is still released).
pub fn message_queue(p: &mut Plan, base: Base) -> Result<(), String> {
    let (sites, memcpy, empty, ctor) = match base {
        Base::P2 => ([0x4609b3, 0x4609d1, 0x4611ab, 0x4611c2], 0x5e1200, 0x667cac, 0x40f810),
        Base::P3 => ([0x469933, 0x469951, 0x46a445, 0x46a45c], 0x63a790, 0x6c7ccc, 0x4103c0),
    };
    // element constructor: mov eax,ecx; mov ecx,[empty]; mov [eax],ecx; ret
    p.check(ctor, &cat(&[&hex("8bc18b0d"), &le(empty), &hex("8908c3")]))?;
    for site in sites {
        p.patch(site, &call_bytes(site, memcpy), &call_bytes(site, message_move as *const () as usize as u32))?;
    }
    MESSAGE_EMPTY.store(empty, Ordering::Relaxed);
    Ok(())
}

static MESSAGE_EMPTY: AtomicU32 = AtomicU32::new(0);

/// `memcpy(dst, src, len)` of `CString` elements (cdecl); the source elements become empty strings.
unsafe extern "C" fn message_move(dst: u32, src: u32, len: u32) -> u32 {
    let empty = rd32(MESSAGE_EMPTY.load(Ordering::Relaxed));
    for off in (0..len).step_by(4) {
        wr32(dst + off, rd32(src + off));
        wr32(src + off, empty);
    }
    dst
}

/// Files named in a `files.lst` (P2 556830, P3 589360; sprites and objects): when a file could not be opened, the list
/// pointer [esp+18h] stayed, so the same name was tried for ever. The `je` after both opens now goes to the code that
/// steps to the next name (P2 556ACE / 556E16, P3 589663 / 589AD4: `strlen`, +1, stored, end reloaded).
pub fn files_lst_skip(p: &mut Plan, base: Base) -> Result<(), String> {
    // site of `test eax,eax; je rel32` and of `test eax,eax; je rel8`
    let (long, short, load) = match base {
        Base::P2 => (0x556a4a, 0x556dc1, ("8b54241852", "8b4c241851", 0x51)),
        Base::P3 => (0x5895df, 0x589a8e, ("8b54241852", "8b54241852", 0x42)),
    };
    let (next_long, next_short, rel) = load;
    // new targets: mov reg,[esp+18h]; push reg
    p.check(long + 8 + 0x7c, &hex(next_long))?;
    p.check(short + 4 + rel as u32, &hex(next_short))?;
    p.patch(long, &hex("85c00f849b000000"), &hex("85c00f847c000000"))?;
    p.patch(short, &[0x85, 0xc0, 0x74, rel + 0x1b], &[0x85, 0xc0, 0x74, rel])
}

/// Age of a letter: the month byte (+01h) was masked with 7Fh, which keeps the bit 40h of a letter that waits for its
/// player (hot seat); the month start was then read past the table (P2 622BCC, P3 672D78): the letter was deleted too
/// early or never. Mask 0Fh, as the other readers. P2 4C248C, P3 4D680B (expiry) and 484469 (date in the letter
/// window).
pub fn letter_month(p: &mut Plan, base: Base) -> Result<(), String> {
    let (sites, table): (&[u32], u32) = match base {
        Base::P2 => (&[0x4c248c], 0x622bcc),
        Base::P3 => (&[0x4d680b, 0x484469], 0x672d78),
    };
    for &va in sites {
        // and eax,7Fh; mov cx,[eax*2+table]
        p.check(va + 3, &cat(&[&hex("668b0c45"), &le(table)]))?;
        p.patch(va, &hex("83e07f"), &hex("83e00f"))?;
    }
    Ok(())
}

/// Letters that wait for their player (hot seat; P2 4C38F0, P3 4D7D50): the display ended at the first letter without
/// the waiting bit (+01h, 40h), so waiting letters behind it were not shown and kept the bit. Hook over `test byte
/// [edi+1],40h; je` (P2 4C39C1, P3 4D7E21; edi = letter): go on to the next waiting letter; none: the original exit.
pub fn letters_waiting(p: &mut Plan, base: Base) -> Result<(), String> {
    let (site, code, k) = match base {
        Base::P2 => (0x4c39c1, "f64701400f8467010000", (0x6773a8, 0x6773ae, 0x4c3b32)),
        Base::P3 => (0x4d7e21, "f64701400f845c010000", (0x6dd730, 0x6dd736, 0x4d7f87)),
    };
    p.mid(site, 10, &hex(code), &[], &[], letters_waiting_h, 0)?;
    LETTERS.set(k);
    Ok(())
}

/// (address of the letter array pointer, address of its capacity (u16), exit)
static LETTERS: Cell<(u32, u32, u32)> = Cell::new();

unsafe extern "C" fn letters_waiting_h(ctx: *mut Ctx, _: u32) {
    use pcore::mem::rd16;
    let (c, &(array, cap, exit)) = (&mut *ctx, LETTERS.get());
    let count = rd16(cap) as u32;
    // at most `count` steps: a damaged (closed) list cannot hang the game; each letter shown loses the bit
    for _ in 0..=count {
        if rd8(c.edi + 1) & 0x40 != 0 {
            return;
        }
        let next = rd16(c.edi + 6) as u32;
        if next >= count {
            break;
        }
        c.edi = rd32(array) + next * 16;
    }
    c.resume = exit;
}

/// P2. The letter icon started to blink for every letter, also for kinds of class 4 (table 660950): records without
/// text that no page of the letter window lists, so the click opened an empty list. Hooks over `mov ecx,[66C26C]; call
/// 4222C0` (4C38B4: letter in esi, 4C3B14: edi): only for the classes 1..3, as the search for unread letters (476AB9).
/// P3 starts the icon only together with the text of such a letter.
pub fn letter_icon(p: &mut Plan, _: Base) -> Result<(), String> {
    const UI: &[u8] = &[0x8b, 0x0d, 0x6c, 0xc2, 0x66, 0x00];
    for (site, reg) in [(0x4c38b4, 6), (0x4c3b14, 7)] {
        let code = cat(&[UI, &call_bytes(site + 6, 0x4222c0)]);
        p.mid(site, 11, &code, &[Ins::Bytes(UI), Ins::Call(0x4222c0)], &[], letter_icon_h, reg | (site + 11) << 4)?;
    }
    Ok(())
}

unsafe extern "C" fn letter_icon_h(ctx: *mut Ctx, data: u32) {
    let c = &mut *ctx;
    let kind = rd8(*nav_reg(c, data & 0xf) + 4) as u32;
    if !matches!(rd8(0x660950 + kind), 1..=3) {
        c.resume = data >> 4;
    }
}

/// Group messages of the sea map (table P2 +2890h, P3 +2880h; count P2 +3900h, P3 +292Ch; entries 14h with two lists,
/// +0 and +8): the table was freed before the loop that frees the lists of its entries.
///
/// - P2 442890 (a game is loaded) also cleared the count before: the lists leaked. Hook 442A15.
/// - P3 449560 (the map is closed) kept the count: with a group message left the loop read the entry through the null
///   table (44983B, crash). Hook 449804.
/// - P3 4498D0 (a game is loaded) only cleared the count (the table stays in use): the lists leaked. Hook 449982.
///
/// The hooks free the lists and set the count to 0 while the table is still there.
pub fn map_groups(p: &mut Plan, base: Base) -> Result<(), String> {
    const P2: &[u8] = &[0x8b, 0x86, 0x90, 0x28, 0x00, 0x00]; // mov eax,[esi+2890h]
    const P3_CLOSE: &[u8] = &[0x8b, 0x86, 0x80, 0x28, 0x00, 0x00]; // mov eax,[esi+2880h]
    const P3_RESET: &[u8] = &[0x89, 0x9e, 0x2c, 0x29, 0x00, 0x00]; // mov [esi+292Ch],ebx
    let (sites, k): (&[(u32, &'static [u8])], _) = match base {
        Base::P2 => (&[(0x442a15, P2)], (0x2890, 0x3900, 0x5fae39)),
        Base::P3 => (&[(0x449804, P3_CLOSE), (0x449982, P3_RESET)], (0x2880, 0x292c, 0x64f7e2)),
    };
    for &(site, code) in sites {
        p.mid(site, 6, code, &[Ins::Bytes(code)], &[], map_groups_h, 0)?;
    }
    MAP_GROUPS.set(k);
    Ok(())
}

/// (offset of the table, offset of the count, `operator delete`)
static MAP_GROUPS: Cell<(u32, u32, u32)> = Cell::new();

unsafe extern "C" fn map_groups_h(ctx: *mut Ctx, _: u32) {
    let (map, &(table, count, delete)) = ((*ctx).esi, MAP_GROUPS.get());
    let delete: extern "C" fn(u32) = core::mem::transmute(delete as usize);
    let tab = rd32(map + table);
    if tab != 0 {
        for i in 0..(rd32(map + count) as i32).max(0) as u32 {
            for list in [tab + 0x14 * i, tab + 0x14 * i + 8] {
                if rd32(list) != 0 {
                    delete(rd32(list));
                    wr32(list, 0);
                }
            }
        }
    }
    wr32(map + count, 0);
}

/// Game archives (P2 4A8AA0, P3 4BC880): opened by number until one cannot be opened, the reason was ignored; without
/// the first the start ended with a font error. Hook after the loop (P2 4A8AF1, P3 4BC8D1; esi = archives opened + 1,
/// [esp+0Ch] = name of the one that failed): a message box when that file exists (damaged) or when it is the first
/// (missing). The game then goes on as before; it is not yet full screen here.
pub fn archive_error(p: &mut Plan, base: Base) -> Result<(), String> {
    const P2: &[u8] = &[0xa1, 0x04, 0x68, 0x67, 0x00]; // mov eax,[676804]
    const P3: &[u8] = &[0xa1, 0x8c, 0xcb, 0x6d, 0x00]; // mov eax,[6DCB8C]
    let (site, code) = match base {
        Base::P2 => (0x4a8af1, P2),
        Base::P3 => (0x4bc8d1, P3),
    };
    p.mid(site, 5, code, &[Ins::Bytes(code)], &[], archive_error_h, 0)
}

unsafe extern "C" fn archive_error_h(ctx: *mut Ctx, _: u32) {
    use pcore::ffi::{GetFileAttributesA, MessageBoxW};
    const TOPMOST_WARNING: u32 = 0x5_0030; // the window of the game may be topmost
    let c = &*ctx;
    let name = c.stack(0x0c) as *const u8;
    let exists = GetFileAttributesA(name) != u32::MAX;
    if !exists && c.esi != 1 {
        return;
    }
    let name = std::ffi::CStr::from_ptr(name as *const _).to_string_lossy();
    let text = format!("Game archive {name} {}.", if exists { "cannot be read" } else { "not found" });
    let (text, caption) = (pcore::wide(text.as_ref()), pcore::wide("Patrician".as_ref()));
    MessageBoxW(core::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), TOPMOST_WARNING);
}
