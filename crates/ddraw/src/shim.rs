//! Export table (spec/ddraw.md §4): the 180 `sgl_*` exports of `ddraw_Dll.dll`, all served by the Rust core. Each
//! export is named in `exports.rs` with its kind:
//! - `api`: a naked `jmp` to the `sgl::api` entry point of the same name; arguments, return address and registers
//!   reach it untouched (`sgl_LockTexture` reads its caller's return address).
//! - `ret` / `zero`: the original no-ops, `ret` / `xor eax, eax; ret`.
//! - `missing`: not supported by the renderer: reported, then the process ends (`sgl::api::unimplemented`).

use core::ffi::c_void;
use pcore::ffi::{self, BOOL, HMODULE};

macro_rules! exports {
    ($($i:literal $name:ident $kind:ident)*) => {
        const COUNT: usize = [$($i),*].len();
        const _: () = assert!(COUNT == 180);
        $(export!($name $kind);)*
    };
}

macro_rules! export {
    ($name:ident api) => {
        #[unsafe(naked)]
        #[no_mangle]
        pub extern "C" fn $name() {
            core::arch::naked_asm!("jmp {f}", f = sym crate::sgl::api::$name);
        }
    };
    ($name:ident ret) => {
        #[unsafe(naked)]
        #[no_mangle]
        pub extern "C" fn $name() {
            core::arch::naked_asm!("ret");
        }
    };
    ($name:ident zero) => {
        #[unsafe(naked)]
        #[no_mangle]
        pub extern "C" fn $name() {
            core::arch::naked_asm!("xor eax, eax", "ret");
        }
    };
    ($name:ident missing) => {
        #[no_mangle]
        pub extern "C" fn $name() {
            crate::sgl::api::unimplemented(stringify!($name))
        }
    };
}

#[path = "exports.rs"]
mod exports;

/// No per-thread work: thread attach / detach notifications are turned off.
#[no_mangle]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> BOOL {
    if reason == ffi::DLL_PROCESS_ATTACH {
        unsafe { ffi::DisableThreadLibraryCalls(module) };
    }
    1
}
