//! Helpers of the session tests: players on a simulated LAN, timing 25 times faster than the originals.
#![allow(dead_code)]

use schnell::net::Net;
use schnell::sim::Lan;
use schnell::wire::{self, HEADER};
use schnell::{Com, Connect, Game, Timing, FAIL, OK};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const FAST: Timing = Timing { tick_ms: 2, step_ms: 20, tries: 10 };
/// Game id of both games.
pub const ID: [u8; 3] = [1, 1, 1];

pub fn ip(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(192, 168, 1, last)
}

pub fn addr(last: u8) -> u32 {
    wire::raw_address(ip(last))
}

pub fn player(lan: &Arc<Lan>, game: Game, last: u8) -> Com {
    player_with_id(lan, game, last, ID)
}

pub fn player_with_id(lan: &Arc<Lan>, game: Game, last: u8, id: [u8; 3]) -> Com {
    let net: Arc<dyn Net> = lan.station(ip(last));
    Com::new(game, id, net, FAST).expect("LAN thread")
}

/// Info block of a game: name, then padding to `len`.
pub fn info(name: &str, len: usize) -> Vec<u8> {
    let mut v = name.as_bytes().to_vec();
    v.resize(len, 0);
    v
}

/// The entries of search results: (address, TCP port, info).
pub fn entries(results: &[u8], count: i32) -> Vec<(u32, u16, Vec<u8>)> {
    let mut out = Vec::new();
    for i in 0..count as usize {
        let at = wire::info_block(results, i).expect("entry");
        let len = wire::get32(results, at + 16) as usize;
        out.push((
            wire::get32(results, at + 12),
            wire::get16(results, at + 10),
            results[at + 20..at + 20 + len].to_vec(),
        ));
    }
    assert_eq!(wire::info_block(results, count as usize), None, "end after {count} entries");
    out
}

/// A game message: header room, then `body`.
pub fn message(body: &[u8]) -> Vec<u8> {
    let mut m = vec![0u8; HEADER];
    m.extend_from_slice(body);
    m
}

/// Sends a game message; a full socket (0) is tried again, as the game would on its next frame.
pub fn send(com: &Com, conn: &mut Connect, body: &[u8]) {
    let mut m = message(body);
    let mut sent = 0;
    wait_for(|| match com.send(conn, &mut m, Some(&mut sent)) {
        OK => Some(()),
        FAIL => None,
        other => panic!("SendMessage = {other}"),
    });
    assert_eq!(sent as usize, m.len());
}

/// Waits (polls, as the game every frame) for the next game message; its body.
pub fn receive(com: &Com, conn: &mut Connect) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = vec![0u8; 0x40100];
    loop {
        let mut got = 0;
        match com.receive(conn, &mut buf, Some(&mut got)) {
            OK => {
                let got = got as usize;
                assert_eq!(&buf[..3], &ID, "id bytes");
                assert_eq!(buf[3], wire::MSG_GAME);
                assert_eq!(wire::get32(&buf, 4) as usize, got, "length field");
                return buf[HEADER..got].to_vec();
            }
            FAIL => {}
            other => panic!("ReceiveMessage = {other}"),
        }
        assert!(Instant::now() < deadline, "no message");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Polls `f` until it gives `Some`, at most 10 s.
pub fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}
