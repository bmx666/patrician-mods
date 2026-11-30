//! The bytes on the network, as the originals send them.

use schnell::wire::{self, END, JOIN_SIZE, LAN_HEADER, MAX_FOUND, SEARCH_SIZE};
use schnell::Game;
use std::net::Ipv4Addr;

const ID: [u8; 3] = [1, 1, 1];

#[test]
fn ports_of_the_games() {
    assert_eq!(wire::port(wire::TCP_PORT), 36936);
    assert_eq!(wire::port(wire::P2_UDP_PORT), 37192);
    assert_eq!(wire::port(wire::P3_UDP_PORT), 37704);
    assert_eq!(wire::raw_port(36936), 0x4890);
}

#[test]
fn addresses_are_memory_order() {
    let a = wire::raw_address(Ipv4Addr::new(192, 168, 1, 7));
    assert_eq!(a.to_le_bytes(), [192, 168, 1, 7]);
    assert_eq!(wire::address(a), Ipv4Addr::new(192, 168, 1, 7));
}

#[test]
fn versions() {
    assert_eq!(wire::version(Game::P2), 0x0100);
    assert_eq!(wire::version(Game::P3), 0x0101);
}

#[test]
fn announcement_layout() {
    let a = wire::raw_address(Ipv4Addr::new(10, 0, 0, 1));
    let p = wire::announcement(ID, 0x0100, 0x4890, a, b"Lubeck");
    let mut want = vec![1, 1, 1, wire::LAN_GAME, 0, 0, 0, 0, 0x00, 0x01, 0x90, 0x48, 10, 0, 0, 1, 6, 0, 0, 0];
    want.extend_from_slice(b"Lubeck");
    assert_eq!(p, want);
    // The info is cut to 0x800 bytes.
    let p = wire::announcement(ID, 0x0101, 0, a, &[7u8; 0x900]);
    assert_eq!(p.len(), LAN_HEADER + 0x800);
    assert_eq!(wire::get32(&p, 16), 0x800);
}

#[test]
fn search_layout() {
    let mut found = [END; MAX_FOUND];
    found[0] = wire::raw_address(Ipv4Addr::new(10, 0, 0, 2));
    let p = wire::search(ID, 0x0101, wire::raw_address(Ipv4Addr::new(10, 0, 0, 9)), &found);
    assert_eq!(p.len(), SEARCH_SIZE);
    assert_eq!(&p[..12], &[1, 1, 1, wire::LAN_SEARCH, 0, 0, 0, 0, 0x01, 0x01, 0, 0]);
    assert_eq!(&p[12..16], &[10, 0, 0, 9]);
    assert_eq!(&p[16..20], &[10, 0, 0, 2]);
    assert!(p[20..].iter().all(|&b| b == 0xff));
}

#[test]
fn join_layout() {
    let me = wire::raw_address(Ipv4Addr::new(10, 0, 0, 3));
    let server = wire::raw_address(Ipv4Addr::new(10, 0, 0, 1));
    let p = wire::join(ID, 0x0100, 0x4890, me, server, b"Hansa");
    assert_eq!(p.len(), JOIN_SIZE);
    assert_eq!(&p[..4], &[1, 1, 1, wire::LAN_JOIN]);
    assert_eq!(wire::get16(&p, 8), 0x0100);
    assert_eq!(wire::get16(&p, 10), 0x4890);
    assert_eq!(wire::get32(&p, 12), me);
    assert_eq!(wire::get32(&p, 16), server);
    assert_eq!(&p[20..25], b"Hansa");
    assert!(p[25..].iter().all(|&b| b == 0));
    // Join data longer than the packet are cut.
    let p = wire::join(ID, 0x0100, 0, me, server, &[9u8; 0x200]);
    assert!(p[LAN_HEADER..].iter().all(|&b| b == 9));
}

#[test]
fn info_block_walk() {
    let a = wire::announcement(ID, 0x0100, 1, 11, b"abc");
    let b = wire::announcement(ID, 0x0100, 2, 22, b"");
    let mut results = [a.clone(), b.clone()].concat();
    results.extend_from_slice(&END.to_le_bytes());
    assert_eq!(wire::info_block(&results, 0), Some(0));
    assert_eq!(wire::info_block(&results, 1), Some(a.len()));
    assert_eq!(wire::info_block(&results, 2), None);
    assert_eq!(wire::info_block(&END.to_le_bytes(), 0), None);
}

#[test]
fn message_header() {
    let mut m = [0u8; 12];
    wire::message_header(&mut m, ID, wire::MSG_GAME, 12);
    assert_eq!(m[..8], [1, 1, 1, 0xff, 12, 0, 0, 0]);
}
