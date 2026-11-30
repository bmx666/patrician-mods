//! `ddraw_Dll.dll`: the game's renderer, ported from patrician-ddraw step by step (spec/ddraw.md §4).
//!
//! - `shim` (Windows x86): forwards all 180 `sgl_*` exports to the C++ renderer renamed to `ddraw_ref.dll` until the
//!   Rust core is complete.
//! - [`screen`]: logical screen -> output mapping (scale, letterbox / pillarbox, clip pixels, mouse inverse;
//!   host-testable).
//! - [`config`]: `high_res.ini` `[display]` parse / save (desktop size query on Windows; rest host-testable).
//! - [`color_key`]: `sgl_SetColorKey` state, key applied to BGRA pixels / palettes (host-testable).
//! - [`image`]: decoded image layout + normalisation (host-testable); `image::aim` = `AIM.dll` decode (Windows x86).
//! - [`archive`]: resource read over the `arc_*` calls (host-testable); `archive::library` (Windows x86).
//! - [`error`]: `HRESULT` failures.
//! - [`compositor`]: quad draws with SGL sampling / blend formulas, draw runs, water effect (plan host-testable);
//!   `compositor::gpu` + `d3d` (Direct3D 11 bindings, device creation) Windows x86.
//! - [`renderer`]: game surfaces as textures, CPU / GPU sync, layered draw queue (checks, regions, queue host-testable;
//!   `renderer::gpu` Windows x86).
//! - [`presentation`]: swap chain of the game window, windowed / borderless placement, FPS overlay (window fit, styles,
//!   overlay text host-testable; `presentation::gpu` Windows x86).
//! - [`game`]: executable identification, PE header / section reads, frame limiter bytes (`game::executable` Windows).
//! - [`legacy`]: old SGL render state values (z buffer, z write, fog, culling, polygon mode).
//! - [`resolution`]: layout sizes / labels, fast-forward map checks, sidebar / top bar stretch, build digests, patch
//!   table (host-testable); `resolution::hook` = executable patches, Options / map hooks, frame limiter (Windows x86).
//! - [`window_binding`]: the executable's `USER32` window placement / capture / cursor imports redirected for the game
//!   window (import slot lookup host-testable; `window_binding::hook` Windows x86).
//! - [`mouse`]: client mouse messages -> logical coordinates (`WH_GETMESSAGE` hook on Windows; mapping host-testable).
//! - [`sgl`]: the core state rules (texture header, clipper regions, draw clips, lines, fonts, fills, blend choice;
//!   host-testable); `sgl::api` = textures, clipping, fonts, drawing, screen, resolution change and the `sgl_*` entry
//!   points, `sgl::city` = City Map bottom band patch and GPU water effect (Windows x86).
//!
//! The Rust core is written as a whole (shared state: device, textures, clipping, drawing, presentation) and switched
//! on as one unit; parts without state come first, with host tests.

pub mod archive;
pub mod color_key;
pub mod compositor;
pub mod config;
#[cfg(all(windows, target_arch = "x86"))]
pub mod d3d;
pub mod error;
pub mod game;
pub mod image;
pub mod legacy;
pub mod mouse;
pub mod presentation;
pub mod renderer;
pub mod resolution;
pub mod screen;
pub mod sgl;
pub mod window_binding;

#[cfg(all(windows, target_arch = "x86"))]
#[allow(non_snake_case)]
mod shim;
