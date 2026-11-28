//! Widescreen data, made at run time from the game's own files (port of patrician2 / patrician3 `tools/wide.js`):
//! - `images\wide\top_<w>.bmp`: top bar left part, w-284 wide (from `HauptscreenA1280.bmp`, planks repeated)
//! - `images\wide\carv_<h>.bmp`: bottom right carving, 284 x (h-600) (from `HauptscreenE1280.bmp`)
//! - `images\wide\map_<w>x<h>.bmp`: fast-travel overview map (from the 2400x1800 master `Vollansichtskarte.bmp`,
//!   resampled in RGB, back to its palette, on all cores)
//! - `scripts\textures.ini`: + TEX of them; `scripts\screenGame.ini`: + TEXLIST0 ids, ANIM of the top bars / carvings;
//!   `scripts\accelMap.ini`: + SCREEN / ANIM of the overview map per preset; `scripts\scrollmaps.ini`: + TEXLIST30000
//!   ids of the overview maps (only listed textures are loaded)
//!
//! `arc_CreateFile` / `arc_CreateMemMapped` of `archiver.dll` are detoured, and `cpr_OpenFile` when it has its own
//! body (original P3 build; in P2 and the replacement `archiver.dll` it calls `arc_CreateFile`); chained after `localization.dll`, which loads first by name. A picture of the
//! layout found in the archive `mods\qol.cpr` (entries `<p2|p3>\images\wide\...`, made by `cprtool pack` from
//! `dist-template/mods/qol/`, indexed once at start) is opened from it: a container of its own
//! (`arc_CreateContainerEx(path, 0)` + `arc_AppendArchive`), as in `localization.dll`. `archiver.dll` reads an LZ
//! entry (`cprtool pack --lz`, its own type 2) only as a stream: streams get it from the archive,
//! `arc_CreateMemMapped` gets it mapped from that stream (`pcore::archiver::map_stream`, freed in the
//! `arc_ReleaseMemMapped` detour); nothing is decoded here. Otherwise the first request
//! of one of these names in a run reads the base file through the previous entry of the same kind (so a language
//! file of `localization.dll` is the base), writes the result to `mods\cache\qol\wide\<name>` and opens that file
//! (container NULL = file on disk); later requests open it directly. A picture already in `mods\cache\qol\wide\` from
//! an earlier run (a BMP of the expected size) is opened as it is. Anything else, or a failure, goes to the previous
//! entry unchanged. The base pictures are read once per run and kept.
use super::{current_layout, Layout};
use pcore::ffi::*;
use pcore::game::Base;
use pcore::hook::Plan;
use pcore::log;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// `push esi; mov esi,[esp+8]`: arc_CreateFile / arc_CreateMemMapped (or a jump of an earlier detour).
const PROLOGUE: [u8; 5] = [0x56, 0x8b, 0x74, 0x24, 0x08];
/// `push esi; mov esi,[esp+0Ch]`: cpr_OpenFile of the P3 build (container = 2nd argument).
const PROLOGUE_CPR: [u8; 5] = [0x56, 0x8b, 0x74, 0x24, 0x0c];
const MAX_PATH: usize = 260;

static CREATE_FILE: AtomicU32 = AtomicU32::new(0);
static MEM_MAPPED: AtomicU32 = AtomicU32::new(0);
static RELEASE_MAPPED: AtomicU32 = AtomicU32::new(0);
static CPR_OPEN: AtomicU32 = AtomicU32::new(0);
static FILE_LENGTH: AtomicU32 = AtomicU32::new(0);
static READ: AtomicU32 = AtomicU32::new(0);
static RELEASE_FILE: AtomicU32 = AtomicU32::new(0);

type CreateFile = unsafe extern "C" fn(u32, *const u8) -> u32;
type MemMapped = unsafe extern "C" fn(u32, *const u8, *mut u32, *mut u32) -> u32;
type CprOpen = unsafe extern "C" fn(*const u8, u32) -> u32;
type FileLength = unsafe extern "C" fn(u32) -> i32;
type Read = unsafe extern "C" fn(u32, *mut u8, i32) -> i32;
type ReleaseFile = unsafe extern "C" fn(u32) -> u32;
type CreateContainerEx = unsafe extern "C" fn(*const u8, u32) -> u32;
type AppendArchive = unsafe extern "C" fn(u32, *const u8) -> u32;
type ReleaseContainer = unsafe extern "C" fn(u32);

struct Cache {
    /// ANSI `<game>\mods\cache\qol\wide\`.
    dir_ansi: Vec<u8>,
    dir: PathBuf,
    /// Lower-case relative name -> NUL-terminated ANSI path (None = making it failed, original file used).
    made: HashMap<Vec<u8>, Option<Vec<u8>>>,
    /// Archiver container of `mods\qol.cpr` (0 = none).
    container: u32,
    /// Lower-case relative name (`images\wide\...`) -> NUL-terminated entry name in [`Cache::container`].
    packed: HashMap<Vec<u8>, Vec<u8>>,
    /// Keys of the LZ entries of `packed`, which the archiver opens only as a stream.
    lz: HashSet<Vec<u8>>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

pub fn install(p: &mut Plan, base: Base) -> Result<(), String> {
    let mut buf = [0u8; MAX_PATH];
    let len = unsafe { GetModuleFileNameA(core::ptr::null_mut(), buf.as_mut_ptr(), MAX_PATH as u32) } as usize;
    let exe = &buf[..len.min(MAX_PATH)];
    let game = exe.iter().rposition(|&c| c == b'\\').map(|i| &exe[..=i]).ok_or("no game folder")?;
    let mut dir_ansi = game.to_vec();
    dir_ansi.extend_from_slice(pcore::paths::CACHE_ANSI);
    dir_ansi.extend_from_slice(b"qol\\wide\\");
    let mods = pcore::paths::mods_dir().ok_or("no mods folder")?;
    let dir = pcore::paths::cache_dir().ok_or("no mods folder")?.join("qol").join("wide");
    let mut archive_ansi = game.to_vec();
    archive_ansi.extend_from_slice(b"mods\\qol.cpr\0");

    let module = unsafe { GetModuleHandleW(pcore::wide("archiver.dll".as_ref()).as_ptr()) };
    if module.is_null() {
        return Err("archiver.dll not loaded".into());
    }
    let export = |name: &str| -> Result<u32, String> {
        let z = format!("{name}\0");
        let at = unsafe { GetProcAddress(module, z.as_ptr()) } as usize as u32;
        if at == 0 {
            Err(format!("archiver.dll has no {name}"))
        } else {
            Ok(at)
        }
    };
    FILE_LENGTH.store(export("arc_FileLength")?, Ordering::Relaxed);
    READ.store(export("arc_Read")?, Ordering::Relaxed);
    RELEASE_FILE.store(export("arc_ReleaseFile")?, Ordering::Relaxed);
    let t = p.detour(export("arc_CreateFile")?, &PROLOGUE, create_file as *const () as usize as u32)?;
    CREATE_FILE.store(t, Ordering::Relaxed);
    let t = p.detour(export("arc_CreateMemMapped")?, &PROLOGUE, mem_mapped as *const () as usize as u32)?;
    MEM_MAPPED.store(t, Ordering::Relaxed);
    let cpr = export("cpr_OpenFile")?;
    // Own body only in the original P3 build; elsewhere it calls the detoured `arc_CreateFile` export.
    if p.check(cpr, &PROLOGUE_CPR).is_ok() {
        let t = p.detour(cpr, &PROLOGUE_CPR, cpr_open as *const () as usize as u32)?;
        CPR_OPEN.store(t, Ordering::Relaxed);
    }
    let archive = mods.join("qol.cpr");
    let (container, entries) = if archive.is_file() {
        match packed(&archive, base).and_then(|e| Ok((open_container(&archive_ansi, &export)?, e))) {
            Ok((c, e)) => {
                let lz = e.values().filter(|e| e.kind == cpr::LZ).count();
                let note = if lz > 0 { format!(", {lz} LZ (archiver streams)") } else { String::new() };
                log::write("qol", &format!("widescreen: {} pictures in qol.cpr{note}", e.len()));
                (c, e)
            }
            Err(e) => {
                log::write("qol", &format!("widescreen: qol.cpr skipped ({e}), pictures made at run time"));
                (0, HashMap::new())
            }
        }
    } else {
        (0, HashMap::new())
    };
    let lz: HashSet<Vec<u8>> = entries.iter().filter(|(_, e)| e.kind == cpr::LZ).map(|(k, _)| k.clone()).collect();
    if !lz.is_empty() {
        let release = export("arc_ReleaseMemMapped")?;
        let t = p.detour(release, &pcore::archiver::RELEASE_PROLOGUE, release_mapped as *const () as usize as u32)?;
        RELEASE_MAPPED.store(t, Ordering::Relaxed);
    }
    let packed = entries
        .into_iter()
        .map(|(k, e)| {
            let mut entry = e.name;
            entry.push(0);
            (k, entry)
        })
        .collect();
    *CACHE.lock().map_err(|_| "cache lock")? =
        Some(Cache { dir_ansi, dir, made: HashMap::new(), container, packed, lz });
    Ok(())
}

/// Pictures of `base` in the archive at `path`: key (`images\wide\...`, lower case) -> entry.
fn packed(path: &std::path::Path, base: Base) -> Result<HashMap<Vec<u8>, cpr::Entry>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let prefix = format!("{}\\", base.dir()).into_bytes();
    let mut out = HashMap::new();
    for e in cpr::index(&mut f).map_err(|e| e.to_string())? {
        let name: Vec<u8> = e.name.iter().map(|&c| if c == b'/' { b'\\' } else { c.to_ascii_lowercase() }).collect();
        let Some(key) = name.strip_prefix(prefix.as_slice()).filter(|k| k.starts_with(b"images\\wide\\")) else {
            continue;
        };
        if name.len() < MAX_PATH {
            out.insert(key.to_vec(), e);
        }
    }
    if out.is_empty() {
        return Err(format!("no {} pictures", base.dir()));
    }
    Ok(out)
}

/// Container with only the archive at `path` (ANSI, NUL-terminated).
fn open_container(path: &[u8], export: &dyn Fn(&str) -> Result<u32, String>) -> Result<u32, String> {
    if path.len() > MAX_PATH {
        return Err("path too long".into());
    }
    unsafe {
        let create: CreateContainerEx = core::mem::transmute(export("arc_CreateContainerEx")? as usize);
        let append: AppendArchive = core::mem::transmute(export("arc_AppendArchive")? as usize);
        let release: ReleaseContainer = core::mem::transmute(export("arc_ReleaseContainer")? as usize);
        let c = create(path.as_ptr(), 0);
        if c == 0 {
            return Err("arc_CreateContainerEx failed".into());
        }
        if append(c, path.as_ptr()) == 0 {
            release(c);
            return Err("archiver.dll did not open it".into());
        }
        Ok(c)
    }
}

/// How a file was asked for: through `arc_CreateFile` / `arc_CreateMemMapped` or `cpr_OpenFile` (container).
#[derive(Clone, Copy)]
enum Via {
    Arc(u32),
    Cpr(u32),
}

unsafe extern "C" fn cpr_open(name: *const u8, container: u32) -> u32 {
    let orig: CprOpen = core::mem::transmute(CPR_OPEN.load(Ordering::Relaxed) as usize);
    if let Some((c, path, _)) = file_for(Via::Cpr(container), name) {
        let f = orig(path.as_ptr(), c);
        if f != 0 {
            return f;
        }
    }
    orig(name, container)
}

unsafe extern "C" fn create_file(container: u32, name: *const u8) -> u32 {
    let orig: CreateFile = core::mem::transmute(CREATE_FILE.load(Ordering::Relaxed) as usize);
    if let Some((c, path, _)) = file_for(Via::Arc(container), name) {
        let f = orig(c, path.as_ptr());
        if f != 0 {
            return f;
        }
    }
    orig(container, name)
}

unsafe extern "C" fn mem_mapped(container: u32, name: *const u8, ptr: *mut u32, len: *mut u32) -> u32 {
    let orig: MemMapped = core::mem::transmute(MEM_MAPPED.load(Ordering::Relaxed) as usize);
    if let Some((c, path, stream)) = file_for(Via::Arc(container), name) {
        let m = if stream {
            let create: CreateFile = core::mem::transmute(CREATE_FILE.load(Ordering::Relaxed) as usize);
            pcore::archiver::map_stream(create, c, path.as_ptr(), ptr, len)
        } else {
            orig(c, path.as_ptr(), ptr, len)
        };
        if m != 0 {
            return m;
        }
    }
    orig(container, name, ptr, len)
}

/// `arc_ReleaseMemMapped` (LZ entries in `mods\qol.cpr`): frees a mapping of [`mem_mapped`] made from a stream,
/// passes any other on.
unsafe extern "C" fn release_mapped(container: u32, handle: u32) -> u32 {
    if pcore::archiver::unmap_stream(handle) {
        return 1;
    }
    let orig: pcore::archiver::ReleaseMemMapped = core::mem::transmute(RELEASE_MAPPED.load(Ordering::Relaxed) as usize);
    orig(container, handle)
}

enum Kind {
    Textures,
    ScreenGame,
    AccelMap,
    ScrollMaps,
    Top(u32),
    Carv(u32),
    Map(u32, u32),
}

impl Kind {
    fn picture(&self) -> bool {
        matches!(self, Kind::Top(_) | Kind::Carv(_) | Kind::Map(..))
    }
}

/// Lower-case relative name with `\` separators (`.\` prefixes dropped); None = absolute or empty.
unsafe fn key_of(name: *const u8) -> Option<Vec<u8>> {
    if name.is_null() {
        return None;
    }
    let mut s = core::ffi::CStr::from_ptr(name.cast()).to_bytes();
    while s.starts_with(b".\\") || s.starts_with(b"./") {
        s = &s[2..];
    }
    if s.is_empty() || s[0] == b'\\' || s[0] == b'/' || s.contains(&b':') {
        return None;
    }
    Some(s.iter().map(|&c| if c == b'/' { b'\\' } else { c.to_ascii_lowercase() }).collect())
}

fn kind(key: &[u8], l: &Layout) -> Option<Kind> {
    match key {
        b"scripts\\textures.ini" => return Some(Kind::Textures),
        b"scripts\\screengame.ini" => return Some(Kind::ScreenGame),
        b"scripts\\accelmap.ini" => return Some(Kind::AccelMap),
        b"scripts\\scrollmaps.ini" => return Some(Kind::ScrollMaps),
        _ => {}
    }
    let s = core::str::from_utf8(key.strip_prefix(b"images\\wide\\")?).ok()?.strip_suffix(".bmp")?;
    if let Some(w) = s.strip_prefix("top_").and_then(|n| n.parse().ok()).filter(|w| l.widths.contains(w)) {
        return Some(Kind::Top(w));
    }
    if let Some(h) = s.strip_prefix("carv_").and_then(|n| n.parse().ok()).filter(|h| l.heights.contains(h)) {
        return Some(Kind::Carv(h));
    }
    let (w, h) = s.strip_prefix("map_")?.split_once('x')?;
    let m = (w.parse().ok()?, h.parse().ok()?);
    l.maps.contains(&m).then_some(Kind::Map(m.0, m.1))
}

/// Container and NUL-terminated name to open for `name`: the entry of `mods\qol.cpr`, else the made file
/// (container 0), made on the first request. The flag: an LZ entry, which the archiver opens only as a stream, to be
/// mapped by `pcore::archiver::map_stream`.
unsafe fn file_for(via: Via, name: *const u8) -> Option<(u32, Vec<u8>, bool)> {
    let key = key_of(name)?;
    let l = current_layout();
    let k = kind(&key, l)?;
    let mut guard = CACHE.lock().ok()?;
    let cache = guard.as_mut()?;
    if let Some(entry) = cache.packed.get(&key) {
        return Some((cache.container, entry.clone(), cache.lz.contains(&key)));
    }
    let disk = |p: Option<Vec<u8>>| p.map(|p| (0, p, false));
    if let Some(done) = cache.made.get(&key) {
        return disk(done.clone());
    }
    let res = if !k.picture() {
        make(via, name, &k, l).and_then(|data| cache.store(&key, &data))
    } else if let Some(path) = cache.cached(&key, &k) {
        Ok(path)
    } else {
        let start = Instant::now();
        let res = picture(via, &k).and_then(|b| cache.store(&key, &b.encode()));
        if res.is_ok() {
            let ms = start.elapsed().as_millis();
            log::write("qol", &format!("widescreen: {} made in {ms} ms", String::from_utf8_lossy(&key)));
        }
        res
    };
    let out = done(&key, res);
    cache.made.insert(key, out.clone());
    disk(out)
}

const TOP_SOURCE: &[u8] = b"images/HauptscreenA1280.bmp\0";
const CARV_SOURCE: &[u8] = b"images/HauptscreenE1280.bmp\0";
const MAP_SOURCE: &[u8] = b"images/Vollansichtskarte.bmp\0";

/// Base pictures read in this run (NUL-terminated name, picture).
static SOURCES: Mutex<Vec<(&'static [u8], Arc<Bmp>)>> = Mutex::new(Vec::new());

/// The base picture `name`, read through the previous archiver entry of `via` on its first use and kept.
unsafe fn source(via: Via, name: &'static [u8]) -> Result<Arc<Bmp>, String> {
    let mut s = SOURCES.lock().map_err(|_| "sources lock")?;
    if let Some((_, b)) = s.iter().find(|(n, _)| *n == name) {
        return Ok(b.clone());
    }
    let b = Arc::new(Bmp::parse(&read(via, name.as_ptr())?)?);
    s.push((name, b.clone()));
    Ok(b)
}

/// The picture of `k`, made from its base picture.
unsafe fn picture(via: Via, k: &Kind) -> Result<Bmp, String> {
    match *k {
        Kind::Top(w) => Ok(top_bar(&*source(via, TOP_SOURCE)?, w - 284)),
        Kind::Carv(h) => Ok(carving(&*source(via, CARV_SOURCE)?, h - 600)),
        Kind::Map(w, h) => resample_all(&*source(via, MAP_SOURCE)?, &[(w, h)])?.pop().ok_or_else(|| "no map".into()),
        _ => Err("not a picture".into()),
    }
}

impl Cache {
    /// `data` written to `mods\cache\qol\wide\<key>`; its NUL-terminated ANSI path.
    fn store(&self, key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
        let ansi = self.ansi(key)?;
        pcore::paths::write_file(&self.path(key), data)?;
        Ok(ansi)
    }

    /// The picture of `k` made by an earlier run: `mods\cache\qol\wide\<key>`, a whole 8-bit BMP of the size of `k`;
    /// its NUL-terminated ANSI path.
    fn cached(&self, key: &[u8], k: &Kind) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut f = std::fs::File::open(self.path(key)).ok()?;
        let mut head = [0u8; 30];
        f.read_exact(&mut head).ok()?;
        let u32at = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
        let (w, h) = (u32at(18), u32at(22));
        let size = match *k {
            Kind::Top(tw) => w == tw - 284,
            Kind::Carv(ch) => h == ch - 600,
            Kind::Map(mw, mh) => (w, h) == (mw, mh),
            _ => false,
        };
        let whole = f.metadata().ok()?.len() == u64::from(u32at(2));
        (head.starts_with(b"BM") && head[28] == 8 && size && whole).then(|| self.ansi(key).ok()).flatten()
    }

    fn path(&self, key: &[u8]) -> PathBuf {
        self.dir.join(String::from_utf8_lossy(key).as_ref())
    }

    /// NUL-terminated ANSI path of `mods\cache\qol\wide\<key>`.
    fn ansi(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        let mut ansi = self.dir_ansi.clone();
        ansi.extend_from_slice(key);
        if ansi.len() >= MAX_PATH {
            return Err("path too long".into());
        }
        ansi.push(0);
        Ok(ansi)
    }
}

/// The path of a made file, or None with the failure logged.
fn done(key: &[u8], res: Result<Vec<u8>, String>) -> Option<Vec<u8>> {
    match res {
        Ok(p) => Some(p),
        Err(e) => {
            log::write("qol", &format!("widescreen: {} not made ({e}), original file used", String::from_utf8_lossy(key)));
            None
        }
    }
}

/// Whole file through the previous archiver entry of `via`.
unsafe fn read(via: Via, name: *const u8) -> Result<Vec<u8>, String> {
    let length: FileLength = core::mem::transmute(FILE_LENGTH.load(Ordering::Relaxed) as usize);
    let read: Read = core::mem::transmute(READ.load(Ordering::Relaxed) as usize);
    let release: ReleaseFile = core::mem::transmute(RELEASE_FILE.load(Ordering::Relaxed) as usize);
    let what = || String::from_utf8_lossy(core::ffi::CStr::from_ptr(name.cast()).to_bytes()).into_owned();
    let f = match via {
        Via::Arc(c) => {
            let create: CreateFile = core::mem::transmute(CREATE_FILE.load(Ordering::Relaxed) as usize);
            create(c, name)
        }
        Via::Cpr(c) => {
            let open: CprOpen = core::mem::transmute(CPR_OPEN.load(Ordering::Relaxed) as usize);
            open(name, c)
        }
    };
    if f == 0 {
        return Err(format!("{} not found", what()));
    }
    let n = length(f);
    let mut v = vec![0u8; n.max(0) as usize];
    let got = if n > 0 { read(f, v.as_mut_ptr(), n) } else { n };
    release(f);
    if n <= 0 || got != n {
        return Err(format!("{} not read", what()));
    }
    Ok(v)
}

unsafe fn make(via: Via, name: *const u8, k: &Kind, l: &Layout) -> Result<Vec<u8>, String> {
    match *k {
        Kind::Textures => Ok(append(&read(via, name)?, &tex_lines(l))),
        Kind::ScreenGame => {
            let mut ids: Vec<u32> = l.widths.iter().map(|&w| top_of(l, w).tex_top).collect();
            ids.extend(l.heights.iter().map(|&h| carv_of(l, h).tex_carv));
            let base =
                texlist(&read(via, name)?, "TEXLIST0", &ids).ok_or("screenGame.ini: no [TEXLIST0] Count / IDs")?;
            Ok(append(&base, &screen_lines(l)))
        }
        Kind::AccelMap => Ok(append(&read(via, name)?, &accel_lines(l))),
        Kind::ScrollMaps => {
            let ids: Vec<u32> = (0..l.maps.len() as u32).map(|i| 301 + i).collect();
            texlist(&read(via, name)?, "TEXLIST30000", &ids).ok_or("scrollmaps.ini: no [TEXLIST30000] Count / IDs".into())
        }
        // Made by picture().
        Kind::Top(_) | Kind::Carv(_) | Kind::Map(..) => Err("picture".into()),
    }
}

fn top_of(l: &Layout, w: u32) -> &super::Preset {
    l.presets.iter().find(|p| p.w == w).expect("width of a preset")
}

fn carv_of(l: &Layout, h: u32) -> &super::Preset {
    l.presets.iter().find(|p| p.h == h).expect("height of a preset")
}

fn tex_lines(l: &Layout) -> Vec<String> {
    let mut v = Vec::new();
    for &w in &l.widths {
        let t = top_of(l, w).tex_top;
        v.extend([
            format!("[TEX{t}]"),
            format!("TextureFile=images/wide/top_{w}.bmp"),
            "UseAlpha=false".into(),
            "Count=1".into(),
            format!("OffsetNSize0=0 0 {} 42", w - 284),
            String::new(),
        ]);
    }
    for &h in &l.heights {
        let t = carv_of(l, h).tex_carv;
        v.extend([
            format!("[TEX{t}]"),
            format!("TextureFile=images/wide/carv_{h}.bmp"),
            "UseAlpha=false".into(),
            "Count=1".into(),
            format!("OffsetNSize0=0 0 284 {}", h - 600),
            String::new(),
        ]);
    }
    for (i, &(w, h)) in l.maps.iter().enumerate() {
        v.extend([
            format!("[TEX{}]", 301 + i),
            format!("TextureFile=images/wide/map_{w}x{h}.bmp"),
            "UseAlpha=false".into(),
            "Count=1".into(),
            format!("OffsetNSize0=0 0 {w} {h}"),
            String::new(),
        ]);
    }
    v
}

fn anim(id: u32, frame: String, timers: &str, pos: String) -> [String; 9] {
    [
        format!("[ANIM{id}]"),
        "Count=1".into(),
        "FrameCount0=1".into(),
        format!("Frame0={frame}"),
        "TimerCount=1".into(),
        format!("Timers=./scripts/{timers}"),
        "TimerIDs=0".into(),
        format!("Pos={pos}"),
        String::new(),
    ]
}

fn screen_lines(l: &Layout) -> Vec<String> {
    let mut v = Vec::new();
    for &w in &l.widths {
        let p = top_of(l, w);
        v.extend(anim(p.anim_top, format!("{} 0 0 0 0 {} 42 0", p.tex_top, w - 284), "screenGame.ini", "0 0".into()));
    }
    for p in &l.presets {
        let frame = format!("{} 0 0 0 0 284 {} 0", p.tex_carv, p.h - 600);
        v.extend(anim(p.anim_carv, frame, "screenGame.ini", format!("{} 600", p.w - 284)));
    }
    v
}

fn accel_lines(l: &Layout) -> Vec<String> {
    let mut v = Vec::new();
    for p in &l.presets {
        v.extend([
            format!("[SCREEN{}]", p.accel),
            "Count=0".into(),
            format!("Size={} {}", p.w, p.h),
            "Type=normal".into(),
            format!("AnimBGID={}", p.accel),
            "FontID=2".into(),
            String::new(),
        ]);
        let frame = format!("{} 0 0 0 0 {} {} 0", p.map_tex, p.map_w, p.map_h);
        v.extend(anim(p.accel, frame, "accelMap.ini", format!("{} {}", p.map_x, p.map_y)));
    }
    v
}

/// Lines of an ini text (`\r\n` or `\n`), without line ends.
fn lines(t: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = t.split(|&c| c == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

fn header(line: &[u8]) -> Option<String> {
    let t = String::from_utf8_lossy(line);
    let t = t.trim();
    t.strip_prefix('[').and_then(|s| s.strip_suffix(']')).map(|s| s.trim().to_ascii_uppercase())
}

/// `base` without the sections that `extra` defines (a base that already has them, e.g. from an older build), then
/// one blank line and `extra`; `\r\n` line ends.
fn append(base: &[u8], extra: &[String]) -> Vec<u8> {
    let ours: HashSet<String> = extra.iter().filter_map(|s| header(s.as_bytes())).collect();
    let mut out = Vec::with_capacity(base.len() + extra.len() * 24);
    let mut skip = false;
    for line in lines(base) {
        if let Some(h) = header(line) {
            skip = ours.contains(&h);
        }
        if !skip {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    while out.ends_with(b"\r\n\r\n") {
        out.truncate(out.len() - 2);
    }
    if !out.is_empty() && !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    for s in extra {
        out.extend_from_slice(s.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Section `sect` (upper case, e.g. `TEXLIST0` of screenGame.ini): `ids` added to `IDs=` (those not listed yet),
/// `Count=` = number of ids.
fn texlist(base: &[u8], sect: &str, ids: &[u32]) -> Option<Vec<u8>> {
    let ls = lines(base);
    let start = ls.iter().position(|l| header(l).as_deref() == Some(sect))?;
    let end = ls[start + 1..].iter().position(|l| header(l).is_some()).map_or(ls.len(), |i| start + 1 + i);
    let key = |l: &[u8], k: &[u8]| l.len() >= k.len() && l[..k.len()].eq_ignore_ascii_case(k);
    let ci = (start + 1..end).find(|&i| key(ls[i], b"count="))?;
    let ii = (start + 1..end).find(|&i| key(ls[i], b"ids="))?;
    let mut list: Vec<String> =
        String::from_utf8_lossy(&ls[ii][4..]).split_whitespace().map(str::to_string).collect();
    for id in ids {
        let s = id.to_string();
        if !list.contains(&s) {
            list.push(s);
        }
    }
    let count = format!("Count={}", list.len()).into_bytes();
    let idl = format!("IDs={}", list.join(" ")).into_bytes();
    let mut out = Vec::with_capacity(base.len() + ids.len() * 4);
    for (i, l) in ls.iter().enumerate() {
        let s: &[u8] = if i == ci {
            &count
        } else if i == ii {
            &idl
        } else {
            l
        };
        out.extend_from_slice(s);
        out.extend_from_slice(b"\r\n");
    }
    Some(out)
}

/// 8-bit BMP, top-down pixel rows.
struct Bmp {
    w: usize,
    h: usize,
    pal: Vec<u8>,
    px: Vec<u8>,
}

impl Bmp {
    fn parse(b: &[u8]) -> Result<Bmp, String> {
        let u16at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
        let u32at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
        if b.get(..2) != Some(b"BM") || u16at(28) != Some(8) || u32at(30) != Some(0) {
            return Err("not an 8-bit BMP".into());
        }
        let bad = || "broken BMP".to_string();
        let off = u32at(10).ok_or_else(bad)? as usize;
        let w = u32at(18).ok_or_else(bad)? as i32;
        let h0 = u32at(22).ok_or_else(bad)? as i32;
        let pal_at = 14 + u32at(14).ok_or_else(bad)? as usize;
        if w <= 0 || h0 == 0 || pal_at > off {
            return Err(bad());
        }
        let (w, h) = (w as usize, h0.unsigned_abs() as usize);
        let stride = (w + 3) & !3;
        if b.len() < off + stride * h {
            return Err(bad());
        }
        let mut px = vec![0u8; w * h];
        for y in 0..h {
            let sy = if h0 > 0 { h - 1 - y } else { y };
            px[y * w..y * w + w].copy_from_slice(&b[off + sy * stride..off + sy * stride + w]);
        }
        Ok(Bmp { w, h, pal: b[pal_at..off].to_vec(), px })
    }

    fn encode(&self) -> Vec<u8> {
        let stride = (self.w + 3) & !3;
        let off = 54 + self.pal.len();
        let size = off + stride * self.h;
        let mut b = vec![0u8; size];
        b[..2].copy_from_slice(b"BM");
        b[2..6].copy_from_slice(&(size as u32).to_le_bytes());
        b[10..14].copy_from_slice(&(off as u32).to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&(self.w as i32).to_le_bytes());
        b[22..26].copy_from_slice(&(self.h as i32).to_le_bytes());
        b[26..28].copy_from_slice(&1u16.to_le_bytes());
        b[28..30].copy_from_slice(&8u16.to_le_bytes());
        b[34..38].copy_from_slice(&((stride * self.h) as u32).to_le_bytes());
        b[46..50].copy_from_slice(&((self.pal.len() / 4) as u32).to_le_bytes());
        b[54..off].copy_from_slice(&self.pal);
        for y in 0..self.h {
            let o = off + (self.h - 1 - y) * stride;
            b[o..o + self.w].copy_from_slice(&self.px[y * self.w..y * self.w + self.w]);
        }
        b
    }
}

/// Top bar: both 16 px end caps kept, the inner part repeated.
fn top_bar(a: &Bmp, nw: u32) -> Bmp {
    const CAP: usize = 16;
    let nw = nw as usize;
    let inner = a.w - 2 * CAP;
    let mut px = vec![0u8; nw * a.h];
    for y in 0..a.h {
        for x in 0..nw {
            let sx = if x < CAP {
                x
            } else if x >= nw - CAP {
                a.w - (nw - x)
            } else {
                CAP + (x - CAP) % inner
            };
            px[y * nw + x] = a.px[y * a.w + sx];
        }
    }
    Bmp { w: nw, h: a.h, pal: a.pal.clone(), px }
}

/// Carving: n stacked panels (n = round(h / source height)); each keeps its 30 px top / bottom moldings, the middle
/// is cropped around the centre (shorter) or stretched (taller).
fn carving(e: &Bmp, nh: u32) -> Bmp {
    const T: usize = 30;
    const B: usize = 30;
    let nh = nh as usize;
    let mid = e.h - T - B;
    let n = ((nh as f64 / e.h as f64).round() as usize).max(1);
    let mut px = vec![0u8; e.w * nh];
    let mut y0 = 0;
    for k in 0..n {
        let ph = ((nh * (k + 1)) as f64 / n as f64).round() as usize - y0;
        let pm = ph.saturating_sub(T + B);
        for y in 0..ph {
            let sy = if y < T {
                y
            } else if y >= ph - B {
                e.h - (ph - y)
            } else if pm <= mid {
                T + (mid - pm) / 2 + (y - T)
            } else {
                T + (y - T) * mid / pm
            };
            let d = (y0 + y) * e.w;
            px[d..d + e.w].copy_from_slice(&e.px[sy * e.w..sy * e.w + e.w]);
        }
        y0 += ph;
    }
    Bmp { w: e.w, h: nh, pal: e.pal.clone(), px }
}

/// Filter taps of one axis: per target pixel the first source pixel and the weights (tent filter, radius 1 source
/// pixel when enlarging, 1 target pixel when shrinking; normalized, clamped to the edges).
fn taps(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src as f32 / dst as f32;
    let r = ratio.max(1.0);
    (0..dst)
        .map(|d| {
            let c = (d as f32 + 0.5) * ratio - 0.5;
            let lo = ((c - r).floor() + 1.0).max(0.0) as usize;
            let hi = ((c + r).ceil() as usize).min(src);
            let lo = lo.min(hi.saturating_sub(1));
            let mut w: Vec<f32> = (lo..hi).map(|s| (1.0 - (s as f32 - c).abs() / r).max(0.0)).collect();
            let sum: f32 = w.iter().sum();
            if sum > 0.0 {
                w.iter_mut().for_each(|x| *x /= sum);
            } else {
                w = vec![1.0];
            }
            (lo, w)
        })
        .collect()
}

/// Output rows per job of [`resample_all`].
const BAND: usize = 32;

/// The 8-bit picture resized to every size of `sizes` at once, in bands of [`BAND`] rows spread over all cores:
/// filtered in RGB along x, then along y (separable tent filter of [`taps`]), each result mapped to the nearest
/// palette colour, looked up once per 6-bit-per-channel colour in a table shared by all sizes and threads.
fn resample_all(m: &Bmp, sizes: &[(u32, u32)]) -> Result<Vec<Bmp>, String> {
    let n = (m.pal.len() / 4).min(256);
    if n == 0 || m.w == 0 || m.h == 0 {
        return Err("no palette or empty picture".into());
    }
    if sizes.iter().any(|&(w, h)| w == 0 || h == 0) {
        return Err("empty size".into());
    }
    let rgb: Vec<[f32; 3]> = (0..n)
        .map(|i| {
            let p = &m.pal[4 * i..];
            [p[2] as f32, p[1] as f32, p[0] as f32]
        })
        .collect();
    let near: Vec<AtomicU16> = (0..1 << 18).map(|_| AtomicU16::new(u16::MAX)).collect();
    let taps: Vec<_> = sizes.iter().map(|&(w, h)| (taps(m.w, w as usize), taps(m.h, h as usize))).collect();
    let mut px: Vec<Vec<u8>> = sizes.iter().map(|&(w, h)| vec![0u8; w as usize * h as usize]).collect();
    // Largest sizes first (sizes are sorted), so the last jobs left are small ones.
    let mut jobs = Vec::new();
    for (i, p) in px.iter_mut().enumerate().rev() {
        let nw = sizes[i].0 as usize;
        for (b, out) in p.chunks_mut(nw * BAND).enumerate() {
            jobs.push((i, b * BAND, out));
        }
    }
    parallel(jobs, |(i, y0, out)| band(m, &rgb, &near, &taps[i].0, &taps[i].1, y0, out));
    Ok(sizes.iter().zip(px).map(|(&(w, h), px)| Bmp { w: w as usize, h: h as usize, pal: m.pal.clone(), px }).collect())
}

/// Rows `y0..` of one size into `out` (whole rows of `tx.len()` pixels): the source rows they need filtered along x
/// first, then each output row along y.
fn band(
    m: &Bmp,
    rgb: &[[f32; 3]],
    near: &[AtomicU16],
    tx: &[(usize, Vec<f32>)],
    ty: &[(usize, Vec<f32>)],
    y0: usize,
    out: &mut [u8],
) {
    let nw = tx.len();
    let rows = &ty[y0..y0 + out.len() / nw];
    let s0 = rows.iter().map(|r| r.0).min().unwrap_or(0);
    let s1 = rows.iter().map(|r| r.0 + r.1.len()).max().unwrap_or(s0);
    let mut hx = vec![[0f32; 3]; (s1 - s0) * nw];
    for (sy, dst) in (s0..s1).zip(hx.chunks_exact_mut(nw)) {
        let src = &m.px[sy * m.w..(sy + 1) * m.w];
        for (acc, (sx0, wx)) in dst.iter_mut().zip(tx) {
            let mut a = [0f32; 3];
            for (&s, &f) in src[*sx0..].iter().zip(wx) {
                let c = &rgb[(s as usize).min(rgb.len() - 1)];
                a[0] += c[0] * f;
                a[1] += c[1] * f;
                a[2] += c[2] * f;
            }
            *acc = a;
        }
    }
    let mut row = vec![[0f32; 3]; nw];
    for ((sy0, wy), dst) in rows.iter().zip(out.chunks_exact_mut(nw)) {
        row.fill([0.0; 3]);
        for (j, &f) in wy.iter().enumerate() {
            let src = &hx[(sy0 + j - s0) * nw..(sy0 + j - s0 + 1) * nw];
            for (acc, c) in row.iter_mut().zip(src) {
                acc[0] += c[0] * f;
                acc[1] += c[1] * f;
                acc[2] += c[2] * f;
            }
        }
        for (o, acc) in dst.iter_mut().zip(&row) {
            *o = nearest(acc, rgb, near);
        }
    }
}

/// Palette index nearest to an RGB colour, through the 6-bit-per-channel table `near` (u16::MAX = not looked up yet;
/// threads that look up the same colour store the same index).
fn nearest(acc: &[f32; 3], rgb: &[[f32; 3]], near: &[AtomicU16]) -> u8 {
    let q = |v: f32| (v.round().clamp(0.0, 255.0) as usize) >> 2;
    let key = q(acc[0]) << 12 | q(acc[1]) << 6 | q(acc[2]);
    let known = near[key].load(Ordering::Relaxed);
    if known != u16::MAX {
        return known as u8;
    }
    let c = [(key >> 12) * 4 + 2, (key >> 6 & 63) * 4 + 2, (key & 63) * 4 + 2].map(|v| v as f32);
    let (mut best, mut dist) = (0, f32::INFINITY);
    for (i, p) in rgb.iter().enumerate() {
        let d = (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2);
        if d < dist {
            (best, dist) = (i, d);
        }
    }
    near[key].store(best as u16, Ordering::Relaxed);
    best as u8
}

/// `f` on every job, on as many threads as the machine has logical cores (the calling thread one of them); results
/// in job order (None = not run, which does not happen: the calling thread works until the queue is empty).
fn parallel<T: Send, R: Send>(jobs: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<Option<R>> {
    let count = jobs.len();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(count.max(1));
    let queue = Mutex::new(jobs.into_iter().enumerate());
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..count).map(|_| None).collect());
    let work = || loop {
        let Some((i, job)) = queue.lock().ok().and_then(|mut q| q.next()) else { break };
        let r = f(job);
        if let Ok(mut v) = results.lock() {
            v[i] = Some(r);
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            // A thread that cannot be started leaves its jobs to the others.
            let _ = std::thread::Builder::new().spawn_scoped(s, work);
        }
        work();
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner())
}
