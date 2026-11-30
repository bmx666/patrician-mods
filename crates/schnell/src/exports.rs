//! Bodies of the exports (`__cdecl`, raw pointers of the game), for `schnell-p2` and `schnell-p3`. The session
//! handle is a `Box<Com>`; ports and addresses are passed on unchanged ([`crate::wire::port`]).
//!
//! Differences from the originals, same results for the games:
//! - No MFC, no debug runtime (the P3 original is a debug build: asserts, `OutputDebugString` trace). The LAN
//!   thread is a std thread.
//! - Null pointers and short buffers are refused (0 / 666) where the originals would write through them;
//!   `SendMessage` refuses a message below 8 bytes in both games (only P3 checked).
//! - A failed `InitializeCom` leaves the handle null (the originals freed it and left the dangling pointer).
//! - The join data of a P2 join request are cut to the packet (the original copied any length into it).
//! - A part sent by `SendMessage` is followed by the rest at once (blocking), so the stream stays whole; a
//!   message longer than the connection buffer is taken whatever the way it arrives (see [`crate::connect`]).
//! - P2 `ReceiveMessage` with a null length pointer returns 1 for a message (the original returned 0, P3 1).
//! - Uninitialised bytes of the LAN packets (offset 4, P2 search port) are 0.
//! - `UpdateInfoBlock` keeps the info length of the announcement right (see [`Com::update_info`]).
//! - The LAN thread keeps its own receive buffer (the P2 original shared it with `LAN_JoinGame`).

use crate::connect::{self, Connect};
use crate::net::StdNet;
use crate::wire::{END, LAN_HEADER};
use crate::{Com, Game, Timing, BAD_PARAMETER, FAIL, OK};
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

static READY: AtomicBool = AtomicBool::new(false);
static ADDRESS: AtomicU32 = AtomicU32::new(0);

/// `Network_Initialize`: Winsock 1.1 and the own address. 1 = ready, 200 = no Winsock, 100 = no address.
pub fn initialize() -> i32 {
    READY.store(false, Ordering::Relaxed);
    #[cfg(windows)]
    {
        if !crate::sys::startup() {
            return crate::NO_WINSOCK;
        }
        READY.store(true, Ordering::Relaxed);
        match crate::sys::host_address() {
            Some(a) => ADDRESS.store(a, Ordering::Relaxed),
            None => {
                crate::sys::cleanup();
                READY.store(false, Ordering::Relaxed);
                return crate::NO_HOST;
            }
        }
    }
    #[cfg(not(windows))]
    {
        ADDRESS.store(crate::wire::raw_address(std::net::Ipv4Addr::LOCALHOST), Ordering::Relaxed);
        READY.store(true, Ordering::Relaxed);
    }
    OK
}

/// `Network_Shutdown`.
pub fn shutdown() {
    if READY.swap(false, Ordering::Relaxed) {
        #[cfg(windows)]
        crate::sys::cleanup();
    }
}

/// `Network_GetIPAddress`: own address dword (0 before `Network_Initialize`).
pub fn address() -> u32 {
    ADDRESS.load(Ordering::Relaxed)
}

unsafe fn com<'a>(handle: *mut c_void) -> Option<&'a Com> {
    (handle as *const Com).as_ref()
}

unsafe fn bytes<'a>(p: *const u8, len: i32) -> &'a [u8] {
    if p.is_null() || len <= 0 {
        &[]
    } else {
        core::slice::from_raw_parts(p, len as usize)
    }
}

unsafe fn bytes_mut<'a>(p: *mut u8, len: i32) -> Option<&'a mut [u8]> {
    if p.is_null() || len < 0 {
        None
    } else {
        Some(core::slice::from_raw_parts_mut(p, len as usize))
    }
}

/// `Network_InitializeCom(a, b, c, &handle)`: 1 = session made.
pub unsafe fn initialize_com(game: Game, a: u8, b: u8, c: u8, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return FAIL;
    }
    let net = Arc::new(StdNet { address: address() });
    match Com::new(game, [a, b, c], net, Timing::ORIGINAL) {
        Some(com) => {
            *out = Box::into_raw(Box::new(com)) as *mut c_void;
            OK
        }
        None => {
            *out = core::ptr::null_mut();
            FAIL
        }
    }
}

/// `Network_ShutdownCom`.
pub unsafe fn shutdown_com(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle as *mut Com));
    }
}

pub unsafe fn init_connect(conn: *mut Connect) -> i32 {
    match conn.as_mut() {
        Some(conn) => connect::init(conn),
        None => BAD_PARAMETER,
    }
}

pub unsafe fn close_connect(conn: *mut Connect) -> i32 {
    match conn.as_mut() {
        Some(conn) => connect::close(conn),
        None => BAD_PARAMETER,
    }
}

pub unsafe fn connect_settings(conn: *mut Connect, recv: i32, send: i32, size: i32) -> i32 {
    match conn.as_mut() {
        Some(conn) => connect::settings(conn, recv, send, size),
        None => crate::NO_SOCKET,
    }
}

pub unsafe fn send_message(handle: *mut c_void, msg: *mut u8, len: i32, conn: *mut Connect, sent: *mut i32) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    let Some(msg) = bytes_mut(msg, len) else {
        if let Some(sent) = sent.as_mut() {
            *sent = -1;
        }
        return BAD_PARAMETER;
    };
    com.send(conn, msg, sent.as_mut())
}

pub unsafe fn receive_message(handle: *mut c_void, out: *mut u8, len: i32, conn: *mut Connect, got: *mut i32) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    let Some(out) = bytes_mut(out, len) else { return BAD_PARAMETER };
    com.receive(conn, out, got.as_mut())
}

pub unsafe fn start_game(handle: *mut c_void, info: *const u8, len: i32, tcp_port: u16, udp_port: u16) -> i32 {
    let Some(com) = com(handle) else { return BAD_PARAMETER };
    com.start_game(bytes(info, len), tcp_port, udp_port)
}

pub unsafe fn update_info_block(handle: *mut c_void, info: *const u8, len: i32) -> i32 {
    let Some(com) = com(handle) else { return BAD_PARAMETER };
    com.update_info(bytes(info, len))
}

pub unsafe fn search(handle: *mut c_void, out: *mut u8, len: i32, count: *mut i32, udp_port: u16) -> i32 {
    let Some(com) = com(handle) else { return BAD_PARAMETER };
    let (Some(out), Some(count)) = (bytes_mut(out, len), count.as_mut()) else { return BAD_PARAMETER };
    com.search(out, count, udp_port)
}

/// `Network_GetInfoBlock(handle, index, &entry)`: moves `entry` (in search results) `index` entries on. 1 = an
/// entry there; 0 = the end of the results reached; 666 = null.
pub unsafe fn get_info_block(_handle: *mut c_void, index: i32, entry: *mut *mut u8) -> i32 {
    if entry.is_null() || (*entry).is_null() {
        return BAD_PARAMETER;
    }
    for _ in 0..index.max(0) {
        let p = *entry;
        if core::ptr::read_unaligned(p as *const u32) == END {
            return FAIL;
        }
        let info = core::ptr::read_unaligned(p.add(16) as *const u32) as usize;
        *entry = p.add(LAN_HEADER + info);
    }
    (core::ptr::read_unaligned(*entry as *const u32) != END) as i32
}

pub unsafe fn stop_request_listening(handle: *mut c_void) {
    if let Some(com) = com(handle) {
        com.stop_listening();
    }
}

/// P2 `LAN_JoinGame`; `entry` = a search result.
pub unsafe fn lan_join_game(
    handle: *mut c_void,
    conn: *mut Connect,
    entry: *const u8,
    data: *const u8,
    len: i32,
    udp_port: u16,
) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    if entry.is_null() {
        return BAD_PARAMETER;
    }
    let entry = core::slice::from_raw_parts(entry, LAN_HEADER);
    com.join_lan(conn, entry, bytes(data, len), udp_port)
}

/// P2 `CheckForRequests`.
pub unsafe fn check_for_requests(handle: *mut c_void, out: *mut u8, len: i32) -> i32 {
    let Some(com) = com(handle) else { return BAD_PARAMETER };
    let Some(out) = bytes_mut(out, len) else { return FAIL };
    com.check_for_requests(out)
}

/// P2 `AcceptRequest`.
pub unsafe fn accept_request(handle: *mut c_void, conn: *mut Connect, address: u32) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    com.accept_request(conn, address)
}

/// P2 `KickRequest`.
pub unsafe fn kick_request(handle: *mut c_void, address: u32) {
    if let Some(com) = com(handle) {
        com.kick_request(address);
    }
}

/// P3 `StartRequestListening`.
pub unsafe fn start_request_listening(handle: *mut c_void) -> i32 {
    let Some(com) = com(handle) else { return BAD_PARAMETER };
    com.start_listening()
}

/// P3 `CheckForNewClients`.
pub unsafe fn check_for_new_clients(handle: *mut c_void, conn: *mut Connect, address: *mut u32) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    let mut from = 0;
    let result = com.check_for_new_clients(conn, &mut from);
    if result == OK {
        if let Some(address) = address.as_mut() {
            *address = from;
        }
    }
    result
}

/// P3 `JoinServer`.
pub unsafe fn join_server(handle: *mut c_void, conn: *mut Connect, address: u32, tcp_port: u16) -> i32 {
    let (Some(com), Some(conn)) = (com(handle), conn.as_mut()) else { return BAD_PARAMETER };
    com.join_server(conn, address, tcp_port)
}
