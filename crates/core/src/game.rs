//! Supported executables, told apart by PE TimeDateStamp + SizeOfImage.
use crate::pe::PeInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Game {
    /// Patrician II, GOG UK v1.1 (`Patrician 2.exe`).
    P2Gog,
    /// Patrician III, GOG 1.1 w10 (`Patrician3.exe`).
    P3Gog,
    /// Patrician III, Steam: same build as GOG inside a SteamStub wrapper; the stub decrypts the code before it jumps
    /// to the original entry point, so the mods load later (see [`Game::deferred_start`]).
    P3Steam,
}

/// Code base of a game: the patch addresses are the same for P3 GOG and Steam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    P2,
    P3,
}

impl Base {
    /// Folder of this game's files inside a language folder: `mods\localization\<lang>\<p2|p3>\`.
    pub fn dir(self) -> &'static str {
        match self {
            Base::P2 => "p2",
            Base::P3 => "p3",
        }
    }
}

impl Game {
    pub fn identify(info: &PeInfo) -> Option<Game> {
        match (info.timestamp, info.size_of_image) {
            (0x3f1f_b3a2, 0x003a_9000) => Some(Game::P2Gog),
            (0x3f54_4d3c, 0x002f_9000) => Some(Game::P3Gog),
            (0x3f54_4d3c, 0x0034_f000) => Some(Game::P3Steam),
            _ => None,
        }
    }

    pub fn base(self) -> Base {
        match self {
            Game::P2Gog => Base::P2,
            Game::P3Gog | Game::P3Steam => Base::P3,
        }
    }

    /// Import slot (VA) of the first API call of the C runtime start-up code (`GetVersion`) and the game code range.
    /// The SteamStub wrapper decrypts the code before it jumps there: the first call through this slot from inside the
    /// range is the earliest point where the code can be patched. `None`: the mods load at the entry point.
    pub fn deferred_start(self) -> Option<(u32, core::ops::Range<u32>)> {
        match self {
            Game::P3Steam => Some((0x0066_a124, 0x0040_1000..0x0066_a000)),
            Game::P2Gog | Game::P3Gog => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Game::P2Gog => "Patrician II (GOG)",
            Game::P3Gog => "Patrician III (GOG)",
            Game::P3Steam => "Patrician III (Steam)",
        }
    }
}

/// Executable names looked up by the launcher, in this order.
pub const EXE_NAMES: [&str; 2] = ["Patrician3.exe", "Patrician 2.exe"];
