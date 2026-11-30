#!/bin/sh
# Builds every artifact (i686 Windows) and packs dist/patrician-mods-<version>.zip:
#   winmm.dll, patrician-launcher.exe, mods/qol.dll, mods/localization.dll, mods/nosmc.dll, mods/settings.ini,
#   mods/localization/<lang>.cpr (dist-template/mods/localization/<lang>/ packed by cprtool --lz into
#   resources/localization/<lang>.cpr, both games, tutorial voice folders <p2|p3>/musik/ and hidden files left out;
#   the folder comes from tools/unpack.sh),
#   mods/qol.cpr (widescreen pictures dist-template/mods/qol/<p2|p3>/images/wide/ packed by cprtool --lz, hidden files
#   left out; skipped when the folder is missing: qol.dll then makes them at run time),
#   Win32/Mp3dec.asi, Win32/Aacdec.asi, optional/AIM.dll, optional/archiver.dll,
#   optional/VTO.dll, optional/P2/SchnellTransfer.dll, optional/P3/Schnelltransfer.dll, optional/mss32.dll,
#   optional/ddraw_Dll.dll + optional/high_res.ini (dist-template/optional/),
#   licenses/, LICENSE, README.md
# Requires: Rust (target i686-pc-windows-gnu + the host target for cprtool), zig, cargo-zigbuild, zip.
set -eu
cd "$(dirname "$0")/.."

TARGET=i686-pc-windows-gnu
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
OUT=target/$TARGET/release
STAGE=dist/patrician-mods-$VERSION

cargo zigbuild --release --target "$TARGET"
# cprtool runs here: built for the host, not the default target of .cargo/config.toml
HOST=$(rustc -vV | sed -n 's/^host: //p')
cargo build --release -p cprtool --target "$HOST"
CPRTOOL=target/$HOST/release/cprtool

rm -rf "$STAGE" "$STAGE.zip"
mkdir -p "$STAGE/mods" "$STAGE/Win32" "$STAGE/optional/P2" "$STAGE/optional/P3" "$STAGE/licenses"
cp "$OUT/winmm.dll" "$OUT/patrician-launcher.exe" "$STAGE/"
cp "$OUT/qol.dll" "$OUT/localization.dll" "$OUT/nosmc.dll" "$STAGE/mods/"
cp dist-template/mods/settings.ini "$STAGE/mods/"
mkdir -p "$STAGE/mods/localization" resources/localization
for dir in dist-template/mods/localization/*/; do
  lang=$(basename "$dir")
  "$CPRTOOL" pack "resources/localization/$lang.cpr" "$dir" --skip p2/musik --skip p3/musik --lz
  cp "resources/localization/$lang.cpr" "$STAGE/mods/localization/"
done
if [ -d dist-template/mods/qol ]; then
  "$CPRTOOL" pack "$STAGE/mods/qol.cpr" dist-template/mods/qol --lz
fi
find "$STAGE" -name .DS_Store -delete
# Miles codecs: both games load Win32\*.asi (AIL_set_redist_directory "./win32")
cp "$OUT/mp3dec.dll" "$STAGE/Win32/Mp3dec.asi"
cp "$OUT/aacdec.dll" "$STAGE/Win32/Aacdec.asi"
# Replacement image decoder: not installed by default, copied over the game's AIM.dll by hand
cp "$OUT/aim.dll" "$STAGE/optional/AIM.dll"
# Replacement archive reader: not installed by default, copied over the game's archiver.dll by hand
cp "$OUT/archiver.dll" "$STAGE/optional/archiver.dll"
# Replacement event video player: not installed by default, copied over the game's VTO.dll by hand
cp "$OUT/vto.dll" "$STAGE/optional/VTO.dll"
# Replacement multiplayer network layer (one per game): not installed by default, copied over the game's by hand
cp "$OUT/schnelltransfer_p2.dll" "$STAGE/optional/P2/SchnellTransfer.dll"
cp "$OUT/schnelltransfer_p3.dll" "$STAGE/optional/P3/Schnelltransfer.dll"
# Replacement sound system (Miles mss32.dll, both games): not installed by default, copied over the game's by hand
cp "$OUT/mss32.dll" "$STAGE/optional/mss32.dll"
# Direct3D 11 renderer (both games): not installed by default, copied over the game's ddraw_Dll.dll by hand together
# with its settings file high_res.ini (screen size left to the game and qol.dll)
cp "$OUT/ddraw_dll.dll" "$STAGE/optional/ddraw_Dll.dll"
cp dist-template/optional/high_res.ini "$STAGE/optional/"
cp crates/asi-mp3/c/LICENSE.minimp3 "$STAGE/licenses/minimp3.txt"
cp crates/asi-aac/faad3/COPYING "$STAGE/licenses/faad3-LGPL-2.1.txt"
cp LICENSE README.md "$STAGE/"
(cd dist && zip -r -9 "patrician-mods-$VERSION.zip" "patrician-mods-$VERSION")
echo "dist/patrician-mods-$VERSION.zip"
