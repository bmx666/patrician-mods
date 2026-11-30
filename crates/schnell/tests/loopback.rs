//! The real sockets ([`StdNet`]) on 127.0.0.1: a P3 server and two clients over TCP, messages of every size.
//! (UDP broadcast is left out: it needs a LAN.)

mod common;

use common::{receive, send, ID};
use schnell::net::{Net, StdNet};
use schnell::wire;
use schnell::{connect, Com, Connect, Game, Timing, FAIL, OK};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn local() -> Arc<dyn Net> {
    Arc::new(StdNet { address: wire::raw_address(Ipv4Addr::LOCALHOST) })
}

/// A TCP port free now (as the game would pass it).
fn free_port() -> u16 {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    wire::raw_port(l.local_addr().unwrap().port())
}

#[test]
fn server_and_two_clients_on_loopback() {
    let tcp = free_port();
    // UDP port 0: any free port.
    let server = Com::new(Game::P3, ID, local(), Timing::ORIGINAL).unwrap();
    assert_eq!(server.start_game(b"loopback", tcp, 0), OK);
    assert_eq!(server.start_listening(), OK);
    let home = wire::raw_address(Ipv4Addr::LOCALHOST);
    let clients: Vec<_> = (0..2u8)
        .map(|n| {
            thread::spawn(move || {
                let com = Com::new(Game::P3, ID, local(), Timing::ORIGINAL).unwrap();
                let mut conn = Connect::new();
                assert_eq!(com.join_server(&mut conn, home, tcp), OK);
                assert_eq!(connect::settings(&mut conn, 0x20000, 0x10000, 0x1000), OK);
                // Sizes around the buffer and the socket buffers.
                for size in [0usize, 1, 100, 0x0ff8, 0x1000, 0x5000, 0x30000] {
                    let body: Vec<u8> = (0..size).map(|i| (i as u8).wrapping_mul(n + 3)).collect();
                    send(&com, &mut conn, &body);
                }
                assert_eq!(receive(&com, &mut conn), [b"done ".as_slice(), &[n]].concat());
                connect::close(&mut conn);
            })
        })
        .collect();
    let mut conns = Vec::new();
    while conns.len() < 2 {
        let mut conn = Connect::new();
        let mut from = 0;
        if server.check_for_new_clients(&mut conn, &mut from) == OK {
            assert_eq!(from, home);
            assert_eq!(connect::settings(&mut conn, 0x20000, 0x10000, 0x1000), OK);
            conns.push(conn);
        } else {
            thread::sleep(Duration::from_millis(1));
        }
    }
    for conn in conns.iter_mut() {
        let mut n = None;
        for size in [0usize, 1, 100, 0x0ff8, 0x1000, 0x5000, 0x30000] {
            let body = receive(&server, conn);
            assert_eq!(body.len(), size);
            if size > 1 {
                // Client number from the pattern: byte 1 = n + 3.
                let k = body[1] - 3;
                assert_eq!(*n.get_or_insert(k), k);
                assert!(body.iter().enumerate().all(|(i, &b)| b == (i as u8).wrapping_mul(k + 3)));
            }
        }
        send(&server, conn, &[b"done ".as_slice(), &[n.unwrap()]].concat());
    }
    for t in clients {
        t.join().unwrap();
    }
    for mut conn in conns {
        assert_eq!(server.receive(&mut conn, &mut [0u8; 64], None), FAIL, "client gone");
        connect::close(&mut conn);
    }
}
