//! Patrician III sessions on a simulated LAN: a server listening, several clients searching and connecting
//! (`JoinServer`), the server taking them (`CheckForNewClients`), then rounds of messages, with TCP streams cut
//! into small pieces. Each player runs in its own thread, as on its own PC.

mod common;

use common::*;
use schnell::sim::Lan;
use schnell::wire::{self, P3_UDP_PORT as UDP, TCP_PORT as TCP};
use schnell::{connect, Com, Connect, Game, State, FAIL, IN_USE, OK};
use std::thread;
use std::time::{Duration, Instant};

/// Search buffer size of the game.
const RESULTS: usize = 0x1770;
const INFO_LEN: usize = 100;
const CLIENTS: u8 = 3;
const ROUNDS: usize = 5;

fn search(com: &Com) -> Vec<(u32, u16, Vec<u8>)> {
    let mut results = vec![0u8; RESULTS];
    let mut count = -1;
    assert_eq!(com.search(&mut results, &mut count, UDP), OK);
    entries(&results, count)
}

/// The settings the game gives every connection.
fn game_settings(conn: &mut Connect) {
    assert_eq!(connect::settings(conn, 0x20000, 0x10000, 0x1000), OK);
}

#[test]
fn three_players_join_and_play_rounds() {
    let lan = Lan::with_chunk(13);
    let server_lan = lan.clone();
    let server = thread::spawn(move || {
        let com = player(&server_lan, Game::P3, 1);
        assert_eq!(com.start_listening(), FAIL, "not a server yet");
        assert_eq!(com.start_game(&info("Visby, 4 seats", INFO_LEN), TCP, UDP), OK);
        assert_eq!(com.start_listening(), OK);
        assert_eq!(com.start_listening(), FAIL, "listening already");
        // Lobby: take clients as they come.
        let mut clients: Vec<(u32, Connect)> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while clients.len() < CLIENTS as usize {
            assert!(Instant::now() < deadline, "clients missing");
            let mut conn = Connect::new();
            let mut from = 0;
            match com.check_for_new_clients(&mut conn, &mut from) {
                OK => {
                    game_settings(&mut conn);
                    clients.push((from, conn));
                    let seats = format!("Visby, {} seats", 4 - 1 - clients.len());
                    assert_eq!(com.update_info(&info(&seats, INFO_LEN)), OK);
                }
                FAIL => {
                    assert!(!conn.is_open());
                    thread::sleep(Duration::from_millis(2));
                }
                other => panic!("CheckForNewClients = {other}"),
            }
        }
        com.stop_listening();
        let mut froms: Vec<u32> = clients.iter().map(|(a, _)| *a).collect();
        froms.sort();
        assert_eq!(froms, (2..2 + CLIENTS).map(addr).collect::<Vec<_>>());
        // Rounds: the server sends the turn (with several messages at once), every client answers.
        for round in 0..ROUNDS {
            for (from, conn) in clients.iter_mut() {
                send(&com, conn, format!("round {round}").as_bytes());
                send(&com, conn, &vec![round as u8; 300 * round]);
                send(&com, conn, &from.to_le_bytes());
            }
            for (from, conn) in clients.iter_mut() {
                let answer = receive(&com, conn);
                assert_eq!(answer, format!("{} played round {round}", wire::address(*from)).as_bytes());
            }
        }
        for (_, conn) in clients.iter_mut() {
            send(&com, conn, b"bye");
        }
        thread::sleep(Duration::from_millis(200));
        for (_, mut conn) in clients {
            connect::close(&mut conn);
        }
    });

    let clients: Vec<_> = (2..2 + CLIENTS)
        .map(|last| {
            let lan = lan.clone();
            thread::spawn(move || {
                let com = player(&lan, Game::P3, last);
                let found = wait_for(|| {
                    let f = search(&com);
                    (!f.is_empty()).then_some(f)
                });
                assert_eq!(found.len(), 1);
                let (server, port, info) = &found[0];
                assert_eq!((*server, *port), (addr(1), TCP));
                assert!(info.starts_with(b"Visby, "));
                let mut conn = Connect::new();
                // The server may still be starting to listen.
                wait_for(|| (com.join_server(&mut conn, *server, *port) == OK).then_some(()));
                assert_eq!(com.state(), State::Game);
                assert_eq!(com.join_server(&mut conn, *server, *port), IN_USE);
                game_settings(&mut conn);
                for round in 0..ROUNDS {
                    assert_eq!(receive(&com, &mut conn), format!("round {round}").as_bytes());
                    assert_eq!(receive(&com, &mut conn), vec![round as u8; 300 * round]);
                    assert_eq!(receive(&com, &mut conn), addr(last).to_le_bytes(), "the server knows us");
                    send(&com, &mut conn, format!("{} played round {round}", ip(last)).as_bytes());
                }
                assert_eq!(receive(&com, &mut conn), b"bye");
                connect::close(&mut conn);
            })
        })
        .collect();
    for t in clients {
        t.join().unwrap();
    }
    server.join().unwrap();
}

#[test]
fn info_seen_by_a_later_search() {
    let lan = Lan::new();
    let server = player(&lan, Game::P3, 1);
    assert_eq!(server.start_game(&info("4 seats", INFO_LEN), TCP, UDP), OK);
    let client = player(&lan, Game::P3, 2);
    assert_eq!(search(&client)[0].2, info("4 seats", INFO_LEN));
    assert_eq!(server.update_info(&info("1 seat", INFO_LEN)), OK);
    assert_eq!(search(&client)[0].2, info("1 seat", INFO_LEN));
}

#[test]
fn p2_and_p3_do_not_mix_on_the_lan() {
    // The originals do not check the version of a LAN packet (neither does this crate): the different UDP
    // ports of the games keep them apart.
    let lan = Lan::new();
    let p2 = player(&lan, Game::P2, 1);
    assert_eq!(p2.start_game(&info("p2", INFO_LEN), TCP, wire::P2_UDP_PORT), OK);
    let p3 = player(&lan, Game::P3, 2);
    assert!(search(&p3).is_empty());
}

#[test]
fn join_of_nobody_and_listening_again() {
    let lan = Lan::new();
    let client = player(&lan, Game::P3, 2);
    let mut conn = Connect::new();
    assert_eq!(client.join_server(&mut conn, addr(1), TCP), FAIL);
    assert!(!conn.is_open());
    assert_eq!(client.state(), State::Idle);
    let server = player(&lan, Game::P3, 1);
    assert_eq!(server.start_game(&info("x", INFO_LEN), TCP, UDP), OK);
    assert_eq!(server.start_listening(), OK);
    server.stop_listening();
    assert_eq!(client.join_server(&mut conn, addr(1), TCP), FAIL, "not listening");
    assert_eq!(server.start_listening(), OK, "listening again");
    assert_eq!(client.join_server(&mut conn, addr(1), TCP), OK);
    let mut taken = Connect::new();
    let mut from = 0;
    assert_eq!(server.check_for_new_clients(&mut taken, &mut from), OK);
    assert_eq!(from, addr(2));
    assert_eq!(server.check_for_new_clients(&mut Connect::new(), &mut from), FAIL);
    send(&client, &mut conn, b"hello");
    assert_eq!(receive(&server, &mut taken), b"hello");
}

#[test]
fn a_second_session_on_the_same_station_cannot_take_the_ports() {
    let lan = Lan::new();
    let first = player(&lan, Game::P3, 1);
    let second = player(&lan, Game::P3, 1);
    assert_eq!(first.start_game(b"one", TCP, UDP), OK);
    assert_eq!(second.start_game(b"two", TCP, UDP), FAIL, "UDP port taken");
    assert_eq!(first.start_listening(), OK);
    drop(first);
    assert_eq!(second.start_game(b"two", TCP, UDP), OK, "ports free after ShutdownCom");
    assert_eq!(second.start_listening(), OK);
}
