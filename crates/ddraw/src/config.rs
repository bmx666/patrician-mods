//! `high_res.ini` `[display]` settings (spec/ddraw.md §4): parsing, the "game lays out its own screen" check and the
//! in-place save of size and mode. Parsing works on bytes (comments and other sections may hold any encoding); the
//! desktop size is a callback, so everything but [`desktop::size`] is host-testable.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplaySize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    Windowed,
    #[default]
    Borderless,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayConfig {
    pub size: DisplaySize,
    pub mode: DisplayMode,
    /// `max_fps`: `None` keeps the game's own 50 fps limiter; 0 removes it (presentation still waits for the vertical
    /// blank unless `vsync=0`); 10..=1000 sets the limiter's minimum frame time to the nearest millisecond.
    pub max_fps: Option<u32>,
    /// `vsync`: 1 (default) presents on the vertical blank; 0 presents at once (a composited window still shows at
    /// most one frame per refresh).
    pub vsync: bool,
    /// `show_fps=1` draws frame rate and frame times into the top-left corner.
    pub show_fps: bool,
    /// `exact_blend`: 1 (default) blends translucent draws through a copy of the target with the original integer
    /// formulas; 0 uses hardware blend states, at most one step apart, without the copies.
    pub exact_blend: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            size: DisplaySize::default(),
            mode: DisplayMode::Borderless,
            max_fps: None,
            vsync: true,
            show_fps: false,
            exact_blend: true,
        }
    }
}

/// The four sizes the renderer's own layout hooks support on the verified GOG / Steam executable.
pub fn is_supported_size(size: DisplaySize) -> bool {
    matches!((size.width, size.height), (1280, 1024) | (1600, 900) | (1920, 1080) | (2560, 1440))
}

/// Any size a game with its own wide-screen layout may request: 640x480 to 8192x8192.
pub fn is_valid_size(size: DisplaySize) -> bool {
    (640..=8192).contains(&size.width) && (480..=8192).contains(&size.height)
}

/// Lines as `std::getline` yields them: split on `\n`, no empty piece after a final `\n`.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let body = text.strip_suffix(b"\n").unwrap_or(text);
    body.split(|&b| b == b'\n').take(if text.is_empty() { 0 } else { usize::MAX })
}

fn trim(value: &[u8]) -> &[u8] {
    let is_space = |b: &u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
    let start = value.iter().position(|b| !is_space(b)).unwrap_or(value.len());
    let end = value.iter().rposition(|b| !is_space(b)).map_or(start, |i| i + 1);
    &value[start..end]
}

/// Decimal digits only (no sign, no spaces), within `u32`.
fn number(value: &[u8]) -> Option<u32> {
    if value.is_empty() {
        return None;
    }
    value.iter().try_fold(0u32, |n, &b| {
        if b.is_ascii_digit() { n.checked_mul(10)?.checked_add(u32::from(b - b'0')) } else { None }
    })
}

/// One significant line of an ini file.
enum Line<'a> {
    Skip,
    Section(bool),
    Entry { key: &'a [u8], value: &'a [u8] },
    Malformed,
}

fn classify(line: &[u8]) -> Line<'_> {
    let text = trim(line);
    match (text.first(), text.last()) {
        (None, _) | (Some(b';' | b'#'), _) => Line::Skip,
        (Some(b'['), Some(b']')) => Line::Section(text.eq_ignore_ascii_case(b"[display]")),
        _ => match text.iter().position(|&b| b == b'=') {
            Some(equal) => Line::Entry { key: trim(&text[..equal]), value: trim(&text[equal + 1..]) },
            None => Line::Malformed,
        },
    }
}

/// True when `[display]` width or height is 0 or missing: the executable lays out its own screen size, so the
/// renderer follows the size the game requests and installs no layout hooks. A malformed value counts as set.
pub fn size_from_game_text(text: &[u8]) -> bool {
    let (mut in_display, mut width, mut height) = (false, None, None);
    for line in lines(text) {
        match classify(line) {
            Line::Section(display) => in_display = display,
            Line::Entry { key, value } if in_display => {
                let target = if key.eq_ignore_ascii_case(b"width") {
                    &mut width
                } else if key.eq_ignore_ascii_case(b"height") {
                    &mut height
                } else {
                    continue;
                };
                *target = Some(number(value).unwrap_or(1));
            }
            _ => {}
        }
    }
    !matches!((width, height), (Some(w), Some(h)) if w != 0 && h != 0)
}

/// [`size_from_game_text`] of the file; a missing file counts as "from the game", an unreadable one as set (so
/// [`load`] reports it), an empty path as set.
pub fn size_from_game(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    match fs::read(path) {
        Ok(text) => size_from_game_text(&text),
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

/// `text`: the file contents, `None` when it does not exist. `game_size` set (a game with its own layout): every
/// valid size is accepted and `[display]` width / height are ignored; the size is then `game_size` when valid,
/// otherwise `desktop()`. Without the file and without a valid `game_size` the size is `desktop()`.
pub fn parse(
    text: Option<&[u8]>,
    game_size: Option<DisplaySize>,
    desktop: impl FnOnce() -> Option<DisplaySize>,
) -> Result<DisplayConfig, String> {
    let desktop_size = || desktop().ok_or_else(|| "Cannot determine the window's display resolution".to_owned());
    let any_size = game_size.is_some();
    let valid_game_size = game_size.filter(|&size| is_valid_size(size));
    let mut config = DisplayConfig::default();
    match text {
        None => config.size = match valid_game_size {
            Some(size) => size,
            None => desktop_size()?,
        },
        Some(text) => {
            let has_size = parse_text(text, &mut config)?;
            if let Some(size) = valid_game_size {
                config.size = size;
            } else if any_size {
                config.size = desktop_size()?;
            } else if !has_size {
                return Err("high_res.ini requires [display] width and height".to_owned());
            }
        }
    }
    let accepted = if any_size { is_valid_size(config.size) } else { is_supported_size(config.size) };
    if !accepted {
        return Err(format!("Unsupported display resolution {}x{}", config.size.width, config.size.height));
    }
    Ok(config)
}

fn flag(value: &[u8]) -> Option<u32> {
    match value {
        b"0" => Some(0),
        b"1" => Some(1),
        _ => None,
    }
}

/// Fills `config` (all but the size check) from the `[display]` section; returns whether width and height were given.
fn parse_text(text: &[u8], config: &mut DisplayConfig) -> Result<bool, String> {
    let (mut width, mut height, mut mode, mut max_fps) = (None, None, None, None);
    let (mut show_fps, mut vsync, mut exact_blend) = (None, None, None);
    let mut in_display = false;
    for (index, line) in lines(text).enumerate() {
        let fail = |what: &str| format!("high_res.ini line {}: {what}", index + 1);
        let (key, value) = match classify(line) {
            Line::Skip => continue,
            Line::Section(display) => {
                in_display = display;
                continue;
            }
            _ if !in_display => continue,
            Line::Malformed => return Err(fail("expected key=value")),
            Line::Entry { key, value } => (key, value),
        };
        let integer = || number(value).ok_or("expected a positive integer");
        let (slot, parsed): (&mut Option<u32>, Result<u32, &str>) = match key.to_ascii_lowercase().as_slice() {
            b"width" => (&mut width, integer()),
            b"height" => (&mut height, integer()),
            b"mode" if value.eq_ignore_ascii_case(b"windowed") => (&mut mode, Ok(0)),
            b"mode" if value.eq_ignore_ascii_case(b"borderless") => (&mut mode, Ok(1)),
            b"mode" => (&mut mode, Err("mode must be windowed or borderless")),
            b"max_fps" => (
                &mut max_fps,
                number(value)
                    .filter(|&fps| fps == 0 || (10..=1000).contains(&fps))
                    .ok_or("max_fps must be 0 or 10 to 1000"),
            ),
            b"show_fps" => (&mut show_fps, flag(value).ok_or("show_fps must be 0 or 1")),
            b"vsync" => (&mut vsync, flag(value).ok_or("vsync must be 0 or 1")),
            b"exact_blend" => (&mut exact_blend, flag(value).ok_or("exact_blend must be 0 or 1")),
            _ => return Err(fail("unknown display setting")),
        };
        if slot.is_some() {
            return Err(fail("duplicate setting"));
        }
        *slot = Some(parsed.map_err(fail)?);
    }
    config.size = DisplaySize { width: width.unwrap_or(0), height: height.unwrap_or(0) };
    config.mode = if mode == Some(0) { DisplayMode::Windowed } else { DisplayMode::Borderless };
    config.max_fps = max_fps;
    config.show_fps = show_fps == Some(1);
    config.vsync = vsync != Some(0);
    config.exact_blend = exact_blend != Some(0);
    Ok(width.is_some() && height.is_some())
}

/// [`parse`] of the file at `path` (missing file: `None`).
pub fn load(
    path: &Path,
    game_size: Option<DisplaySize>,
    desktop: impl FnOnce() -> Option<DisplaySize>,
) -> Result<DisplayConfig, String> {
    match fs::read(path) {
        Ok(text) => parse(Some(text.as_slice()), game_size, desktop),
        Err(e) if e.kind() == ErrorKind::NotFound => parse(None, game_size, desktop),
        Err(e) => Err(format!("Cannot read high_res.ini: {e}")),
    }
}

/// `existing` with `[display]` width, height and mode replaced in place (missing keys inserted at the end of the
/// section, a missing section appended); every other line kept byte for byte. Lines end in CRLF.
pub fn updated_text(existing: &[u8], size: DisplaySize, mode: DisplayMode) -> Vec<u8> {
    let mut rows: Vec<Vec<u8>> =
        lines(existing).map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec()).collect();
    let width_line = format!("width={}", size.width).into_bytes();
    let height_line = format!("height={}", size.height).into_bytes();
    let mode_line =
        format!("mode={}", if mode == DisplayMode::Windowed { "windowed" } else { "borderless" }).into_bytes();
    let (mut section_end, mut found_display, mut in_display) = (rows.len(), false, false);
    let (mut found_width, mut found_height, mut found_mode) = (false, false, false);
    for (i, line) in rows.iter_mut().enumerate() {
        let replacement = match classify(line) {
            Line::Section(_) if in_display => {
                section_end = i;
                break;
            }
            Line::Section(display) => {
                in_display = display;
                found_display |= display;
                continue;
            }
            Line::Entry { key, .. } if in_display => {
                if key.eq_ignore_ascii_case(b"width") {
                    found_width = true;
                    &width_line
                } else if key.eq_ignore_ascii_case(b"height") {
                    found_height = true;
                    &height_line
                } else if key.eq_ignore_ascii_case(b"mode") {
                    found_mode = true;
                    &mode_line
                } else {
                    continue;
                }
            }
            _ => continue,
        };
        line.clone_from(replacement);
    }
    if found_display {
        let missing = [(found_width, width_line), (found_height, height_line), (found_mode, mode_line)];
        let inserted: Vec<_> = missing.into_iter().filter(|(found, _)| !found).map(|(_, line)| line).collect();
        rows.splice(section_end..section_end, inserted);
    } else {
        if rows.last().is_some_and(|line| !line.is_empty()) {
            rows.push(Vec::new());
        }
        rows.extend([b"[display]".to_vec(), width_line, height_line, mode_line]);
    }
    rows.into_iter().flat_map(|line| line.into_iter().chain(*b"\r\n")).collect()
}

/// Writes [`updated_text`] of the file at `path` (missing: empty) through a unique temporary file in the same folder,
/// flushed, then renamed over `path`. Only the four supported sizes are saved; on any failure `path` is unchanged.
pub fn save(path: &Path, size: DisplaySize, mode: DisplayMode) -> Result<(), String> {
    if path.as_os_str().is_empty() || !is_supported_size(size) {
        return Err("Cannot save unsupported display configuration".to_owned());
    }
    let existing = match fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("Cannot read high_res.ini before saving: {e}")),
    };
    let contents = updated_text(&existing, size, mode);
    let (temporary, mut file) = create_temporary(path)?;
    let written = file.write_all(&contents).and_then(|()| file.sync_all());
    drop(file);
    let result = match written {
        Err(e) => Err(format!("Cannot write temporary high_res.ini: {e}")),
        Ok(()) => fs::rename(&temporary, path).map_err(|e| format!("Cannot atomically replace high_res.ini: {e}")),
    };
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `<path>.tmp.<process id>.<attempt>`, created new (32 attempts), not shared, marked temporary on Windows.
fn create_temporary(path: &Path) -> Result<(PathBuf, fs::File), String> {
    for attempt in 0..32 {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".tmp.{}.{attempt}", std::process::id()));
        let temporary = PathBuf::from(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
            options.share_mode(0).attributes(FILE_ATTRIBUTE_TEMPORARY);
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Cannot create temporary high_res.ini: {e}")),
        }
    }
    Err("Cannot create a unique temporary high_res.ini".to_owned())
}

/// Size of the display that holds a window (Windows).
#[cfg(windows)]
#[allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]
pub mod desktop {
    use super::DisplaySize;
    use std::ffi::c_void;

    type HWND = *mut c_void;
    type HMONITOR = *mut c_void;

    #[repr(C)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MONITORINFOEXW {
        cbSize: u32,
        rcMonitor: RECT,
        rcWork: RECT,
        dwFlags: u32,
        szDevice: [u16; 32],
    }

    /// `DEVMODEW` (220 bytes): `dmSize` at 68, `dmPelsWidth` at 172, `dmPelsHeight` at 176.
    #[repr(C, align(4))]
    struct DEVMODEW([u8; 220]);

    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(window: HWND) -> i32;
        fn MonitorFromWindow(window: HWND, flags: u32) -> HMONITOR;
        // `info`: untyped, so every declaration in the crate matches (MONITORINFO or MONITORINFOEXW).
        fn GetMonitorInfoW(monitor: HMONITOR, info: *mut c_void) -> i32;
        fn EnumDisplaySettingsW(device: *const u16, mode: u32, devmode: *mut DEVMODEW) -> i32;
    }

    /// Current display mode of the monitor nearest to `window`; `None` for a null or destroyed window or a failed
    /// query.
    pub fn size(window: HWND) -> Option<DisplaySize> {
        // SAFETY: plain Win32 queries on caller-owned, correctly sized out structures.
        unsafe {
            if window.is_null() || IsWindow(window) == 0 {
                return None;
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()) == 0 {
                return None;
            }
            let mut mode = DEVMODEW([0; 220]);
            mode.0[68..70].copy_from_slice(&220u16.to_le_bytes());
            if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
                return None;
            }
            let field = |offset: usize| u32::from_le_bytes(mode.0[offset..offset + 4].try_into().unwrap());
            Some(DisplaySize { width: field(172), height: field(176) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn size(width: u32, height: u32) -> DisplaySize {
        DisplaySize { width, height }
    }

    fn read(text: &str) -> Result<DisplayConfig, String> {
        parse(Some(text.as_bytes()), None, || Some(size(1920, 1080)))
    }

    #[test]
    fn supported_sizes_default_borderless() {
        for (w, h) in [(1280, 1024), (1600, 900), (1920, 1080), (2560, 1440)] {
            let config = read(&format!("[display]\nwidth={w}\nheight={h}\n")).unwrap();
            assert_eq!(config.size, size(w, h));
            assert_eq!(config.mode, DisplayMode::Borderless);
            assert_eq!((config.max_fps, config.show_fps, config.vsync, config.exact_blend), (None, false, true, true));
        }
        let config = read("; c\r\n[Other]\r\nx\r\n[DISPLAY]\r\n Width = 1600 \r\nHEIGHT=900\r\nmode=Windowed\r\n").unwrap();
        assert_eq!((config.size, config.mode), (size(1600, 900), DisplayMode::Windowed));
    }

    #[test]
    fn invalid_files_rejected() {
        for body in [
            "width=800\nheight=600\n",
            "width=1024\nheight=768\n",
            "width=1920\n",
            "width=1920\nheight=1081\n",
            "width=1920\nwidth=1920\nheight=1080\n",
            "width=1920x\nheight=1080\n",
            "width=+1920\nheight=1080\n",
            "width=99999999999\nheight=1080\n",
            "width=1920\nheight=1080\nextra=1\n",
            "width 1920\nheight=1080\n",
            "width=\nheight=1080\n",
            "width=1920\nheight=1080\nmode=fullscreen\n",
            "width=1920\nheight=1080\nmode=windowed\nmode=borderless\n",
            "width=1920\nheight=1080\nmax_fps=5\n",
            "width=1920\nheight=1080\nmax_fps=1001\n",
            "width=1920\nheight=1080\nmax_fps=\n",
            "width=1920\nheight=1080\nshow_fps=yes\n",
            "width=1920\nheight=1080\nshow_fps=1\nshow_fps=0\n",
            "width=1920\nheight=1080\nmax_fps=60\nmax_fps=60\n",
            "width=1920\nheight=1080\nvsync=2\n",
            "width=1920\nheight=1080\nvsync=\n",
            "width=1920\nheight=1080\nvsync=0\nvsync=0\n",
            "width=1920\nheight=1080\nexact_blend=on\n",
        ] {
            assert!(read(&format!("[display]\n{body}")).is_err(), "{body:?}");
        }
        assert_eq!(read("[display]\nwidth=1920\nwidth=x\n").unwrap_err(), "high_res.ini line 3: duplicate setting");
        assert_eq!(read("[display]\nwidth=1920\nheight=1080\n").map(|c| c.size), Ok(size(1920, 1080)));
        assert_eq!(read("[other]\nnot an entry\n[display]\nwidth=1920\nheight=1080\n").map(|c| c.size), Ok(size(1920, 1080)));
    }

    #[test]
    fn flags_and_frame_limit() {
        let base = "[display]\nwidth=1920\nheight=1080\n";
        assert!(!read(&format!("{base}vsync=0\n")).unwrap().vsync);
        assert!(read(&format!("{base}vsync=1\n")).unwrap().vsync);
        assert!(read(&format!("{base}show_fps=1\n")).unwrap().show_fps);
        assert!(!read(&format!("{base}exact_blend=0\n")).unwrap().exact_blend);
        for fps in [0, 10, 144, 1000] {
            assert_eq!(read(&format!("{base}max_fps={fps}\n")).unwrap().max_fps, Some(fps));
        }
    }

    #[test]
    fn missing_file_and_game_size() {
        let desktop = || Some(size(2560, 1440));
        assert_eq!(parse(None, None, desktop).map(|c| c.size), Ok(size(2560, 1440)));
        assert!(parse(None, None, || None).is_err());
        assert!(parse(None, None, || Some(size(800, 600))).is_err());
        assert_eq!(parse(None, Some(size(1024, 768)), || None).map(|c| c.size), Ok(size(1024, 768)));
        // Game size: [display] width / height ignored and optional, other settings still read.
        let text = b"[display]\nwidth=0\nheight=0\nvsync=0\n".as_slice();
        let config = parse(Some(text), Some(size(3440, 1440)), || None).unwrap();
        assert_eq!((config.size, config.vsync), (size(3440, 1440), false));
        assert_eq!(parse(Some(b"[display]\n".as_slice()), Some(size(0, 0)), desktop).map(|c| c.size), Ok(size(2560, 1440)));
        assert!(parse(Some(b"[display]\n".as_slice()), Some(size(0, 0)), || Some(size(320, 200))).is_err());
        assert!(parse(Some(b"[display]\nmode=x\n".as_slice()), Some(size(1024, 768)), desktop).is_err());
    }

    #[test]
    fn size_from_game() {
        assert!(size_from_game_text(b""));
        assert!(size_from_game_text(b"[display]\nwidth=0\nheight=0\n"));
        assert!(size_from_game_text(b"[display]\nwidth=1920\n"));
        assert!(size_from_game_text(b"[other]\nwidth=1920\nheight=1080\n"));
        assert!(!size_from_game_text(b"[display]\nwidth=1920\nheight=1080\n"));
        assert!(!size_from_game_text(b"[display]\nwidth=abc\nheight=1080\n"));
        assert!(!size_from_game_text(b"[display]\nwidth=0\nwidth=1920\nheight=1080\n"));
    }

    #[test]
    fn update_preserves_other_lines() {
        let text = b"; keep this comment\n[other]\nvalue=preserved\n[display]\nwidth=1920\nheight=1080\nmode=windowed\n[tail]\nvalue=also preserved\n";
        assert_eq!(
            updated_text(text, size(2560, 1440), DisplayMode::Borderless),
            b"; keep this comment\r\n[other]\r\nvalue=preserved\r\n[display]\r\nwidth=2560\r\nheight=1440\r\nmode=borderless\r\n[tail]\r\nvalue=also preserved\r\n"
        );
        let updated = updated_text(b"[display]\nwidth=1920\nmax_fps=144\nvsync=0\n[tail]\n", size(2560, 1440), DisplayMode::Windowed);
        assert_eq!(updated, b"[display]\r\nwidth=2560\r\nmax_fps=144\r\nvsync=0\r\nheight=1440\r\nmode=windowed\r\n[tail]\r\n");
        let config = parse(Some(updated.as_slice()), None, || None).unwrap();
        assert_eq!((config.max_fps, config.vsync, config.mode), (Some(144), false, DisplayMode::Windowed));
        assert_eq!(
            updated_text(b"[other]\r\nx=1", size(1280, 1024), DisplayMode::Borderless),
            b"[other]\r\nx=1\r\n\r\n[display]\r\nwidth=1280\r\nheight=1024\r\nmode=borderless\r\n"
        );
        assert_eq!(
            updated_text(b"", size(1280, 1024), DisplayMode::Windowed),
            b"[display]\r\nwidth=1280\r\nheight=1024\r\nmode=windowed\r\n"
        );
    }

    #[test]
    fn save_round_trip() {
        let folder = std::env::temp_dir().join(format!("ddraw-config-test-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("high_res.ini");
        let _ = fs::remove_file(&path);
        save(&path, size(1920, 1080), DisplayMode::Windowed).unwrap();
        let saved = fs::read(&path).unwrap();
        assert_eq!(saved, b"[display]\r\nwidth=1920\r\nheight=1080\r\nmode=windowed\r\n");
        for (bad, mode) in [(size(1920, 1200), DisplayMode::Windowed), (size(800, 600), DisplayMode::Borderless)] {
            assert!(save(&path, bad, mode).is_err());
            assert_eq!(fs::read(&path).unwrap(), saved);
        }
        assert!(save(&folder.join("missing").join("high_res.ini"), size(1920, 1080), DisplayMode::Windowed).is_err());
        assert!(save(Path::new(""), size(1920, 1080), DisplayMode::Windowed).is_err());
        assert_eq!(load(&path, None, || None).map(|c| c.size), Ok(size(1920, 1080)));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "no temporary file left");
        fs::remove_dir_all(&folder).unwrap();
    }
}
