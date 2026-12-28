# Patrician mods

Quality-of-life mods, widescreen and translations for **Patrician II** (GOG) and **Patrician III** (GOG and Steam). Only the game's music decoder `Win32\Mp3dec.asi` is replaced. Everything else is applied in memory when the game starts.

> **Early test version.** If something goes wrong, please [open an issue](https://github.com/bmx666/patrician-mods/issues) and attach `mods\loader.log` from the game folder.

[Install](#install) · [What you get](#what-you-get) · [Fixed known bugs](#fixed-known-bugs) · [Settings](#settings) · [Update or uninstall](#update-or-uninstall) · [Help](#help)

## Install

1. **Download the zip** from the [Releases page](https://github.com/bmx666/patrician-mods/releases).
2. **Extract it into the game folder**, next to `Patrician 2.exe` or `Patrician3.exe`.
3. **Start the game as usual.** The mods load automatically.

<details>
<summary>Playing on macOS, Linux or Steam Deck (Wine, CrossOver, Proton)?</summary>

Install the same way and start the game as usual: `winmm.dll` from the zip loads the mods. Check that `mods\loader.log` appears in the game folder after the start.

If it does not, Wine is using its own `winmm.dll`. Set the DLL override `winmm` to *native, builtin* (`winecfg` → Libraries, or `WINEDLLOVERRIDES="winmm=n,b"`). As an alternative, start the game with `patrician-launcher.exe` from the zip.

</details>

<details>
<summary>Playing on an ARM computer (Mac with Apple Silicon, Windows on ARM)?</summary>

The game runs there through an x86 translator, and the original graphics and image libraries are slow under it. For smooth play:

1. **Install the renderer:** back up the game's `ddraw_Dll.dll`, then copy `optional\ddraw_Dll.dll` and `optional\high_res.ini` into the game folder. Without it the game stutters and lags. On a Mac with Apple Silicon, set `exact_blend=0` in `high_res.ini`.
2. **Install `AIM.dll`, `archiver.dll` and `VTO.dll` from the `optional` folder** of the zip (see *For advanced users* below). They are rewritten with optimizations and are noticeably faster on ARM.
3. `Win32\Mp3dec.asi` from the zip is already installed. It stops the freeze on every music change.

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

The graphics renderer `optional\ddraw_Dll.dll` is not installed by default. It is needed on ARM computers and optional on a Windows PC.

## What you get

- **Widescreen.** Play at your screen size, for example 1920×1080. The top bar and the fast-travel map fit the new width.
- **Your language.** Pick a flag at the top left of the main menu. Available: Danish, English, Estonian, Finnish, German, Latvian, Lithuanian, Norwegian, Russian and Swedish.
- **Better controls.** Scroll with W A S D. Change the game speed with `+` / `-` or with the buttons under the top bar.
- **More information.** The shipyard shows each ship's real speed in knots. The ship panel shows the current speed.
- **Fixes of original bugs.** About 60 crashes, freezes and wrong values of the original games are fixed, see [Fixed known bugs](#fixed-known-bugs).
- **Smooth play on ARM computers.** Less stutter on Macs with M-series chips and on Windows on ARM. Together with the renderer and the optimized libraries from `optional\`, the game runs smoothly there.

## Fixed known bugs

Always on, nothing to set. Most of these bugs only show up in rare situations, so in normal play you will not notice the fixes. When such a situation comes up, the game no longer crashes, freezes or shows wrong values.

### Patrician II only

- The church no longer crashes the game when you open it again in the tutorial, and no stray priest frame shows over the church view.
- A campaign starts with the game speed from the settings.
- When you start the game with the music volume at 0, the volume slider in the main menu brings the music back.
- The game no longer loses the gulls and potters.
- No crash in the yearly building events of the computer merchants when a town has no offices.
- Guild elections with many high-ranked voters no longer start with garbage vote counts.
- A scripted event with an unknown command is skipped instead of freezing the game.
- Scripted events no longer read past the end of a fleet or name a ship with an invalid number.
- When a convoy joins a pirate hideout and a captain moves to the lead ship, the game no longer writes to a random place in memory.
- A damaged pirate group finds its own hideout again instead of waiting next to it.
- The letter icon no longer blinks when there is no letter to read.

### Patrician III only

- Long menu items in a translated main menu light up and react to the mouse over their whole width.
- No crash when the sea map closes while a message of a ship group is still open on it.

### Patrician II and Patrician III

- Music no longer keeps playing for minutes after a track change.
- Building sounds no longer get stuck in the tutorial.
- After a track change the new music and background sounds reach their full volume. Before, they could stay too quiet.
- Tutorial: music and all other sounds become quiet while the voice speaks and come back after it. Before, the music could suddenly get loud over the voice, or stay off after it.
- Tutorial: the voice goes on where it stopped when you close the options. Before, it was cut off.
- The main menu music plays again after you leave a game from a building or from the tutorial.
- The new single game screen shows its own title instead of "Game settings".
- No game freeze when a captain retires or in the event where a merchant buys an object.
- No crash when a council election starts and no candidate has any weight.
- The letter about bulk goods handed over by a partner comes when any good is above the limit, not only the last one.
- The "ship near the merchant's town" event sends its letters and the 4000 gold reward to the merchant who owns the ship.
- The result message of the richest merchant contest points at the winner's town.
- A home town contest no longer crashes the game when no matching event is queued.
- Contest and quarterly payment events no longer take deadlines or due dates from leftover memory.
- Event letters no longer read a merchant name from outside the merchant list.
- Scripted events no longer crash on a division by zero, an event slot past the end of the queue or a negative ship or merchant number. A negative star rating in a letter no longer corrupts memory.
- Deleting a stop from a trade route keeps the right town for the next stop.
- No crash when the game runs out of memory while it shows queued letters.
- When several messages wait in a row, each one shows its own text. Before, the texts could turn into garbage or crash the game.
- After a sea battle your convoy no longer sails almost twice as fast as it should until the next stop on its way.
- Several players on one computer (hot seat): letters that wait for their player are all shown, and they are no longer deleted too early or kept forever.
- A file that is listed in `files.lst` but missing is skipped instead of freezing the game while it loads.
- A damaged game archive (`.cpr`), or a missing first one, is now named in a message.
- Loading a game no longer leaks the memory of the ship groups on the sea map.
- Scrolling the town and the sea map no longer redraws the whole view for no reason (only with the renderer `optional\ddraw_Dll.dll`).
- The credits screen and the mouse limits at the bottom of the screen use correct values.
- Sea map: planning a way around another ship no longer writes past its buffer, which could cause random crashes later.
- Sea map: markers, icons, ship pictures, tooltips and redraw areas no longer start from leftover memory. A ship with a maximum hull of 0 no longer crashes the group check. Ordering ships with no ship listed no longer leaks memory. Unknown group messages no longer show a garbage message box.
- Multiplayer, with the optional `SchnellTransfer.dll` of your game: a message is no longer cut on a full connection, and a game whose description changed is still found by a search.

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

**To uninstall**, delete `winmm.dll`, `patrician-launcher.exe`, `Win32\Aacdec.asi`, `high_res.ini` if you copied it, and the `mods`, `optional` and `licenses` folders. Then restore the original `Win32\Mp3dec.asi` from the game installer, and your backups of `AIM.dll`, `archiver.dll`, `VTO.dll`, `SchnellTransfer.dll`, `Mss32.dll` and `ddraw_Dll.dll` if you replaced them.

## Help

**The main menu still has black bars. Is widescreen working?**

Menus keep their original size. Choose the third resolution in the game options, then start or load a game.

**Did the mods load?**

Open `mods\loader.log`. It is written at every start and lists the game, the loaded mods and every feature as `on` or `skipped`. No file under Wine, CrossOver or Proton: set the `winmm` override or use `patrician-launcher.exe` (see [Install](#install)).

**"Game archive ... cannot be read" or "Error loading font" at the start in a Windows virtual machine (UTM).**

The game folder is probably in a shared folder connected over WebDAV. Windows does not open files larger than 50 MB there, and the game archive `p2arch0_eng.cpr` is about 127 MB. Copy the game folder to drive `C:`, or raise the limit to 4 GB: run these commands in Command Prompt as administrator, then start the game again.

```bat
reg add HKLM\SYSTEM\CurrentControlSet\Services\WebClient\Parameters /v FileSizeLimitInBytes /t REG_DWORD /d 4294967295 /f
net stop webclient
net start webclient
```

If Windows also refuses to copy the archive, raise the limit first.

**Something looks wrong or the game crashed.**

[Open an issue](https://github.com/bmx666/patrician-mods/issues) and describe what you were doing. Attach `mods\loader.log` and, if possible, a screenshot.

<details>
<summary><strong>For advanced users</strong></summary>

### Optimized libraries in `optional\`

Rewritten versions of the game's own libraries, with optimizations. Not installed by default. To install one, back up the game's file and copy the replacement over it. To go back, restore the backup.

On ARM computers they are recommended: the game is noticeably faster with them. On a Windows PC the original libraries work fine. These give a small speed-up.

- **`optional\AIM.dll`** replaces the game's image decoder. It also reads PNG, scales pictures smoothly, and does not need the Apple Silicon fix (`nosmc`). It also loads your own textures from `mods\textures\`: `mods\textures\images\town.png` replaces `images\town.bmp`. Settings are under `[aim]` in `mods\settings.ini`.
- **`optional\archiver.dll`** replaces the game's archive reader (`Archiver.dll` in Patrician II).
- **`optional\VTO.dll`** replaces the game's event video player (`Vto.dll` in Patrician III). It decodes the videos itself, without the Intel JPEG library and without a background thread.
- **`optional\P2\SchnellTransfer.dll`** and **`optional\P3\Schnelltransfer.dll`** replace the game's network library (multiplayer over LAN) of Patrician II and Patrician III. They are not faster; they fix a few bugs of the originals (a cut message on a full socket, a changed game description no longer found by a search). Use the one of your game, on every PC of the session. Install it when the original multiplayer does not work for you.
- **`optional\mss32.dll`** replaces the game's sound system (Miles Sound System, `Mss32.dll` in Patrician II) in both games: sound effects, music, ambience and tutorial voice, with the low-pass filter built in. It has its own decoders and does not need the `.asi` files in `Win32\`. It plays WAV, MP3 and AAC (`.aac` and `.m4a`) without the old limits: surround files are mixed down to stereo, songs loop without gaps, lengths are exact, and the format is read from the file itself, so a renamed file still plays.
- **`optional\ddraw_Dll.dll`** replaces the game's graphics renderer in both games with a Direct3D 11 one (a Rust port of [patrician-d3d11](https://github.com/onethree7/patrician-d3d11) by Onefingerman). Copy `optional\high_res.ini` next to it: its `width=0` / `height=0` leave the screen size to the game and `mods\settings.ini`. In `high_res.ini` you can also choose `mode=windowed`, cap the frame rate (`max_fps=0` = no cap, the frame rate follows the monitor with `vsync=1`; e.g. `max_fps=60`; no line = the game's 50 fps), show the frame rate (`show_fps=1`) or turn on hardware blending (`exact_blend=0`, faster on Apple Silicon).

### Sound decoders

`Win32\Mp3dec.asi` replaces the game's MP3 decoder with a faster one. Without it, the game freezes on every music change on ARM computers. On a Windows PC the original decoder works fine too. `Win32\Aacdec.asi` lets the game play `.aac` files wherever it asks for `.mp3`.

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
| `crates/vto` | `optional\VTO.dll` |
| `crates/schnell-p2`, `schnell-p3` | `optional\P2\SchnellTransfer.dll`, `optional\P3\Schnelltransfer.dll` |
| `crates/schnell` | shared LAN multiplayer protocol, portable, multi-player session tests (`cargo test -p schnell --target <host>`) |
| `crates/mss32` | `optional\mss32.dll`; sound system with built-in WAV, MP3 and AAC decoders, tested on the host (`cargo test -p mss32 --target <host>`) |
| `crates/aimcodec` | shared codecs, portable (`cargo test -p aimcodec --target <host>`) |
| `crates/asi`, `asi-mp3`, `asi-aac` | `Win32\Mp3dec.asi`, `Win32\Aacdec.asi` |
| `crates/ddraw` | `optional\ddraw_Dll.dll`: Rust port of the Direct3D 11 renderer [patrician-d3d11](https://github.com/onethree7/patrician-d3d11) by Onefingerman |

`.github/workflows/build.yml` builds the zip when you start it by hand in the Actions tab.

</details>

## License

[MIT](LICENSE). The sound decoders keep their own licenses: minimp3 is CC0 (`crates/asi-mp3/c/LICENSE.minimp3`). FAAD3 is LGPL-2.1-or-later (`crates/asi-aac/faad3/COPYING`, `crates/asi-aac/faad3/UPSTREAM`). Both are built into `Mp3dec.asi` / `Aacdec.asi` and into `optional\mss32.dll`. nosmc uses [iced-x86](https://github.com/icedland/iced) (MIT). The renderer in `crates/ddraw` is ported from [patrician-d3d11](https://github.com/onethree7/patrician-d3d11) by Onefingerman. *Patrician II* and *Patrician III* are trademarks of their respective owners. This project is not affiliated with them.
