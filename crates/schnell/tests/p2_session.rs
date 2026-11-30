//! Patrician II sessions on a simulated LAN: one server, several clients searching, joining (LAN join requests,
//! the server connects back), being kicked, and playing (messages both ways). Each player runs in its own thread,
//! as on its own PC.

mod common;

use common::*;
use schnell::sim::Lan;
use schnell::wire::{self, JOIN_SIZE, P2_UDP_PORT as UDP, TCP_PORT as TCP};
use schnell::{Com, Connect, Game, State, FAIL, IN_USE, NOT_READY, OK};
use std::thread;
use std::time::{Duration, Instant};

/// Search buffer size of the game.
const RESULTS: usize = 0x1068;
const INFO_LEN: usize = 0x40;

fn search(com: &Com) -> Vec<(u32, u16, Vec<u8>)> {
    let mut results = vec![0u8; RESULTS];
    let mut count = -1;
    assert_eq!(com.search(&mut results, &mut count, UDP), OK);
    entries(&results, count)
}

/// Searches until a game shows up (the server thread may start a bit later), then joins it with `name`.
fn search_and_join(com: &Com, name: &str) -> (i32, Connect, Vec<u8>) {
    let found = wait_for(|| {
        let f = search(com);
        (!f.is_empty()).then_some(f)
    });
    assert_eq!(found.len(), 1);
    let (server, port, info) = found[0].clone();
    assert_eq!((server, port), (addr(1), TCP));
    let mut entry = wire::announcement(com.id(), 0x0100, port, server, &info);
    entry.extend_from_slice(&wire::END.to_le_bytes());
    let mut conn = Connect::new();
    let result = com.join_lan(&mut conn, &entry, name.as_bytes(), UDP);
    (result, conn, info)
}

#[test]
fn two_players_join_one_is_kicked_then_they_play() {
    let lan = Lan::new();
    let server_lan = lan.clone();
    let server = thread::spawn(move || {
        let com = player(&server_lan, Game::P2, 1);
        assert_eq!(com.start_game(&info("Lubeck game", INFO_LEN), TCP, UDP), OK);
        assert_eq!(com.state(), State::Game);
        // Game loop of the server: join requests until two players are in and one was kicked.
        let mut players: Vec<(String, Connect)> = Vec::new();
        let mut kicked = 0;
        // A client repeats its request until it hears from the server: the game takes each player once.
        let mut known = Vec::new();
        let mut request = [0u8; JOIN_SIZE];
        let deadline = Instant::now() + Duration::from_secs(20);
        while players.len() < 2 || kicked < 1 {
            assert!(Instant::now() < deadline, "join requests missing");
            if com.check_for_requests(&mut request) != JOIN_SIZE as i32 {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            assert_eq!(&request[..4], &[1, 1, 1, wire::LAN_JOIN]);
            assert_eq!(wire::get32(&request, 16), addr(1), "addressed to this server");
            let from = wire::get32(&request, 12);
            if known.contains(&from) {
                continue;
            }
            known.push(from);
            let name = String::from_utf8_lossy(&request[20..]).trim_end_matches('\0').to_string();
            if name == "Cheater" {
                com.kick_request(from);
                kicked += 1;
            } else {
                let mut conn = Connect::new();
                assert_eq!(com.accept_request(&mut conn, from), OK, "{name}");
                assert_eq!(com.accept_request(&mut conn, from), IN_USE);
                players.push((name, conn));
            }
        }
        // More players: info updated for the next searches.
        assert_eq!(com.update_info(&info("Lubeck game, 3 players", INFO_LEN)), OK);
        // Play: one turn message to everybody, an answer from everybody.
        for (name, conn) in players.iter_mut() {
            send(&com, conn, format!("turn 1 for {name}").as_bytes());
        }
        let mut answers: Vec<String> = players
            .iter_mut()
            .map(|(_, conn)| String::from_utf8(receive(&com, conn)).unwrap())
            .collect();
        answers.sort();
        assert_eq!(answers, ["Albrecht done", "Bertha done"]);
        for (_, conn) in players.iter_mut() {
            send(&com, conn, b"game over");
        }
        // Last messages read by the clients before this side closes.
        thread::sleep(Duration::from_millis(200));
        com.stop_listening();
        for (_, mut conn) in players {
            schnell::connect::close(&mut conn);
        }
    });

    let client = |last: u8, name: &'static str| {
        let lan = lan.clone();
        thread::spawn(move || {
            let com = player(&lan, Game::P2, last);
            let (result, mut conn, info) = search_and_join(&com, name);
            assert!(info.starts_with(b"Lubeck game"));
            if name == "Cheater" {
                assert_eq!(result, FAIL, "kicked");
                assert!(!conn.is_open());
                assert_eq!(com.state(), State::Idle);
                return;
            }
            assert_eq!(result, OK, "{name} joined");
            assert!(conn.is_open());
            assert_eq!(com.state(), State::Game);
            assert!(!com.is_server());
            assert_eq!(receive(&com, &mut conn), format!("turn 1 for {name}").as_bytes());
            send(&com, &mut conn, format!("{name} done").as_bytes());
            assert_eq!(receive(&com, &mut conn), b"game over");
            schnell::connect::close(&mut conn);
        })
    };
    let a = client(2, "Albrecht");
    let b = client(3, "Bertha");
    let c = client(4, "Cheater");
    for t in [a, b, c] {
        t.join().unwrap();
    }
    server.join().unwrap();
}

#[test]
fn search_lists_every_server_of_the_game_once() {
    let lan = Lan::new();
    let s1 = player(&lan, Game::P2, 1);
    let s2 = player(&lan, Game::P2, 2);
    let other_game = player_with_id(&lan, Game::P2, 3, [9, 9, 9]);
    assert_eq!(s1.start_game(&info("one", INFO_LEN), TCP, UDP), OK);
    assert_eq!(s2.start_game(&info("two", 0x10), TCP, UDP), OK);
    assert_eq!(other_game.start_game(&info("three", INFO_LEN), TCP, UDP), OK);
    let client = player(&lan, Game::P2, 7);
    let mut found = search(&client);
    found.sort();
    assert_eq!(found.len(), 2, "each once, other game left out");
    assert_eq!(found[0], (addr(1), TCP, info("one", INFO_LEN)));
    assert_eq!(found[1], (addr(2), TCP, info("two", 0x10)));
    assert_eq!(client.state(), State::Idle);
    // A server does not search.
    let mut results = vec![0u8; RESULTS];
    let mut count = 5;
    assert_eq!(s1.search(&mut results, &mut count, UDP), FAIL);
    assert_eq!(count, 0);
    // Results that do not fit the buffer are left out.
    let mut small = vec![0u8; 0x400];
    assert_eq!(s1.update_info(&vec![1u8; 0x3f0]), OK);
    assert_eq!(client.search(&mut small, &mut count, UDP), OK);
    let found = entries(&small, count);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, addr(2));
}

#[test]
fn update_info_reaches_new_searches() {
    let lan = Lan::new();
    let server = player(&lan, Game::P2, 1);
    let client = player(&lan, Game::P2, 2);
    assert_eq!(client.update_info(b"not a server"), NOT_READY);
    assert_eq!(server.start_game(&info("v1", INFO_LEN), TCP, UDP), OK);
    assert_eq!(search(&client)[0].2, info("v1", INFO_LEN));
    // Another length: the announcement still reads.
    assert_eq!(server.update_info(b"version 2 of the info"), OK);
    assert_eq!(search(&client)[0].2, b"version 2 of the info");
    // Started already.
    assert_eq!(server.start_game(b"again", TCP, UDP), OK);
    assert_eq!(search(&client)[0].2, b"version 2 of the info");
}

#[test]
fn join_without_answer_fails_and_requests_stop_when_not_listening() {
    let lan = Lan::new();
    let server = player(&lan, Game::P2, 1);
    assert_eq!(server.start_game(&info("quiet", INFO_LEN), TCP, UDP), OK);
    server.stop_listening();
    let client = player(&lan, Game::P2, 2);
    let found = search(&client);
    let entry = wire::announcement(client.id(), 0x0100, found[0].1, found[0].0, &found[0].2);
    let mut conn = Connect::new();
    let started = Instant::now();
    assert_eq!(client.join_lan(&mut conn, &entry, b"anyone?", UDP), FAIL);
    assert!(started.elapsed() >= Duration::from_millis((FAST.step_ms * FAST.tries) as u64));
    assert!(!conn.is_open());
    assert_eq!(server.check_for_requests(&mut [0u8; JOIN_SIZE]), FAIL, "not listening: no request kept");
    assert_eq!(client.state(), State::Idle);
}

#[test]
fn requests_are_kept_once_per_player_and_given_last_first() {
    let lan = Lan::new();
    let server = player(&lan, Game::P2, 1);
    assert_eq!(server.start_game(&info("busy", INFO_LEN), TCP, UDP), OK);
    // Two clients asking without being answered (the game never accepts): their requests repeat.
    let joins: Vec<_> = [2u8, 3]
        .into_iter()
        .map(|last| {
            let lan = lan.clone();
            thread::spawn(move || {
                let com = player(&lan, Game::P2, last);
                let entry = wire::announcement(com.id(), 0x0100, TCP, addr(1), &info("busy", INFO_LEN));
                let mut conn = Connect::new();
                com.join_lan(&mut conn, &entry, &[last], UDP)
            })
        })
        .collect();
    let results: Vec<i32> = joins.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(results, [FAIL, FAIL], "nobody accepted");
    let mut seen = Vec::new();
    let mut out = [0u8; JOIN_SIZE + 10];
    while server.check_for_requests(&mut out) == JOIN_SIZE as i32 {
        seen.push(wire::get32(&out, 12));
    }
    seen.sort();
    assert_eq!(seen, [addr(2), addr(3)], "one request per player");
    assert_eq!(server.check_for_requests(&mut [0u8; 0x100]), FAIL, "buffer too small");
}

#[test]
fn accept_of_a_player_not_listening_fails() {
    let lan = Lan::new();
    let server = player(&lan, Game::P2, 1);
    assert_eq!(server.start_game(&info("x", INFO_LEN), TCP, UDP), OK);
    let mut conn = Connect::new();
    assert_eq!(server.accept_request(&mut conn, addr(99)), FAIL);
    assert!(!conn.is_open());
    // Kick of nobody: nothing happens.
    server.kick_request(addr(99));
}
