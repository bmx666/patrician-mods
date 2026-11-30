//! Message framing of `SendMessage` / `ReceiveMessage` over TCP streams cut anywhere.

mod common;

use common::*;
use schnell::sim::Lan;
use schnell::wire::{self, HEADER};
use schnell::{connect, Connect, Game, BAD_PARAMETER, FAIL, NO_SOCKET, OK};
use std::sync::Arc;

/// A connected pair (`a` connected to `b`) on `lan`.
fn pair(lan: &Arc<Lan>) -> (Connect, Connect) {
    let (na, nb) = (lan.station(ip(1)), lan.station(ip(2)));
    let listener = nb.listen(4000).unwrap();
    let mut a = Connect::new();
    connect::attach(&mut a, na.connect(addr(2), 4000).unwrap());
    let (stream, from) = listener.accept().unwrap();
    assert_eq!(from, addr(1));
    let mut b = Connect::new();
    connect::attach(&mut b, stream);
    (a, b)
}

#[test]
fn messages_cut_into_pieces_arrive_whole() {
    for chunk in [1, 3, 7, 8, 9, 64] {
        let lan = Lan::with_chunk(chunk);
        let com = player(&lan, Game::P3, 9);
        let (mut a, mut b) = pair(&lan);
        assert_eq!(connect::settings(&mut b, 0x2000, 0x2000, 0x40), OK);
        let bodies: Vec<Vec<u8>> = (0..20u8).map(|i| (0..i as usize * 5).map(|j| j as u8 ^ i).collect()).collect();
        // All sent before any is read: they arrive back to back on the stream.
        for body in &bodies {
            send(&com, &mut a, body);
        }
        for body in &bodies {
            assert_eq!(&receive(&com, &mut b), body, "chunk {chunk}");
        }
        connect::close(&mut a);
        connect::close(&mut b);
    }
}

#[test]
fn message_longer_than_the_buffer() {
    let lan = Lan::with_chunk(100);
    let com = player(&lan, Game::P2, 9);
    let (mut a, mut b) = pair(&lan);
    assert_eq!(connect::settings(&mut b, 0, 0, 0x100), OK);
    let big: Vec<u8> = (0..0x3000).map(|i| (i * 7) as u8).collect();
    send(&com, &mut a, &big);
    send(&com, &mut a, b"after");
    assert_eq!(receive(&com, &mut b), big);
    assert_eq!(receive(&com, &mut b), b"after");
}

#[test]
fn message_longer_than_the_game_buffer_waits() {
    let lan = Lan::new();
    let com = player(&lan, Game::P3, 9);
    let (mut a, mut b) = pair(&lan);
    send(&com, &mut a, &[5u8; 100]);
    let mut small = [0u8; 50];
    for _ in 0..3 {
        assert_eq!(com.receive(&mut b, &mut small, None), FAIL);
    }
    // A buffer large enough gets it.
    assert_eq!(receive(&com, &mut b), vec![5u8; 100]);
}

#[test]
fn bytes_of_another_game_are_dropped() {
    let lan = Lan::new();
    let other = player_with_id(&lan, Game::P3, 8, [2, 2, 2]);
    let com = player(&lan, Game::P3, 9);
    let (mut a, mut b) = pair(&lan);
    let mut m = message(b"foreign");
    assert_eq!(other.send(&mut a, &mut m, None), OK);
    let mut buf = [0u8; 64];
    wait_for(|| {
        let r = com.receive(&mut b, &mut buf, None);
        assert_eq!(r, FAIL);
        (b.used == 0).then_some(())
    });
    send(&com, &mut a, b"ours");
    assert_eq!(receive(&com, &mut b), b"ours");
}

#[test]
fn join_messages_are_not_game_messages() {
    let lan = Lan::new();
    let com = player(&lan, Game::P2, 9);
    let (mut a, mut b) = pair(&lan);
    let mut accepted = [0u8; HEADER];
    assert_eq!(connect::send(&mut a, ID, wire::MSG_ACCEPTED, &mut accepted), Ok(HEADER));
    send(&com, &mut a, b"game");
    let mut buf = [0u8; 64];
    let mut got = -5;
    // The "accepted" message: taken, length given, but 0.
    wait_for(|| match com.receive(&mut b, &mut buf, Some(&mut got)) {
        FAIL if got == HEADER as i32 => Some(()),
        FAIL => None,
        other => panic!("{other}"),
    });
    assert_eq!(buf[3], wire::MSG_ACCEPTED);
    assert_eq!(receive(&com, &mut b), b"game");
}

#[test]
fn results_without_a_socket_or_room() {
    let lan = Lan::new();
    let p2 = player(&lan, Game::P2, 1);
    let p3 = player(&lan, Game::P3, 2);
    let mut none = Connect::new();
    let mut m = message(b"x");
    let mut sent = 7;
    assert_eq!(p2.send(&mut none, &mut m, Some(&mut sent)), NO_SOCKET);
    assert_eq!(sent, 7, "P2 leaves the count");
    assert_eq!(p3.send(&mut none, &mut m, Some(&mut sent)), NO_SOCKET);
    assert_eq!(sent, -1, "P3 sets -1");
    assert_eq!(p3.receive(&mut none, &mut [0u8; 16], None), NO_SOCKET);
    assert_eq!(connect::settings(&mut none, 1, 1, 1), NO_SOCKET);
    let (mut a, _b) = pair(&lan);
    assert_eq!(p3.send(&mut a, &mut [0u8; 7], None), BAD_PARAMETER);
}

#[test]
fn closed_connection_gives_no_message() {
    let lan = Lan::new();
    let com = player(&lan, Game::P3, 9);
    let (mut a, mut b) = pair(&lan);
    send(&com, &mut a, b"last");
    connect::close(&mut a);
    assert!(!a.is_open() && a.buffer.is_null() && a.size == 0);
    assert_eq!(receive(&com, &mut b), b"last");
    assert_eq!(com.receive(&mut b, &mut [0u8; 64], None), FAIL);
    let mut m = message(b"to nobody");
    assert_eq!(com.send(&mut b, &mut m, None), schnell::SEND_FAILED);
}

#[test]
fn settings_keep_buffered_bytes() {
    let lan = Lan::with_chunk(5);
    let com = player(&lan, Game::P3, 9);
    let (mut a, mut b) = pair(&lan);
    assert_eq!(connect::settings(&mut b, 0, 0, 0x20), OK);
    send(&com, &mut a, &[3u8; 24]);
    // Part of the message in the buffer, then a bigger buffer.
    let _ = com.receive(&mut b, &mut [0u8; 64], None);
    assert!(b.used > 0);
    assert_eq!(connect::settings(&mut b, 0, 0, 0x1000), OK);
    assert_eq!(b.size, 0x1000);
    assert_eq!(receive(&com, &mut b), vec![3u8; 24]);
    // Never smaller.
    assert_eq!(connect::settings(&mut b, 0, 0, 0x10), OK);
    assert_eq!(b.size, 0x1000);
}
