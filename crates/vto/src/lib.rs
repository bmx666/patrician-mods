//! `VTO.dll`: replacement of the event video player of Patrician II / III (Ascaron, 2000), with the same 7 exports
//! (C++ names, `__cdecl`) and results. The original is the same file in both games (MSVC 6 with MFC linked in); it
//! plays `Videos\*.sks` (see [`sks`]) into a texture of the renderer `ddraw_dll.dll`.
//!
//! Calls of both games: `SKDN_Init(renderer module)` once at start (nonzero = videos off);
//! per video `SKDN_InitVideo(path, 0, 2000)`, `SKDN_GetVideoInfos` (width and height for the texture),
//! `SKDN_StartVideo(video, 0, 0)`, then `SKDN_RenderVideoFrame(video, texture)` every game frame until it returns
//! 100, and `SKDN_CloseVideo`.
//!
//! Differences from the original, same results for the game:
//! - The file is read whole at `SKDN_InitVideo` (at most 11 MB) instead of by a background MFC thread into a ring
//!   of frames: no thread, no `SuspendThread`, no ring.
//! - JPEG from `aimcodec::jpeg` instead of `ijl11.dll` (Intel JPEG Library), into the locked texture as RGBA bytes
//!   (`IJL_RGBA_FPX`, what the original asks for), opaque alpha.
//! - `SKDN_Init` resolves only `sgl_LockTexture` / `sgl_UnlockTexture` (the original resolves 140 `sgl_*` exports,
//!   uses these two, and shows a message box for every missing one).
//! - `timeBeginPeriod(1)` of `SKDN_StartVideo` is ended by `SKDN_CloseVideo` (the original never ends it).
//! - Rows are decoded up to the texture's size (the original writes the whole JPEG whatever the texture size).

pub mod sks;

#[cfg(all(windows, target_arch = "x86"))]
mod ffi;

// TEMPORARY test hack, see the module docs.
#[cfg(all(windows, target_arch = "x86", feature = "test-play"))]
mod test_play;
