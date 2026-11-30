//! The bytes on the network, as both originals send them. Multi-byte fields are little-endian (x86 memory); ports
//! and addresses are stored as the game passes them, and the game passes them in network byte order already
//! (`sin_port` / `sin_addr` are set from them unchanged): see [`port`] and [`address`].
//!
//! LAN packets (UDP broadcast to 255.255.255.255 on the game's UDP port), header of [`LAN_HEADER`] bytes:
//!
//! | Offset | Size | Announcement ([`LAN_GAME`]) | Search ([`LAN_SEARCH`]) | Join request ([`LAN_JOIN`], P2) |
//! |---|---|---|---|---|
//! | 0 | 3 | game id (`Network_InitializeCom`, 1 1 1) | same | same |
//! | 3 | 1 | type | type | type |
//! | 4 | 4 | not set (0 here) | not set | not set |
//! | 8 | 2 | [`version`]: 0x0100 P2, 0x0101 P3 | same | same |
//! | 10 | 2 | TCP port of the game | not set | TCP port of the game |
//! | 12 | 4 | address of the sender | same | same |
//! | 16 | 4 | info length `n` (at most [`MAX_INFO`]) | servers found so far, 20 slots ([`END`] = free) | address of the server |
//! | 20 | `n` | info of the game (`StartGame` / `UpdateInfoBlock`) | (packet is [`SEARCH_SIZE`] bytes) | join data (packet is [`JOIN_SIZE`] bytes) |
//!
//! A server answers a search whose list lacks its address with its announcement (broadcast too); the searching
//! client adds the sender to its list (so the next searches of the same round leave it out) and keeps the
//! announcement. Search results in the game's buffer: the announcements back to back, then the dword [`END`].
//!
//! TCP messages: header of [`HEADER`] bytes = game id (3), type (1: [`MSG_GAME`] for the game's messages,
//! [`MSG_ACCEPTED`] / [`MSG_KICKED`] for the P2 join), length of the whole message (dword), then the game's data.
//! Messages follow each other on the stream; the receiver checks the first two id bytes.

use std::net::Ipv4Addr;

/// TCP message header: id (3), type (1), length with the header (4).
pub const HEADER: usize = 8;
/// Message type of the game's messages (`Network_SendMessage`).
pub const MSG_GAME: u8 = 0xff;
/// P2: the server took the join request (sent by `AcceptRequest`).
pub const MSG_ACCEPTED: u8 = 5;
/// P2: the server refused the join request (sent by `KickRequest`).
pub const MSG_KICKED: u8 = 6;

/// LAN packet header.
pub const LAN_HEADER: usize = 0x14;
/// LAN packet: a server announces its game.
pub const LAN_GAME: u8 = 1;
/// LAN packet: a client looks for games.
pub const LAN_SEARCH: u8 = 3;
/// LAN packet (P2): a client asks a server to take it.
pub const LAN_JOIN: u8 = 4;
/// Size of a search packet.
pub const SEARCH_SIZE: usize = 0x60;
/// Size of a join request; the join data take the rest ([`JOIN_SIZE`] - [`LAN_HEADER`] bytes).
pub const JOIN_SIZE: usize = 0x114;
/// Largest info of a game.
pub const MAX_INFO: usize = 0x800;
/// Servers a search keeps apart (slots of the search packet).
pub const MAX_FOUND: usize = 20;
/// P2: join requests a server keeps until the game reads them.
pub const MAX_REQUESTS: usize = 20;
/// Size of the receive buffer of LAN packets.
pub const UDP_BUFFER: usize = 0xa00;
/// End of the search results; free slot of the servers found.
pub const END: u32 = 0xffff_ffff;
/// Smallest search buffer `SearchForGames` takes.
pub const MIN_RESULTS: usize = 0x400;

/// Ports the games pass (network byte order already, see [`port`]): P2 and P3 TCP 0x4890 (36936).
pub const TCP_PORT: u16 = 0x4890;
/// P2 UDP port 0x4891 (37192).
pub const P2_UDP_PORT: u16 = 0x4891;
/// P3 UDP port 0x4893 (37704).
pub const P3_UDP_PORT: u16 = 0x4893;

pub fn get16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

pub fn get32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

pub fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Port number of a port the game passes (stored into `sin_port` unchanged: its memory bytes are the port in
/// network byte order). 0x4890 -> 36936.
pub fn port(raw: u16) -> u16 {
    u16::from_be_bytes(raw.to_le_bytes())
}

/// The value the game would pass for port `port` (inverse of [`port`]).
pub fn raw_port(port: u16) -> u16 {
    u16::from_le_bytes(port.to_be_bytes())
}

/// IPv4 address of an address dword (`sin_addr` / `h_addr_list[0]` read as a dword).
pub fn address(raw: u32) -> Ipv4Addr {
    Ipv4Addr::from(raw.to_le_bytes())
}

/// Address dword of an IPv4 address (inverse of [`address`]).
pub fn raw_address(ip: Ipv4Addr) -> u32 {
    u32::from_le_bytes(ip.octets())
}

/// Protocol version of the LAN packets.
pub fn version(game: crate::Game) -> u16 {
    match game {
        crate::Game::P2 => 0x0100,
        crate::Game::P3 => 0x0101,
    }
}

/// Both first id bytes equal (the check of the originals).
pub fn same_game(packet: &[u8], id: [u8; 3]) -> bool {
    packet.len() >= 2 && packet[0] == id[0] && packet[1] == id[1]
}

fn lan_header(packet: &mut [u8], id: [u8; 3], kind: u8, version: u16, port: u16, address: u32) {
    packet[..3].copy_from_slice(&id);
    packet[3] = kind;
    put16(packet, 8, version);
    put16(packet, 10, port);
    put32(packet, 12, address);
}

/// Announcement of a server: `info` cut to [`MAX_INFO`].
pub fn announcement(id: [u8; 3], version: u16, port: u16, address: u32, info: &[u8]) -> Vec<u8> {
    let info = &info[..info.len().min(MAX_INFO)];
    let mut p = vec![0u8; LAN_HEADER + info.len()];
    lan_header(&mut p, id, LAN_GAME, version, port, address);
    put32(&mut p, 16, info.len() as u32);
    p[LAN_HEADER..].copy_from_slice(info);
    p
}

/// Search packet with the servers found so far.
pub fn search(id: [u8; 3], version: u16, address: u32, found: &[u32; MAX_FOUND]) -> [u8; SEARCH_SIZE] {
    let mut p = [0u8; SEARCH_SIZE];
    lan_header(&mut p, id, LAN_SEARCH, version, 0, address);
    for (i, &a) in found.iter().enumerate() {
        put32(&mut p, 16 + 4 * i, a);
    }
    p
}

/// Join request of a client (P2) to `server`; `data` cut to the room of the packet.
pub fn join(id: [u8; 3], version: u16, port: u16, address: u32, server: u32, data: &[u8]) -> [u8; JOIN_SIZE] {
    let mut p = [0u8; JOIN_SIZE];
    lan_header(&mut p, id, LAN_JOIN, version, port, address);
    put32(&mut p, 16, server);
    let n = data.len().min(JOIN_SIZE - LAN_HEADER);
    p[LAN_HEADER..LAN_HEADER + n].copy_from_slice(&data[..n]);
    p
}

/// Offset of entry `index` of search results; `None` past the last one (the walk of `Network_GetInfoBlock`).
pub fn info_block(results: &[u8], index: usize) -> Option<usize> {
    let mut at = 0usize;
    for i in 0.. {
        if at + LAN_HEADER > results.len() || get32(results, at) == END {
            return None;
        }
        if i == index {
            return Some(at);
        }
        at += LAN_HEADER + get32(results, at + 16) as usize;
    }
    None
}

/// Writes the header of a TCP message into `msg` (at least [`HEADER`] bytes).
pub fn message_header(msg: &mut [u8], id: [u8; 3], kind: u8, len: u32) {
    msg[..3].copy_from_slice(&id);
    msg[3] = kind;
    put32(msg, 4, len);
}
