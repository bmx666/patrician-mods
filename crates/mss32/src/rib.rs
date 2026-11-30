//! RIB (RAD Interface Broker): the registry the codec DLLs (`Win32\*.asi`) fill from their `DllMain`.
//!
//! A codec calls `_RIB_provider_library_handle@0` (its provider handle: the one of the DLL being loaded) and
//! `RIB_register_interface(provider, "ASI codec" / "ASI stream", count, entries)`; at unload
//! `RIB_unregister_interface(provider, null, 0, null)`. All `__stdcall`. Entries ([`Entry`], 16 bytes on x86):
//! type (function / attribute / preference), name, token (function address or attribute number), subtype.
//! Interfaces of the replacement codecs: crates/asi (entry names copy the original `Mp3dec.asi` 6.0J).

use std::ffi::CStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

pub type Provider = u32;

/// `RIB_INTERFACE_ENTRY`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub ty: u32,
    pub name: *const u8,
    pub token: usize,
    pub subtype: u32,
}

pub const FUNCTION: u32 = 0;
pub const ATTRIBUTE: u32 = 1;
pub const PREFERENCE: u32 = 2;

/// Subtypes (`RIB_DATA_SUBTYPE`).
pub const DEC: u32 = 2;
pub const FLOAT: u32 = 4;

/// `RIB_NOERR`.
pub const NOERR: i32 = 0;

/// One registered entry, owned.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub ty: u32,
    pub name: String,
    pub token: usize,
    pub subtype: u32,
}

struct Interface {
    provider: Provider,
    name: String,
    items: Vec<Item>,
}

static REGISTRY: Mutex<Vec<Interface>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(0x100);
static LOADING: AtomicU32 = AtomicU32::new(0);

fn registry() -> MutexGuard<'static, Vec<Interface>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new provider handle.
pub fn new_provider() -> Provider {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Provider of the DLL being loaded now (0 = none); set around `LoadLibrary` of a codec.
pub fn set_loading(provider: Provider) {
    LOADING.store(provider, Ordering::SeqCst);
}

/// `_RIB_provider_library_handle@0`: the provider of the DLL being loaded, else a new one.
pub fn library_handle() -> Provider {
    match LOADING.load(Ordering::SeqCst) {
        0 => new_provider(),
        p => p,
    }
}

unsafe fn text(p: *const u8) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
    }
}

/// `RIB_register_interface`: adds the entries to the interface `name` of `provider`.
pub unsafe fn register(provider: Provider, name: *const u8, count: i32, entries: *const Entry) -> i32 {
    let name = text(name);
    let items: Vec<Item> = if entries.is_null() || count <= 0 {
        Vec::new()
    } else {
        core::slice::from_raw_parts(entries, count as usize)
            .iter()
            .map(|e| Item { ty: e.ty, name: text(e.name), token: e.token, subtype: e.subtype })
            .collect()
    };
    let mut reg = registry();
    match reg.iter_mut().find(|i| i.provider == provider && i.name == name) {
        Some(i) => i.items.extend(items),
        None => reg.push(Interface { provider, name, items }),
    }
    NOERR
}

/// `RIB_unregister_interface`: null name = every interface of `provider`; null entries = the whole interface.
pub unsafe fn unregister(provider: Provider, name: *const u8, count: i32, entries: *const Entry) -> i32 {
    let mut reg = registry();
    if name.is_null() {
        reg.retain(|i| i.provider != provider);
        return NOERR;
    }
    let name = text(name);
    if entries.is_null() || count <= 0 {
        reg.retain(|i| !(i.provider == provider && i.name == name));
        return NOERR;
    }
    let drop: Vec<String> =
        core::slice::from_raw_parts(entries, count as usize).iter().map(|e| text(e.name)).collect();
    if let Some(i) = reg.iter_mut().find(|i| i.provider == provider && i.name == name) {
        i.items.retain(|e| !drop.contains(&e.name));
    }
    NOERR
}

/// Entries of the interface `name` of `provider`.
pub fn interface(provider: Provider, name: &str) -> Option<Vec<Item>> {
    registry().iter().find(|i| i.provider == provider && i.name == name).map(|i| i.items.clone())
}

/// Providers that registered the interface `name`, in registration order.
pub fn providers(name: &str) -> Vec<Provider> {
    let mut v: Vec<Provider> = Vec::new();
    for i in registry().iter().filter(|i| i.name == name) {
        if !v.contains(&i.provider) {
            v.push(i.provider);
        }
    }
    v
}

/// Token of the entry `name` of type `ty`.
pub fn token(items: &[Item], ty: u32, name: &str) -> Option<usize> {
    items.iter().find(|e| e.ty == ty && e.name == name).map(|e| e.token)
}
