//! `ddraw_Dll.dll`: the game's renderer, ported from patrician-ddraw step by step (spec/ddraw.md §4).
//!
//! Stage 2 (forwarding shim): `DllMain` loads the C++ renderer renamed to `ddraw_ref.dll` from the game folder and
//! resolves its 180 `sgl_*` exports into `TABLE`. Every export here is a naked `jmp [TABLE + 4 * i]`: arguments,
//! return value, registers and the stack stay untouched, so the signature of each export does not matter.
//! A ported export replaces its thunk by a Rust function; the table slot then stays unused.
#![cfg(all(windows, target_arch = "x86"))]
#![allow(non_snake_case)]

use core::ffi::c_void;
use pcore::ffi::{self, BOOL, HMODULE};

/// File name of the C++ renderer in the game folder (renamed by the user from `ddraw_Dll.dll`).
const REFERENCE: &str = "ddraw_ref.dll";

/// One expansion per export: the naked forwarding thunk and its NUL-terminated name for `GetProcAddress`.
macro_rules! exports {
    ($($i:literal $name:ident)*) => {
        pub(crate) const COUNT: usize = [$($i),*].len();
        pub(crate) static NAMES: [&str; COUNT] = [$(concat!(stringify!($name), "\0")),*];
        $(
            #[unsafe(naked)]
            #[no_mangle]
            pub extern "C" fn $name() {
                core::arch::naked_asm!("jmp dword ptr [{t} + {o}]", t = sym crate::TABLE, o = const $i * 4);
            }
        )*
    };
}

mod exports;

/// Entry points of `ddraw_ref.dll`, index = position in `exports.rs`. Written once in `DllMain` before the game
/// can call any export (it calls `GetProcAddress` after `LoadLibraryA` returns).
static mut TABLE: [usize; exports::COUNT] = [0; exports::COUNT];

/// Loads `ddraw_ref.dll` and fills `TABLE`. Err = reason, shown to the user.
fn resolve() -> Result<(), String> {
    let dir = pcore::paths::game_dir().ok_or("game folder not found")?;
    let path = dir.join(REFERENCE);
    let wide = pcore::wide(path.as_os_str());
    let module = unsafe { ffi::LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(format!("{} not loaded (error {})", path.display(), unsafe { ffi::GetLastError() }));
    }
    let table = (&raw mut TABLE).cast::<usize>();
    for (i, name) in exports::NAMES.iter().enumerate() {
        let p = unsafe { ffi::GetProcAddress(module, name.as_ptr()) };
        if p.is_null() {
            return Err(format!("{REFERENCE}: export {} missing", name.trim_end_matches('\0')));
        }
        unsafe { table.add(i).write(p as usize) };
    }
    Ok(())
}

/// FALSE on a failed `resolve`: the game's `LoadLibraryA` of the renderer fails instead of calling a null slot.
#[no_mangle]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> BOOL {
    if reason != ffi::DLL_PROCESS_ATTACH {
        return 1;
    }
    unsafe { ffi::DisableThreadLibraryCalls(module) };
    match resolve() {
        Ok(()) => 1,
        Err(e) => {
            ffi::message_box("ddraw_Dll.dll", &format!("{e}\n\nRename the C++ renderer ddraw_Dll.dll to {REFERENCE}."));
            0
        }
    }
}
