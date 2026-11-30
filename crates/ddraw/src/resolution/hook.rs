//! Windows x86 half of [`super`] (spec/ddraw.md §4): the verified Patrician III executable patched for the screen
//! size (Options, scene, sidebar / top bar layout, Options resolution selector, 32-bit colour depth), the fast-forward
//! map override (`AIM.dll` decoder call + layout), the frame limiter, and the "game lays out its own screen" mode.

use super::{
    adapt_chrome as stretch_chrome, call_target, index, is_original_map, map_asset_valid, map_layout_matches,
    section_matches, ApplyResult, MapLayout, AIM_DECODER_RVA, AIM_DECODE_CALL_ORIGINAL, AIM_DECODE_CALL_RVA,
    AIM_TEXT_SHA256, AIM_TIMESTAMP, EXECUTABLE_RDATA_SHA256, LABELS, MAP_WIDTH_BRANCH_ORIGINAL, MAP_WIDTH_BRANCH_RVA,
    MAP_WIDTH_BRANCH_REPLACEMENT, MAX_MAP_ASSET, PATCHES, PATCH_END, PATCH_START, SIZES,
};
use crate::config::{self, DisplaySize};
use crate::error::Error;
use crate::game::{self, Executable};
use crate::image::DecodedImage;
use core::ffi::{c_char, c_void};
use core::mem::transmute;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use pcore::ffi::{self as win, HMODULE};
use std::ffi::{CStr, OsString};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(module: HMODULE, buffer: *mut u16, size: u32) -> u32;
    fn OutputDebugStringA(text: *const u8);
    fn ExitProcess(code: u32) -> !;
}

#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> *mut c_void;
}

const MB_ICONWARNING: u32 = 0x30;
const ERROR_PROC_NOT_FOUND: u32 = 127;
const EXECUTABLE_BASE: usize = 0x40_0000;

// Read by the stubs below: keep them plain dwords.
static GAME_WIDTH: AtomicU32 = AtomicU32::new(0);
static GAME_HEIGHT: AtomicU32 = AtomicU32::new(0);
/// Options selector index into [`SIZES`].
static PENDING: AtomicU32 = AtomicU32::new(0);
static AFTER_OPTIONS: AtomicUsize = AtomicUsize::new(0);
static BEFORE_SCENE: AtomicUsize = AtomicUsize::new(0);
static AFTER_SCENE: AtomicUsize = AtomicUsize::new(0);
static AFTER_SIDEBAR: AtomicUsize = AtomicUsize::new(0);
static AFTER_TOP_BAR: AtomicUsize = AtomicUsize::new(0);
static AFTER_OPTIONS_BEGIN: AtomicUsize = AtomicUsize::new(0);
static AFTER_RESOLUTION_LABEL: AtomicUsize = AtomicUsize::new(0);
static AFTER_COLOR_DEPTH_LOAD: AtomicUsize = AtomicUsize::new(0);

#[repr(transparent)]
struct Labels([*const c_char; 4]);
// SAFETY: pointers to immutable static strings.
unsafe impl Sync for Labels {}
static LABEL_POINTERS: Labels =
    Labels([LABELS[0].as_ptr(), LABELS[1].as_ptr(), LABELS[2].as_ptr(), LABELS[3].as_ptr()]);

/// Base of the bound executable; 0 = not bound.
static MODULE: AtomicUsize = AtomicUsize::new(0);
/// A patched executable lays out every screen size itself; only the frame limiter is shared with it.
static OWNED_LAYOUT: AtomicBool = AtomicBool::new(false);
static ORIGINAL_MAP_ELEMENT_LAYOUT: AtomicUsize = AtomicUsize::new(0);
static APPLY: Mutex<Option<fn() -> ApplyResult>> = Mutex::new(None);

struct Map {
    /// `./scripts/accelMap.ini` loaded.
    loaded: bool,
    /// Pixel size of the decoded map image.
    source: DisplaySize,
    /// Last layout written: map object, frame rectangle, screen size.
    layout: usize,
    frame: usize,
    layout_size: DisplaySize,
}

const NO_SIZE: DisplaySize = DisplaySize { width: 0, height: 0 };
const MAP_RESET: Map = Map { loaded: false, source: SIZES[0], layout: 0, frame: 0, layout_size: NO_SIZE };
static MAP: Mutex<Map> = Mutex::new(MAP_RESET);

/// Installed `AIM.dll` decoder hook: module base (0 = none), original decoder, replacement maps by [`SIZES`] index.
struct AimHook {
    module: usize,
    decoder: usize,
    assets: [Vec<u8>; 4],
}

static AIM_HOOK: Mutex<AimHook> =
    Mutex::new(AimHook { module: 0, decoder: 0, assets: [Vec::new(), Vec::new(), Vec::new(), Vec::new()] });

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe fn read<T: Copy>(address: usize) -> T {
    (address as *const T).read_unaligned()
}

unsafe fn write<T>(address: usize, value: T) {
    (address as *mut T).write_unaligned(value)
}

fn debug(text: &str) {
    let text = format!("{text}\0");
    unsafe { OutputDebugStringA(text.as_ptr()) };
}

/// The renderer cannot continue: report and end the process, as the C++ renderer's unimplemented path.
fn fatal(what: &str) -> ! {
    debug(&format!("Unimplemented SGL export: {what}\n"));
    win::message_box("Unimplemented SGL export", what);
    unsafe { ExitProcess(ERROR_PROC_NOT_FOUND) }
}

fn warn(text: &str) {
    let (text, caption) = (pcore::wide(text.as_ref()), pcore::wide("Patrician III".as_ref()));
    unsafe { win::MessageBoxW(GetForegroundWindow(), text.as_ptr(), caption.as_ptr(), MB_ICONWARNING) };
}

fn module_path(module: HMODULE) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let length = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (length != 0 && length < buffer.len()).then(|| PathBuf::from(OsString::from_wide(&buffer[..length])))
}

/// Game screen size the hooks lay out.
pub fn current() -> DisplaySize {
    DisplaySize { width: GAME_WIDTH.load(Relaxed), height: GAME_HEIGHT.load(Relaxed) }
}

fn set_current(size: DisplaySize) {
    GAME_WIDTH.store(size.width, Relaxed);
    GAME_HEIGHT.store(size.height, Relaxed);
}

/// Size selected in Options, not yet applied.
pub fn pending() -> DisplaySize {
    SIZES[PENDING.load(Relaxed) as usize % SIZES.len()]
}

/// True while the executable is bound (patched, or laying out its own screen).
pub fn active() -> bool {
    MODULE.load(Relaxed) != 0
}

/// True for Patrician II or III when `high_res.ini` sets width or height to 0 (or leaves them out): the executable is
/// patched to lay out every screen size itself, so the renderer accepts any valid size and installs no layout, Options
/// or map hooks. Read once per session.
pub fn owns_layout() -> bool {
    static STATE: OnceLock<bool> = OnceLock::new();
    *STATE.get_or_init(|| {
        game::executable() != Executable::Other
            && module_path(null_mut()).is_some_and(|path| config::size_from_game(&path.with_file_name("high_res.ini")))
    })
}

// --- fast-forward map ---------------------------------------------------------------------------------------------

/// Map element at the origin with the screen size, frame of the map image size, clip of the screen; writes only when
/// something differs from the last layout. False while the map is not loaded.
fn resize_map_layout() -> bool {
    type SetClip = unsafe extern "thiscall" fn(*mut c_void, *const i32);
    let base = MODULE.load(Relaxed);
    let mut state = lock(&MAP);
    if base == 0 || !state.loaded {
        return false;
    }
    // SAFETY: the bound, verified executable; pointers are checked for null before use.
    unsafe {
        let map: usize = read(base + 0x2cba64);
        if map == 0 {
            return false;
        }
        let rectangles: usize = read(map + 0x164 + 0xa0);
        let frame: usize = if rectangles == 0 { 0 } else { read(rectangles) };
        if frame == 0 {
            return false;
        }
        let size = current();
        let layout = MapLayout {
            x: read(map + 0x14),
            y: read(map + 0x18),
            width: read(map + 0x2c),
            height: read(map + 0x30),
            frame_width: read(frame + 8),
            frame_height: read(frame + 0xc),
        };
        let clip: [i32; 4] = read(map + 0x4c);
        let bounds = [0, 0, size.width as i32, size.height as i32];
        let clip_active = clip[2] > clip[0] && clip[3] > clip[1];
        let clip_matches = !clip_active || clip == bounds;
        if map == state.layout
            && frame == state.frame
            && size == state.layout_size
            && clip_matches
            && map_layout_matches(layout, size, state.source)
        {
            return true;
        }
        write(map + 0x14, 0i32);
        write(map + 0x18, 0i32);
        write(map + 0x2c, size.width);
        write(map + 0x30, size.height);
        write(frame + 8, state.source.width);
        write(frame + 0xc, state.source.height);
        if clip_active && !clip_matches {
            transmute::<usize, SetClip>(base + 0xb1ad0)(map as *mut c_void, bounds.as_ptr());
        }
        state.layout = map;
        state.frame = frame;
        state.layout_size = size;
    }
    true
}

/// Re-applies the fast-forward map layout; false while the map is not loaded.
pub fn refresh_map_layout() -> bool {
    resize_map_layout()
}

pub fn map_source_size() -> DisplaySize {
    lock(&MAP).source
}

/// Records the decoded map image size and lays the map out again when it changed.
pub fn set_map_source_size(size: DisplaySize) {
    {
        let mut state = lock(&MAP);
        if size.width == 0 || size.height == 0 || size == state.source {
            return;
        }
        state.source = size;
    }
    resize_map_layout();
}

/// Replaces the call of the map element layout (thiscall: element, 0, animation).
unsafe extern "fastcall" fn place_map_element(element: *mut c_void, _edx: usize, zero: u32, animation: *mut c_void) {
    type Original = unsafe extern "thiscall" fn(*mut c_void, u32, *mut c_void);
    let original = ORIGINAL_MAP_ELEMENT_LAYOUT.load(Relaxed);
    if original == 0 {
        fatal("fast-forward map layout continuation");
    }
    resize_map_layout();
    transmute::<usize, Original>(original)(element, zero, animation);
    resize_map_layout();
}

/// Replaces the call of the script loader (thiscall: loader, path).
unsafe extern "fastcall" fn load_map_script(loader: *mut c_void, _edx: usize, path: *const c_char) {
    type Original = unsafe extern "thiscall" fn(*mut c_void, *const c_char);
    transmute::<usize, Original>(MODULE.load(Relaxed) + 0x24f2c1)(loader, path);
    if !path.is_null() && CStr::from_ptr(path).to_bytes() == b"./scripts/accelMap.ini" {
        {
            let mut state = lock(&MAP);
            state.loaded = true;
            state.layout = 0;
            state.frame = 0;
            state.layout_size = NO_SIZE;
        }
        resize_map_layout();
    }
}

/// Replaces `AIM.dll`'s decoder call: the original 1280x1024 map is decoded from the replacement for the current size.
unsafe extern "C" fn decode_map(image: *mut c_void, path: *const c_char, data: *mut u8, size: i32) -> i32 {
    type Decoder = unsafe extern "C" fn(*mut c_void, *const c_char, *mut u8, i32) -> i32;
    let hook = lock(&AIM_HOOK);
    if hook.decoder == 0 {
        return 0;
    }
    let original = transmute::<usize, Decoder>(hook.decoder);
    let index = index(current());
    let original_map = || {
        !path.is_null()
            && !data.is_null()
            && size >= 54
            && is_original_map(CStr::from_ptr(path).to_bytes(), core::slice::from_raw_parts(data, size as usize))
    };
    if crate::image::aim::active() || index == 0 || !original_map() {
        drop(hook);
        return original(image, path, data, size);
    }
    let replacement = &hook.assets[index];
    if replacement.is_empty() || replacement.len() > i32::MAX as usize {
        return 0;
    }
    let result = original(image, path, replacement.as_ptr().cast_mut(), replacement.len() as i32);
    drop(hook);
    if result != 0 {
        set_map_source_size(SIZES[index]);
    }
    result
}

fn read_map_asset(path: &Path, expected: DisplaySize) -> Option<Vec<u8>> {
    let length = fs::metadata(path).ok()?.len();
    if !(54..=MAX_MAP_ASSET).contains(&length) {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    (bytes.len() as u64 == length && map_asset_valid(&bytes, expected)).then_some(bytes)
}

/// `renderer-assets\fast-forward-map\Vollansichtskarte<width>.bmp` next to the executable, for every size but the
/// original.
fn load_map_assets(executable: &Path) -> Result<[Vec<u8>; 4], String> {
    let directory = executable.with_file_name("renderer-assets").join("fast-forward-map");
    let mut assets: [Vec<u8>; 4] = Default::default();
    for (asset, size) in assets.iter_mut().zip(SIZES).skip(1) {
        let path = directory.join(format!("Vollansichtskarte{}.bmp", size.width));
        *asset = read_map_asset(&path, size)
            .ok_or_else(|| format!("Fast-forward map asset is missing or invalid: {}", path.display()))?;
    }
    Ok(assets)
}

fn install_aim_hook(executable: &Path) -> Result<(), String> {
    let module = unsafe { win::GetModuleHandleW(pcore::wide("AIM.dll".as_ref()).as_ptr()) };
    if module.is_null() {
        return Err("Fast-forward map requires the original AIM.dll to be loaded".into());
    }
    let path = module_path(module).ok_or("Fast-forward map cannot resolve the loaded AIM.dll path")?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !name.eq_ignore_ascii_case("AIM.dll") {
        return Err(format!("Fast-forward map loaded an unexpected module name: {name}"));
    }
    if !fs::read(&path).is_ok_and(|bytes| section_matches(&bytes, AIM_TIMESTAMP, b".text", &AIM_TEXT_SHA256)) {
        return Err("Fast-forward map AIM.dll code does not match the verified original".into());
    }
    let assets = load_map_assets(executable)?;
    let base = module as usize;
    let site = base + AIM_DECODE_CALL_RVA;
    // SAFETY: the verified module is mapped; the call site lies in its code.
    let current: [u8; 5] = unsafe { read(site) };
    if current != AIM_DECODE_CALL_ORIGINAL {
        return Err("Fast-forward map: AIM.dll decode call does not match the verified profile".into());
    }
    let decoder = call_target(site, &current);
    if decoder != base + AIM_DECODER_RVA {
        return Err("Fast-forward map: AIM.dll decoder target does not match the verified profile".into());
    }
    let mut hook = lock(&AIM_HOOK);
    *hook = AimHook { module: base, decoder, assets };
    let call = pcore::mem::rel5(0xe8, site as u32, decode_map as *const () as usize as u32);
    if unsafe { pcore::mem::write(site as u32, &call) }.is_err() {
        *hook = AimHook { module: 0, decoder: 0, assets: Default::default() };
        return Err("Fast-forward map: cannot patch the verified AIM.dll decoder call".into());
    }
    Ok(())
}

fn remove_aim_hook() {
    let mut hook = lock(&AIM_HOOK);
    if hook.module != 0 {
        let site = (hook.module + AIM_DECODE_CALL_RVA) as u32;
        if unsafe { pcore::mem::write(site, &AIM_DECODE_CALL_ORIGINAL) }.is_err() {
            fatal("fast-forward map: cannot restore AIM.dll decoder call");
        }
    }
    *hook = AimHook { module: 0, decoder: 0, assets: Default::default() };
}

// --- Options resolution selector ---------------------------------------------------------------------------------

extern "C" fn begin_options_resolution() {
    PENDING.store(index(current()) as u32, Relaxed);
}

/// Value the replaced enumeration step call returned.
unsafe fn enumeration_value(enumeration: *const u8) -> u32 {
    if enumeration.is_null() {
        0
    } else {
        read(enumeration as usize + 4)
    }
}

unsafe extern "fastcall" fn decrement_options_resolution(enumeration: *const u8, _edx: usize) -> u32 {
    let pending = PENDING.load(Relaxed);
    PENDING.store(pending.saturating_sub(1), Relaxed);
    enumeration_value(enumeration)
}

unsafe extern "fastcall" fn increment_options_resolution(enumeration: *const u8, _edx: usize) -> u32 {
    let pending = PENDING.load(Relaxed);
    if (pending as usize) + 1 < SIZES.len() {
        PENDING.store(pending + 1, Relaxed);
    }
    enumeration_value(enumeration)
}

unsafe extern "fastcall" fn keep_32bit_color_depth(_enumeration: *const u8, _edx: usize) -> u32 {
    1
}

/// Button hit test of the Options screen (`options` from `ebp`): the resolution arrows are enabled while a step is
/// possible.
unsafe extern "fastcall" fn options_button_hit_test(button: *mut u8, options: *mut u8) -> u32 {
    type SetEnabled = unsafe extern "thiscall" fn(*mut u8, u8) -> u8;
    type Original = unsafe extern "thiscall" fn(*mut u8) -> u32;
    let base = MODULE.load(Relaxed);
    if base == 0 || button.is_null() {
        return 0;
    }
    if !options.is_null() {
        let decrement = button == options.add(0x2a8);
        let increment = button == options.add(0x390);
        if decrement || increment {
            let pending = PENDING.load(Relaxed) as usize;
            let enabled = u8::from(if decrement { pending != 0 } else { pending + 1 < SIZES.len() });
            if *button.add(0x41) != enabled {
                transmute::<usize, SetEnabled>(base + 0xb17f0)(button, enabled);
            }
        }
    }
    transmute::<usize, Original>(base + 0xc78b0)(button)
}

#[unsafe(naked)]
unsafe extern "C" fn options_button_hit_test_hook() {
    core::arch::naked_asm!("mov edx, ebp", "jmp {f}", f = sym options_button_hit_test)
}

unsafe extern "fastcall" fn cancel_options_resolution(options: *mut c_void, _edx: usize) {
    type Original = unsafe extern "thiscall" fn(*mut c_void);
    begin_options_resolution();
    transmute::<usize, Original>(MODULE.load(Relaxed) + 0x60250)(options);
}

unsafe extern "fastcall" fn apply_options_resolution(options: *mut c_void, _edx: usize) {
    type Original = unsafe extern "thiscall" fn(*mut c_void);
    transmute::<usize, Original>(MODULE.load(Relaxed) + 0x5df10)(options);
    let apply = *lock(&APPLY);
    match apply.map_or(ApplyResult::Failed(String::new()), |apply| apply()) {
        ApplyResult::Applied => {}
        ApplyResult::AppliedNotSaved(error) => warn(if error.is_empty() {
            "The resolution changed for this session, but high_res.ini could not be saved."
        } else {
            error.as_str()
        }),
        ApplyResult::Failed(error) => {
            begin_options_resolution();
            warn(if error.is_empty() {
                "The selected resolution could not be applied; the current size was kept."
            } else {
                error.as_str()
            });
        }
    }
}

// --- layout stubs (jumped to from the replaced ranges) ------------------------------------------------------------

#[unsafe(naked)]
unsafe extern "C" fn options_resolution() {
    core::arch::naked_asm!(
        "push eax",
        "mov eax, dword ptr [{width}]",
        "mov dword ptr [esp + 0x50], eax",
        "mov eax, dword ptr [{height}]",
        "mov dword ptr [esp + 0x54], eax",
        "pop eax",
        "jmp dword ptr [{next}]",
        width = sym GAME_WIDTH,
        height = sym GAME_HEIGHT,
        next = sym AFTER_OPTIONS,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn scene_resolution_before() {
    core::arch::naked_asm!(
        "push eax",
        "mov eax, dword ptr [{width}]",
        "mov dword ptr [esp + 0x40], eax",
        "mov eax, dword ptr [{height}]",
        "mov dword ptr [esp + 0x44], eax",
        "pop eax",
        "jmp dword ptr [{next}]",
        width = sym GAME_WIDTH,
        height = sym GAME_HEIGHT,
        next = sym BEFORE_SCENE,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn scene_resolution_after() {
    core::arch::naked_asm!(
        "push eax",
        "mov eax, dword ptr [{width}]",
        "mov dword ptr [esp + 0x28], eax",
        "mov eax, dword ptr [{height}]",
        "mov dword ptr [esp + 0x2c], eax",
        "pop eax",
        "jmp dword ptr [{next}]",
        width = sym GAME_WIDTH,
        height = sym GAME_HEIGHT,
        next = sym AFTER_SCENE,
    )
}

/// Screen width the 1280-wide layout code sees.
extern "C" fn layout_width() -> u32 {
    // SAFETY: only reached from the bound executable's patched code.
    unsafe { read::<u32>(MODULE.load(Relaxed) + 0x2dcce0) }.min(1280)
}

/// City view right of the sidebar and the sidebar frame sized for wide screens.
extern "C" fn position_sidebar() -> u32 {
    let base = MODULE.load(Relaxed);
    // SAFETY: only reached from the bound executable's patched code; pointers checked for null.
    unsafe {
        let width: u32 = read(base + 0x2dcce0);
        if width >= 1280 {
            let ui: usize = read(base + 0x2cbb40);
            if ui == 0 {
                fatal("game resolution: missing city layout");
            }
            let first = |rectangles: usize| if rectangles == 0 { 0 } else { read::<usize>(rectangles) };
            let city = first(read(ui + 0xa90 + 0xa0));
            if city == 0 {
                fatal("game resolution: missing city frame");
            }
            write(city + 8, width - 284);
            write(ui + 0xdf0 + 0x20, width - 284);
            let sidebar = first(read(ui + 0xdf0 + 0xa0));
            if sidebar == 0 {
                fatal("game resolution: missing sidebar frame");
            }
            write(sidebar + 12, GAME_HEIGHT.load(Relaxed).wrapping_sub(600));
        }
    }
    layout_width()
}

#[unsafe(naked)]
unsafe extern "C" fn sidebar_layout() {
    core::arch::naked_asm!(
        "push ecx",
        "push edx",
        "call {f}",
        "pop edx",
        "pop ecx",
        "jmp dword ptr [{next}]",
        f = sym position_sidebar,
        next = sym AFTER_SIDEBAR,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn top_bar_layout() {
    core::arch::naked_asm!(
        "push ecx",
        "push edx",
        "call {f}",
        "pop edx",
        "pop ecx",
        "jmp dword ptr [{next}]",
        f = sym layout_width,
        next = sym AFTER_TOP_BAR,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn begin_options_resolution_hook() {
    core::arch::naked_asm!(
        "pushfd",
        "pushad",
        "call {f}",
        "popad",
        "popfd",
        "mov dword ptr [ebp + 0x1b8], ecx",
        "jmp dword ptr [{next}]",
        f = sym begin_options_resolution,
        next = sym AFTER_OPTIONS_BEGIN,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn options_resolution_label_hook() {
    core::arch::naked_asm!(
        "push eax",
        "mov eax, dword ptr [{pending}]",
        "mov edx, dword ptr [{labels} + eax*4]",
        "pop eax",
        "jmp dword ptr [{next}]",
        pending = sym PENDING,
        labels = sym LABEL_POINTERS,
        next = sym AFTER_RESOLUTION_LABEL,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn force_32bit_color_depth_on_load() {
    core::arch::naked_asm!(
        "mov dword ptr [esi + 0x164], 1",
        "jmp dword ptr [{next}]",
        next = sym AFTER_COLOR_DEPTH_LOAD,
    )
}

/// Entry and continuation of each [`PATCHES`] item, same order.
fn entries() -> [(usize, Option<&'static AtomicUsize>); 18] {
    [
        (place_map_element as *const () as usize, None),
        (options_resolution as *const () as usize, Some(&AFTER_OPTIONS)),
        (scene_resolution_before as *const () as usize, Some(&BEFORE_SCENE)),
        (scene_resolution_after as *const () as usize, Some(&AFTER_SCENE)),
        (sidebar_layout as *const () as usize, Some(&AFTER_SIDEBAR)),
        (top_bar_layout as *const () as usize, Some(&AFTER_TOP_BAR)),
        (begin_options_resolution_hook as *const () as usize, Some(&AFTER_OPTIONS_BEGIN)),
        (options_resolution_label_hook as *const () as usize, Some(&AFTER_RESOLUTION_LABEL)),
        (force_32bit_color_depth_on_load as *const () as usize, Some(&AFTER_COLOR_DEPTH_LOAD)),
        (load_map_script as *const () as usize, None),
        (options_button_hit_test_hook as *const () as usize, None),
        (decrement_options_resolution as *const () as usize, None),
        (increment_options_resolution as *const () as usize, None),
        (keep_32bit_color_depth as *const () as usize, None),
        (keep_32bit_color_depth as *const () as usize, None),
        (cancel_options_resolution as *const () as usize, None),
        (cancel_options_resolution as *const () as usize, None),
        (apply_options_resolution as *const () as usize, None),
    ]
}

// --- install / remove ---------------------------------------------------------------------------------------------

/// Makes the patch span writable; the previous protection.
unsafe fn unprotect(base: usize) -> Option<u32> {
    let mut protection = 0;
    let span = PATCH_END - PATCH_START;
    (win::VirtualProtect((base + PATCH_START) as *mut c_void, span, win::PAGE_EXECUTE_READWRITE, &mut protection) != 0)
        .then_some(protection)
}

/// Flushes the patch span and restores its protection.
unsafe fn reprotect(base: usize, protection: u32) -> bool {
    let (address, span, mut discarded) = (base + PATCH_START, PATCH_END - PATCH_START, 0);
    let flushed = win::FlushInstructionCache(win::GetCurrentProcess(), address as *const c_void, span) != 0;
    win::VirtualProtect(address as *mut c_void, span, protection, &mut discarded) != 0 && flushed
}

unsafe fn copy(address: usize, bytes: &[u8]) {
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
}

fn unsupported(size: DisplaySize) -> String {
    format!("Unsupported display resolution {}x{}", size.width, size.height)
}

/// Binds the executable at `size`: a game laying out its own screen is only recorded; the verified Patrician III
/// build is patched (the fast-forward map override only when `AIM.dll` and the map assets verify); other programs not
/// named `Patrician3*` (SGL test programs) are left alone. `apply` runs the Options Apply button. Already bound: an
/// own-layout game takes the new size, otherwise only the bound size succeeds.
pub fn install(size: DisplaySize, apply: fn() -> ApplyResult) -> Result<(), String> {
    if active() {
        if OWNED_LAYOUT.load(Relaxed) {
            return if update(size) { Ok(()) } else { Err(unsupported(size)) };
        }
        return if current() == size { Ok(()) } else { Err(unsupported(size)) };
    }
    let executable = module_path(null_mut()).ok_or("Cannot identify the game executable")?;
    let base = unsafe { win::GetModuleHandleW(null()) } as usize;
    if owns_layout() {
        if !config::is_valid_size(size) {
            return Err(unsupported(size));
        }
        set_current(size);
        lock(&MAP).source = size;
        OWNED_LAYOUT.store(true, Relaxed);
        MODULE.store(base, Relaxed);
        return Ok(());
    }
    let verified = base == EXECUTABLE_BASE
        && fs::read(&executable).is_ok_and(|bytes| {
            section_matches(&bytes, game::PATRICIAN3_TIMESTAMP, b".rdata", &EXECUTABLE_RDATA_SHA256)
        });
    if !verified {
        let name = executable.file_name().unwrap_or_default().to_string_lossy();
        if !name.as_bytes().get(..10).is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"Patrician3")) {
            return Ok(());
        }
        return Err("Game resolution requires the Patrician III build of the GOG or Steam release".into());
    }
    // SAFETY: the verified executable at its preferred base; every range lies in its code section.
    let code = |rva: usize, length: usize| unsafe { core::slice::from_raw_parts((base + rva) as *const u8, length) };
    for patch in &PATCHES {
        if code(patch.rva, patch.original.len()) != patch.original {
            // Usually another mod patched the same code, such as the p3-lib high_res mod this renderer replaces.
            return Err(format!(
                "Game resolution: executable code at {:#08x} does not match the verified profile (changed by another \
                 mod?)",
                EXECUTABLE_BASE + patch.rva
            ));
        }
    }
    if code(MAP_WIDTH_BRANCH_RVA, MAP_WIDTH_BRANCH_ORIGINAL.len()) != MAP_WIDTH_BRANCH_ORIGINAL {
        return Err("Fast-forward map: executable code does not match the verified GOG profile".into());
    }
    let map_available = match install_aim_hook(&executable) {
        Ok(()) => true,
        Err(error) => {
            let aim = unsafe { win::GetModuleHandleW(pcore::wide("AIM.dll".as_ref()).as_ptr()) } as usize;
            // SAFETY: the loaded module's code; read only when it is loaded.
            if aim != 0 && unsafe { read::<[u8; 5]>(aim + AIM_DECODE_CALL_RVA) } != AIM_DECODE_CALL_ORIGINAL {
                return Err(format!("Fast-forward map hook could not be installed or safely restored: {error}"));
            }
            debug(&format!("Patrician III D3D11: fast-forward map override unavailable: {error}\n"));
            false
        }
    };
    let element_layout = call_target(base + PATCHES[0].rva, code(PATCHES[0].rva, 5).try_into().unwrap());
    ORIGINAL_MAP_ELEMENT_LAYOUT.store(element_layout, Relaxed);
    // SAFETY: the span covers every patch of the verified executable.
    let Some(protection) = (unsafe { unprotect(base) }) else {
        remove_aim_hook();
        return Err("Cannot make game resolution instructions writable".into());
    };
    set_current(size);
    lock(&MAP).source = size;
    *lock(&APPLY) = Some(apply);
    MODULE.store(base, Relaxed);
    for (patch, (entry, continuation)) in PATCHES.iter().zip(entries()) {
        if patch.needs_map && !map_available {
            continue;
        }
        if let Some(continuation) = continuation {
            continuation.store(base + patch.rva + patch.original.len(), Relaxed);
        }
        let jump = pcore::mem::rel5(if patch.call { 0xe8 } else { 0xe9 }, (base + patch.rva) as u32, entry as u32);
        unsafe { copy(base + patch.rva, &jump) };
    }
    if map_available {
        unsafe { copy(base + MAP_WIDTH_BRANCH_RVA, &MAP_WIDTH_BRANCH_REPLACEMENT) };
    }
    if !unsafe { reprotect(base, protection) } {
        fatal("game resolution: cannot finalize instruction patches");
    }
    Ok(())
}

/// New screen size: any valid size for an own-layout game, else one of [`SIZES`]; lays the map out again when bound.
pub fn update(size: DisplaySize) -> bool {
    let valid = if owns_layout() { config::is_valid_size(size) } else { config::is_supported_size(size) };
    if !valid {
        return false;
    }
    if active() {
        set_current(size);
        lock(&MAP).source = size;
        resize_map_layout();
    }
    true
}

/// Restores the frame limiter and every patched instruction.
pub fn remove() {
    let base = MODULE.load(Relaxed);
    if base == 0 {
        return;
    }
    write_frame_limit(base, game::LIMITER_DEFAULT_MS);
    if OWNED_LAYOUT.swap(false, Relaxed) {
        // Nothing else was patched; the executable's own wide-screen code must stay intact.
        MODULE.store(0, Relaxed);
        lock(&MAP).source = SIZES[0];
        return;
    }
    remove_aim_hook();
    // SAFETY: the bound executable; only the first five bytes of each range were replaced.
    unsafe {
        let Some(protection) = unprotect(base) else { fatal("game resolution: cannot restore instructions") };
        for patch in &PATCHES {
            copy(base + patch.rva, &patch.original[..5]);
        }
        copy(base + MAP_WIDTH_BRANCH_RVA, &MAP_WIDTH_BRANCH_ORIGINAL);
        if !reprotect(base, protection) {
            fatal("game resolution: cannot finalize restored instructions");
        }
    }
    MODULE.store(0, Relaxed);
    ORIGINAL_MAP_ELEMENT_LAYOUT.store(0, Relaxed);
    *lock(&APPLY) = None;
    *lock(&MAP) = MAP_RESET;
}

/// The city chrome of the bound, patched executable resized for `size` (the current size when `None`); unchanged
/// otherwise.
pub fn adapt_chrome(name: &[u8], image: &mut DecodedImage, size: Option<DisplaySize>) -> Result<(), Error> {
    if !active() || OWNED_LAYOUT.load(Relaxed) {
        return Ok(());
    }
    stretch_chrome(name, image, size.unwrap_or_else(current))
}

// --- frame limiter ------------------------------------------------------------------------------------------------

fn write_frame_limit(base: usize, milliseconds: u8) -> bool {
    let code = base + game::limiter_rva(game::executable());
    // SAFETY: the running executable's limiter; its bytes are checked before the write.
    let current: [u8; 10] = unsafe { read(code) };
    game::limiter_bytes(current, milliseconds)
        .is_some_and(|bytes| unsafe { pcore::mem::write(code as u32, &bytes) }.is_ok())
}

/// Minimum frame time of the game's frame limiter for `max_fps` (`None` = original 20 ms). Patrician III needs the
/// bound executable and is a no-op without it; Patrician II rewrites the running executable after checking its bytes.
pub fn set_frame_limit(max_fps: Option<u32>) -> bool {
    let base = if game::executable() == Executable::Patrician2 {
        unsafe { win::GetModuleHandleW(null()) as usize }
    } else {
        MODULE.load(Relaxed)
    };
    if base == 0 {
        return true;
    }
    game::frame_limit_ms(max_fps).is_some_and(|milliseconds| write_frame_limit(base, milliseconds))
}
