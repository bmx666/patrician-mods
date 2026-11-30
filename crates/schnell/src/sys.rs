//! Winsock calls `std::net` does not offer: `WSAStartup` / `WSACleanup` and the own address of
//! `Network_Initialize`, `SO_RCVBUF` / `SO_SNDBUF` of `Network_ConnectSettings`.

use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;

#[repr(C)]
struct HostEnt {
    name: *const u8,
    aliases: *const *const u8,
    addr_type: i16,
    length: i16,
    addr_list: *const *const u8,
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
    fn WSACleanup() -> i32;
    fn gethostname(name: *mut u8, len: i32) -> i32;
    fn gethostbyname(name: *const u8) -> *const HostEnt;
    fn setsockopt(socket: usize, level: i32, name: i32, value: *const i32, len: i32) -> i32;
}

const SOL_SOCKET: i32 = 0xffff;
const SO_SNDBUF: i32 = 0x1001;
const SO_RCVBUF: i32 = 0x1002;

/// `WSAStartup(1.1)`; false when it fails.
pub fn startup() -> bool {
    // WSADATA: 400 bytes on 32-bit, 408 on 64-bit.
    let mut data = [0u8; 512];
    unsafe { WSAStartup(0x0101, data.as_mut_ptr()) == 0 }
}

pub fn cleanup() {
    unsafe { WSACleanup() };
}

/// First address of `gethostbyname(gethostname())` as a dword, as the originals.
pub fn host_address() -> Option<u32> {
    let mut name = [0u8; 100];
    unsafe {
        if gethostname(name.as_mut_ptr(), name.len() as i32) != 0 {
            return None;
        }
        name[name.len() - 1] = 0;
        let host = gethostbyname(name.as_ptr());
        if host.is_null() || (*host).addr_list.is_null() {
            return None;
        }
        let first = *(*host).addr_list;
        if first.is_null() {
            return None;
        }
        Some(core::ptr::read_unaligned(first as *const u32))
    }
}

pub fn set_buffers(stream: &TcpStream, recv: i32, send: i32) {
    let socket = stream.as_raw_socket() as usize;
    unsafe {
        setsockopt(socket, SOL_SOCKET, SO_RCVBUF, &recv, 4);
        setsockopt(socket, SOL_SOCKET, SO_SNDBUF, &send, 4);
    }
}
