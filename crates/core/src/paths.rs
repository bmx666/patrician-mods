//! Game folder layout: `<game>\<exe>`, `<game>\mods\settings.ini`, `<game>\mods\loader.log`, `<game>\mods\*.dll`,
//! `<game>\mods\cache\`.
use crate::game::Base;
use std::path::PathBuf;

/// Folder of the running executable: the game folder for `winmm.dll` and the mods, the launcher's own folder (= game
/// folder) for `patrician-launcher.exe`.
pub fn game_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}

pub fn mods_dir() -> Option<PathBuf> {
    game_dir().map(|d| d.join("mods"))
}

/// `<game>\mods\localization\<lang>\<p2|p3>`: files of one language (`lang` = ISO 639-1 code) for one game.
pub fn localization_dir(lang: &str, base: Base) -> Option<PathBuf> {
    mods_dir().map(|d| d.join("localization").join(lang).join(base.dir()))
}

/// `<game>\mods\localization\<lang>.cpr`: archive of one language, both games (entries `p2\...`, `p3\...`).
pub fn localization_archive(lang: &str) -> Option<PathBuf> {
    mods_dir().map(|d| d.join("localization").join(format!("{lang}.cpr")))
}

/// `<game>\mods\cache`: files the mods make at run time (each one made again in every run that uses it; the folder
/// can be deleted).
pub fn cache_dir() -> Option<PathBuf> {
    mods_dir().map(|d| d.join("cache"))
}

/// [`cache_dir`] relative to the game folder, ANSI with the trailing `\`, for paths handed to the game's archiver.
pub const CACHE_ANSI: &[u8] = b"mods\\cache\\";

pub fn settings() -> Option<PathBuf> {
    mods_dir().map(|d| d.join("settings.ini"))
}

pub fn log_file() -> Option<PathBuf> {
    mods_dir().map(|d| d.join("loader.log"))
}

/// `data` written to the file `path`, its folders made first. No temporary file renamed into place: renames fail
/// under Wine on some drives (ERROR_NOT_SAME_DEVICE). A failed write removes the partial file.
pub fn write_file(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(path, data).map_err(|e| {
        let _ = std::fs::remove_file(path);
        format!("{}: {e}", path.display())
    })
}
