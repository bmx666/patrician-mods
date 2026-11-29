# Patrician mods

Quality-of-life mods, widescreen and translations for **Patrician II** (GOG) and **Patrician III** (GOG and Steam). The game files stay unchanged: everything is applied in memory when the game starts.

> **Early test version.** If something goes wrong, please [open an issue](https://github.com/bmx666/patrician-mods/issues) and attach `mods\loader.log` from the game folder.

[Install](#install) · [What you get](#what-you-get) · [Settings](#settings) · [Update or uninstall](#update-or-uninstall) · [Help](#help)

## Install

1. **Download the zip** from the [Releases page](https://github.com/bmx666/patrician-mods/releases).
2. **Extract it into the game folder**, next to `Patrician 2.exe` or `Patrician3.exe`.
3. **Start the game as usual.** The mods load automatically.

<details>
<summary>Playing on macOS, Linux or Steam Deck (Wine, CrossOver, Proton)?</summary>

Wine uses its own `winmm.dll` instead of the one from the zip. Either start the game with `patrician-launcher.exe`, or set the DLL override `winmm` to *native, builtin* (`winecfg` → Libraries, or `WINEDLLOVERRIDES="winmm=n,b"`).

</details>

<details>
<summary>Using the P3Modding modloader?</summary>

Both work together: `qol.dll` runs under the P3Modding modloader, and P3Modding mods also load through this package.

</details>

<details>
<summary>Which game versions are supported?</summary>

| Game | Status |
|---|---|
| Patrician II, GOG UK v1.1 | supported |
| Patrician III, GOG 1.1 | supported |
| Patrician III, Steam | supported |

Any other version is detected and left alone. The skipped features are listed in `mods\loader.log`.

</details>

The graphics renderer `ddraw_dll.dll` is not part of this package. Get it from [patrician-ddraw](https://github.com/bmx666/patrician-ddraw/releases) if you want it.

## What you get

- **Widescreen.** Play at your screen size, for example 1920×1080. The top bar and the fast-travel map fit the new width.
- **Your language.** Pick a flag at the top left of the main menu. Available: English, German, Danish, Norwegian, Swedish, Finnish, Estonian, Latvian, Lithuanian and Russian.
- **Better controls.** Scroll with W A S D. Change the game speed with `+` / `-` or with the buttons under the top bar.
- **More information.** The shipyard shows each ship's real speed in knots. The ship panel shows the current speed.
- **Fixes of original bugs.** Music no longer keeps playing for minutes after a track change. Building sounds no longer get stuck in the tutorial. Patrician II no longer loses the gulls and potters. In Patrician III, long menu items in a translated main menu now light up and react to the mouse over their whole width. Several smaller fixes are included.
- **Smooth play on Apple Silicon.** No more stutter on Macs with M-series chips and other ARM computers.

## Settings

Open `mods\settings.ini` in the game folder with Notepad, change the value and save the file. Every feature is on by default.

| What you want | What to put in `mods\settings.ini` |
|---|---|
| Choose the widescreen size | under `[display]`: `width=1920` and `height=1080`. Then select the third resolution in the game options. |
| Keep the original 1280×1024 | under `[display]`: `width=0` and `height=0` |
| Choose the language | under `[localization]`: `lang=ru` (or `en`, `de`, `sv`, …). The main menu flag does the same. |
| Turn off a single feature | under `[qol]`, set it to `0`: `wasd`, `speed_keys`, `speed_plate`, `ship_speed`, `shipyard_knots`, `widescreen` |
| Make building window texts easier or harder to read | under `[qol]`: `building_backdrop_opacity=86`, any whole percent from 0 to 100 (higher = less of the interior picture shows through). Delete the line for the original look: 51 % in Patrician II, 63 % in Patrician III. |
| Turn off the Apple Silicon speed-up | under `[nosmc]`: `enabled=0` |
| Turn off all mods | under `[loader]`: `enabled=0` |

You can also pick the widescreen size in the game: with the third resolution selected, the options step through 33 common sizes. Any width from 1026 to 4096 and height from 720 to 2400 works.

## Update or uninstall

**To update**, close the game and extract the new zip into the same folder. If you changed `mods\settings.ini`, save a copy first.

**To uninstall**, delete `winmm.dll`, `patrician-launcher.exe`, `Win32\Aacdec.asi` and the `mods` and `licenses` folders. Then restore the original `Win32\Mp3dec.asi` from the game installer.

## Help

**The main menu still has black bars. Is widescreen working?**

Menus keep their original size. Choose the third resolution in the game options, then start or load a game.

**Did the mods load?**

Open `mods\loader.log`. It is written at every start and lists the game, the loaded mods and every feature as `on` or `skipped`.

**Something looks wrong or the game crashed.**

[Open an issue](https://github.com/bmx666/patrician-mods/issues) and describe what you were doing. Attach `mods\loader.log` and, if possible, a screenshot.

<details>
<summary><strong>For advanced users</strong></summary>

### Test replacements in `optional\`

Not installed by default. To try one, back up the game's file and copy the replacement over it. To go back, restore the backup.

- **`optional\AIM.dll`** replaces the game's image decoder. It also reads PNG, scales pictures smoothly, and does not need the Apple Silicon fix. It also loads your own textures from `mods\textures\`: `mods\textures\images\town.png` replaces `images\town.bmp`. Settings are under `[aim]` in `mods\settings.ini`.
- **`optional\archiver.dll`** replaces the game's archive reader (`Archiver.dll` in Patrician II).

### Sound decoders

`Win32\Mp3dec.asi` replaces the game's MP3 decoder with a faster one. Without it, the game freezes on every music change on Apple Silicon. `Win32\Aacdec.asi` lets the game play `.aac` files wherever it asks for `.mp3`.

### Translations

Each language is one archive: `mods\localization\<lang>.cpr`. A loose file in `mods\localization\<lang>\p2\` or `...\p3\` overrides the file with the same name in the archive. Translated texts built into the game need the GOG version. Tutorial voice-over: see [voice/README.md](voice/README.md).

</details>

<details>
<summary><strong>For developers</strong></summary>

### Build

You'll need Rust 1.88 or newer with the target `i686-pc-windows-gnu`, [zig](https://ziglang.org), [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) and git LFS. Works on macOS, Linux and Windows.

```sh
rustup target add i686-pc-windows-gnu
cargo install --locked cargo-zigbuild
git lfs pull                 # resources/ is stored in git LFS
sh tools/unpack.sh           # resources/localization/*.cpr -> dist-template/mods/localization/<lang>/
cargo zigbuild --release
sh tools/package.sh          # dist/patrician-mods-<version>.zip
```

### Language files

Git holds them only as `resources/localization/<lang>.cpr` (LFS). `tools/unpack.sh` unpacks them into the untracked `dist-template/mods/localization/`. Edit the files there. Then run `tools/package.sh`: it packs them back with `cprtool --lz` and puts them into the zip. Commit the changed `.cpr` files.

`cprtool unpack <file.cpr> <dir>` and `cprtool pack <file.cpr> <dir> [--skip <path>]... [--lz]` work on any archive. `--lz` uses the LZ compression of the game's original tools.

### Crates

| Crate | Output |
|---|---|
| `crates/core` (`pcore`) | shared: game detection, settings, log, memory patches, hooks, mod loading |
| `crates/winmm` | `winmm.dll` |
| `crates/launcher` | `patrician-launcher.exe` |
| `crates/qol` | `mods\qol.dll` |
| `crates/localization` | `mods\localization.dll` |
| `crates/nosmc` | `mods\nosmc.dll` |
| `crates/cpr` | shared: `.cpr` archive reader and writer |
| `crates/cprtool` | `cprtool` (host tool) |
| `crates/aim` | `optional\AIM.dll` |
| `crates/archiver` | `optional\archiver.dll` |
| `crates/aimcodec` | shared codecs, portable (`cargo test -p aimcodec --target <host>`) |
| `crates/asi`, `asi-mp3`, `asi-aac` | `Win32\Mp3dec.asi`, `Win32\Aacdec.asi` |

`.github/workflows/build.yml` builds the zip when you start it by hand in the Actions tab.

</details>

## License

[MIT](LICENSE). The sound decoders keep their own licenses: minimp3 is CC0 (`crates/asi-mp3/c/LICENSE.minimp3`). FAAD3 is LGPL-2.1-or-later (`crates/asi-aac/faad3/COPYING`, `crates/asi-aac/faad3/UPSTREAM`). nosmc uses [iced-x86](https://github.com/icedland/iced) (MIT). *Patrician II* and *Patrician III* are trademarks of their respective owners. This project is not affiliated with them.
