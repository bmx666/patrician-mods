//! `SchnellTransfer.dll` of Patrician II: the 22 exports of the original (C++ names, `__cdecl`), over
//! [`schnell`]. Join protocol of P2: LAN join requests, the server connects to the client (`AcceptRequest` /
//! `KickRequest`). The three `Network_WAN_*` were stubs returning 1 in the original (no Internet play); so here.
//!
//! The game (`Patrician 2.exe` 1.1) imports 19 of them: `InitializeCom(1, 1, 1)`, `LAN_SearchForGames(.., 0x1068,
//! .., 0x4891)`, `LAN_StartGame(.., 0x40, 0x4890, 0x4891)`, `LAN_JoinGame(.., 8, 0x4891)` (ports in network byte
//! order: TCP 36936, UDP 37192).
// 32-bit Windows only, as the game.
#![cfg(all(windows, target_arch = "x86"))]
#![allow(clippy::missing_safety_doc)]

use core::ffi::c_void;
use schnell::exports as x;
use schnell::{Connect, Game};

#[export_name = "?Network_Initialize@@YAHXZ"]
pub extern "C" fn network_initialize() -> i32 {
    x::initialize()
}

#[export_name = "?Network_Shutdown@@YAXXZ"]
pub extern "C" fn network_shutdown() {
    x::shutdown()
}

#[export_name = "?Network_InitializeCom@@YAHEEEPAPAX@Z"]
pub unsafe extern "C" fn network_initialize_com(a: u8, b: u8, c: u8, out: *mut *mut c_void) -> i32 {
    x::initialize_com(Game::P2, a, b, c, out)
}

#[export_name = "?Network_ShutdownCom@@YAXPAX@Z"]
pub unsafe extern "C" fn network_shutdown_com(com: *mut c_void) {
    x::shutdown_com(com)
}

#[export_name = "?Network_InitConnect@@YAHPAXPAUNetwork_Connect@@@Z"]
pub unsafe extern "C" fn network_init_connect(_com: *mut c_void, conn: *mut Connect) -> i32 {
    x::init_connect(conn)
}

#[export_name = "?Network_CloseConnect@@YAHPAXPAUNetwork_Connect@@@Z"]
pub unsafe extern "C" fn network_close_connect(_com: *mut c_void, conn: *mut Connect) -> i32 {
    x::close_connect(conn)
}

#[export_name = "?Network_ConnectSettings@@YAHPAXPAUNetwork_Connect@@HHH@Z"]
pub unsafe extern "C" fn network_connect_settings(
    _com: *mut c_void,
    conn: *mut Connect,
    recv: i32,
    send: i32,
    size: i32,
) -> i32 {
    x::connect_settings(conn, recv, send, size)
}

#[export_name = "?Network_SendMessage@@YAHPAXPADHPAUNetwork_Connect@@PAH@Z"]
pub unsafe extern "C" fn network_send_message(
    com: *mut c_void,
    msg: *mut u8,
    len: i32,
    conn: *mut Connect,
    sent: *mut i32,
) -> i32 {
    x::send_message(com, msg, len, conn, sent)
}

#[export_name = "?Network_ReceiveMessage@@YAHPAXPADHPAUNetwork_Connect@@PAH@Z"]
pub unsafe extern "C" fn network_receive_message(
    com: *mut c_void,
    out: *mut u8,
    len: i32,
    conn: *mut Connect,
    got: *mut i32,
) -> i32 {
    x::receive_message(com, out, len, conn, got)
}

#[export_name = "?Network_LAN_StartGame@@YAHPAXPADHGG@Z"]
pub unsafe extern "C" fn network_lan_start_game(
    com: *mut c_void,
    info: *mut u8,
    len: i32,
    tcp_port: u16,
    udp_port: u16,
) -> i32 {
    x::start_game(com, info, len, tcp_port, udp_port)
}

#[export_name = "?Network_UpdateInfoBlock@@YAHPAXPADH@Z"]
pub unsafe extern "C" fn network_update_info_block(com: *mut c_void, info: *mut u8, len: i32) -> i32 {
    x::update_info_block(com, info, len)
}

#[export_name = "?Network_LAN_SearchForGames@@YAHPAXPADHPAHG@Z"]
pub unsafe extern "C" fn network_lan_search_for_games(
    com: *mut c_void,
    out: *mut u8,
    len: i32,
    count: *mut i32,
    udp_port: u16,
) -> i32 {
    x::search(com, out, len, count, udp_port)
}

#[export_name = "?Network_GetInfoBlock@@YAHPAXHPAPAD@Z"]
pub unsafe extern "C" fn network_get_info_block(com: *mut c_void, index: i32, entry: *mut *mut u8) -> i32 {
    x::get_info_block(com, index, entry)
}

#[export_name = "?Network_LAN_JoinGame@@YAHPAXPAUNetwork_Connect@@PAD2HG@Z"]
pub unsafe extern "C" fn network_lan_join_game(
    com: *mut c_void,
    conn: *mut Connect,
    entry: *mut u8,
    data: *mut u8,
    len: i32,
    udp_port: u16,
) -> i32 {
    x::lan_join_game(com, conn, entry, data, len, udp_port)
}

#[export_name = "?Network_CheckForRequests@@YAHPAXPADH@Z"]
pub unsafe extern "C" fn network_check_for_requests(com: *mut c_void, out: *mut u8, len: i32) -> i32 {
    x::check_for_requests(com, out, len)
}

#[export_name = "?Network_AcceptRequest@@YAHPAXPAUNetwork_Connect@@K@Z"]
pub unsafe extern "C" fn network_accept_request(com: *mut c_void, conn: *mut Connect, address: u32) -> i32 {
    x::accept_request(com, conn, address)
}

#[export_name = "?Network_KickRequest@@YAXPAXK@Z"]
pub unsafe extern "C" fn network_kick_request(com: *mut c_void, address: u32) {
    x::kick_request(com, address)
}

#[export_name = "?Network_StopRequestListening@@YAXPAX@Z"]
pub unsafe extern "C" fn network_stop_request_listening(com: *mut c_void) {
    x::stop_request_listening(com)
}

#[export_name = "?Network_GetIPAddress@@YAKPAX@Z"]
pub extern "C" fn network_get_ip_address(_com: *mut c_void) -> u32 {
    x::address()
}

#[export_name = "?Network_WAN_JoinGame@@YAHPAXPAIPAD2HKG@Z"]
pub extern "C" fn network_wan_join_game(
    _com: *mut c_void,
    _conn: *mut u32,
    _entry: *mut u8,
    _data: *mut u8,
    _len: i32,
    _address: u32,
    _port: u16,
) -> i32 {
    schnell::OK
}

#[export_name = "?Network_WAN_SearchForGames@@YAHPAXPADHKG@Z"]
pub extern "C" fn network_wan_search_for_games(
    _com: *mut c_void,
    _out: *mut u8,
    _len: i32,
    _address: u32,
    _port: u16,
) -> i32 {
    schnell::OK
}

#[export_name = "?Network_WAN_StartGame@@YAHPAXPADHG@Z"]
pub extern "C" fn network_wan_start_game(_com: *mut c_void, _info: *mut u8, _len: i32, _port: u16) -> i32 {
    schnell::OK
}
