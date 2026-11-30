//! A network session of the game (`Network_InitializeCom`): state, LAN thread, search, join, listen.

use crate::connect::{self, Connect, DEFAULT_BUFFER};
use crate::net::{Datagram, Listener, Net};
use crate::wire::{self, END, JOIN_SIZE, LAN_HEADER, MAX_FOUND, MAX_INFO, MAX_REQUESTS, SEARCH_SIZE};
use crate::{BAD_PARAMETER, FAIL, IN_USE, NOT_READY, OK};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Which game's DLL (export set, protocol version, join protocol).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Game {
    P2,
    P3,
}

/// Timing of the originals; tests run it faster.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Period of the LAN thread (10 ms).
    pub tick_ms: u32,
    /// Pause between search packets, join requests, connect / accept tries (500 ms).
    pub step_ms: u32,
    /// Search packets, connect / accept tries, waits for the join answer (10).
    pub tries: u32,
}

impl Timing {
    pub const ORIGINAL: Self = Self { tick_ms: 10, step_ms: 500, tries: 10 };
}

/// State of a session (the originals' numbers in brackets).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Nothing going on (1).
    Idle,
    /// In a game: server after `StartGame`, client after a join (2).
    Game,
    /// `SearchForGames` running (4).
    Search,
    /// P2: `LAN_JoinGame` running (5).
    Join,
}

struct Join {
    packet: [u8; JOIN_SIZE],
    timer: i32,
    left: i32,
}

struct Inner {
    state: State,
    server: bool,
    /// Server takes join requests (P2) / connections (P3).
    listening: bool,
    udp: Option<Box<dyn Datagram>>,
    /// TCP port as the game passes it: own game (server), the server's (client).
    tcp_port: u16,
    announcement: Vec<u8>,
    requests: Vec<[u8; JOIN_SIZE]>,
    listener: Option<Box<dyn Listener>>,
    found: [u32; MAX_FOUND],
    results: Vec<u8>,
    results_count: i32,
    results_room: i64,
    join: Option<Join>,
}

struct Shared {
    game: Game,
    id: [u8; 3],
    address: u32,
    net: Arc<dyn Net>,
    timing: Timing,
    stop: AtomicBool,
    inner: Mutex<Inner>,
}

/// A session: the opaque handle of the game.
pub struct Com {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn sleep(ms: u32) {
    thread::sleep(Duration::from_millis(ms as u64));
}

impl Com {
    /// `Network_InitializeCom(id[0], id[1], id[2])`: a session and its LAN thread; `None` when the thread cannot
    /// start.
    pub fn new(game: Game, id: [u8; 3], net: Arc<dyn Net>, timing: Timing) -> Option<Com> {
        let inner = Inner {
            state: State::Idle,
            server: false,
            listening: false,
            udp: None,
            tcp_port: 0,
            announcement: Vec::new(),
            requests: Vec::new(),
            listener: None,
            found: [END; MAX_FOUND],
            results: Vec::new(),
            results_count: 0,
            results_room: 0,
            join: None,
        };
        let address = net.address();
        let shared =
            Arc::new(Shared { game, id, address, net, timing, stop: AtomicBool::new(false), inner: Mutex::new(inner) });
        let worker = shared.clone();
        let thread = thread::Builder::new().name("schnell-lan".into()).spawn(move || worker.run()).ok()?;
        Some(Com { shared, thread: Some(thread) })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared.lock()
    }

    pub fn game(&self) -> Game {
        self.shared.game
    }

    pub fn id(&self) -> [u8; 3] {
        self.shared.id
    }

    /// Own address dword.
    pub fn address(&self) -> u32 {
        self.shared.address
    }

    pub fn state(&self) -> State {
        self.lock().state
    }

    pub fn is_server(&self) -> bool {
        self.lock().server
    }

    fn timing(&self) -> Timing {
        self.shared.timing
    }

    fn open_udp(&self, inner: &mut Inner, raw_port: u16) -> bool {
        inner.udp = None;
        inner.udp = self.shared.net.udp(wire::port(raw_port)).ok();
        inner.udp.is_some()
    }

    /// `StartGame(info, tcp_port, udp_port)`: become the server of a game announced with `info`. 1 when started
    /// (or in a game already), 0 when the UDP port cannot be opened.
    pub fn start_game(&self, info: &[u8], tcp_port: u16, udp_port: u16) -> i32 {
        let s = &self.shared;
        let mut inner = self.lock();
        inner.tcp_port = tcp_port;
        if inner.state == State::Game {
            return OK;
        }
        inner.announcement = wire::announcement(s.id, wire::version(s.game), tcp_port, s.address, info);
        if !self.open_udp(&mut inner, udp_port) {
            return FAIL;
        }
        inner.state = State::Game;
        inner.listening = true;
        inner.server = true;
        OK
    }

    /// `UpdateInfoBlock(info)`: new info for the next announcements; 400 when not a server.
    ///
    /// The originals leave the info length of the announcement as `StartGame` set it, so a new length made their
    /// announcements unreadable (searches dropped them); here it follows the info.
    pub fn update_info(&self, info: &[u8]) -> i32 {
        let s = &self.shared;
        let mut inner = self.lock();
        if !inner.server {
            return NOT_READY;
        }
        let tcp_port = inner.tcp_port;
        inner.announcement = wire::announcement(s.id, wire::version(s.game), tcp_port, s.address, info);
        OK
    }

    /// `SearchForGames(buffer, &count, udp_port)`: [`Timing::tries`] search packets, [`Timing::step_ms`] apart
    /// (blocking); `out` gets the announcements of the servers that answered, then [`END`]. 1 when searched, 0 on
    /// a server or when the UDP port cannot be opened, 666 when `out` is below [`wire::MIN_RESULTS`] bytes.
    pub fn search(&self, out: &mut [u8], count: &mut i32, udp_port: u16) -> i32 {
        if out.len() < wire::MIN_RESULTS {
            return BAD_PARAMETER;
        }
        *count = 0;
        wire::put32(out, 0, END);
        let s = &self.shared;
        {
            let mut inner = self.lock();
            if inner.server || !self.open_udp(&mut inner, udp_port) {
                return FAIL;
            }
            inner.found = [END; MAX_FOUND];
            inner.results.clear();
            inner.results_count = 0;
            inner.results_room = out.len() as i64;
            inner.state = State::Search;
        }
        let t = self.timing();
        for _ in 0..t.tries {
            {
                let inner = self.lock();
                let packet = wire::search(s.id, wire::version(s.game), s.address, &inner.found);
                if let Some(udp) = &inner.udp {
                    let _ = udp.broadcast(&packet);
                }
            }
            sleep(t.step_ms);
        }
        let mut inner = self.lock();
        inner.state = State::Idle;
        inner.udp = None;
        let n = inner.results.len();
        out[..n].copy_from_slice(&inner.results);
        wire::put32(out, n, END);
        *count = inner.results_count;
        OK
    }

    /// P2 `LAN_JoinGame(conn, entry, data, udp_port)`: asks the server of search result `entry` (at least
    /// [`LAN_HEADER`] bytes) to take this player with `data` (join requests by UDP, [`Timing::step_ms`] apart),
    /// waits for its connection on the server's TCP port and its answer. 1 = taken, `conn` connected; 0 = refused
    /// or no answer.
    pub fn join_lan(&self, conn: &mut Connect, entry: &[u8], data: &[u8], udp_port: u16) -> i32 {
        if entry.len() < LAN_HEADER {
            return BAD_PARAMETER;
        }
        let s = &self.shared;
        let t = self.timing();
        let server_port = wire::get16(entry, 10);
        let server = wire::get32(entry, 12);
        {
            let mut inner = self.lock();
            if inner.server || !self.open_udp(&mut inner, udp_port) {
                return FAIL;
            }
            let packet = wire::join(s.id, wire::version(s.game), server_port, s.address, server, data);
            inner.join = Some(Join { packet, timer: 0, left: t.tries as i32 });
            inner.tcp_port = server_port;
            inner.state = State::Join;
        }
        connect::close(conn);
        let taken = self.wait_for_server(conn, server_port);
        let mut inner = self.lock();
        inner.udp = None;
        inner.join = None;
        if taken {
            inner.state = State::Game;
            OK
        } else {
            connect::close(conn);
            inner.state = State::Idle;
            FAIL
        }
    }

    /// P2 client: the server's connection on its TCP port, then its answer ([`wire::MSG_ACCEPTED`] or
    /// [`wire::MSG_KICKED`]).
    fn wait_for_server(&self, conn: &mut Connect, server_port: u16) -> bool {
        let t = self.timing();
        let Ok(listener) = self.shared.net.listen(wire::port(server_port)) else { return false };
        let mut stream = None;
        for _ in 0..t.tries {
            match listener.accept() {
                Ok((s, _)) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => sleep(t.step_ms),
            }
        }
        let Some(stream) = stream else { return false };
        connect::attach(conn, stream);
        connect::settings(conn, DEFAULT_BUFFER, DEFAULT_BUFFER, DEFAULT_BUFFER);
        let mut msg = vec![0u8; wire::UDP_BUFFER];
        let mut waits = 0;
        loop {
            match connect::receive(conn, self.shared.id, &mut msg) {
                Ok(_) if msg[3] == wire::MSG_ACCEPTED => return true,
                Ok(_) if msg[3] == wire::MSG_KICKED => return false,
                Ok(_) => {}
                Err(_) => {
                    sleep(t.step_ms);
                    waits += 1;
                    if waits >= t.tries {
                        return false;
                    }
                }
            }
        }
    }

    /// P2 `CheckForRequests(buffer)`: the last join request received ([`JOIN_SIZE`] bytes: requester address at
    /// 12, join data at 20) and its size; 0 when none or `out` is smaller.
    pub fn check_for_requests(&self, out: &mut [u8]) -> i32 {
        if out.len() < JOIN_SIZE {
            return FAIL;
        }
        match self.lock().requests.pop() {
            Some(request) => {
                out[..JOIN_SIZE].copy_from_slice(&request);
                JOIN_SIZE as i32
            }
            None => FAIL,
        }
    }

    fn connect_tries(&self, address: u32) -> Option<Box<dyn crate::net::Stream>> {
        let t = self.timing();
        let port = wire::port(self.lock().tcp_port);
        for _ in 0..t.tries {
            match self.shared.net.connect(address, port) {
                Ok(s) => return Some(s),
                Err(_) => sleep(t.step_ms),
            }
        }
        None
    }

    /// P2 `AcceptRequest(conn, address)`: connects to the requester (its listening TCP port = own game port) and
    /// tells it "accepted". 1 = `conn` connected; 0 = no connection; 700 = `conn` in use.
    pub fn accept_request(&self, conn: &mut Connect, address: u32) -> i32 {
        if conn.is_open() {
            return IN_USE;
        }
        let Some(stream) = self.connect_tries(address) else {
            connect::close(conn);
            return FAIL;
        };
        connect::attach(conn, stream);
        connect::settings(conn, DEFAULT_BUFFER, DEFAULT_BUFFER, DEFAULT_BUFFER);
        let mut msg = [0u8; wire::HEADER];
        let _ = connect::send(conn, self.shared.id, wire::MSG_ACCEPTED, &mut msg);
        OK
    }

    /// P2 `KickRequest(address)`: connects to the requester and tells it "kicked".
    pub fn kick_request(&self, address: u32) {
        let mut conn = Connect::new();
        if let Some(stream) = self.connect_tries(address) {
            connect::attach(&mut conn, stream);
            connect::settings(&mut conn, DEFAULT_BUFFER, DEFAULT_BUFFER, DEFAULT_BUFFER);
            let mut msg = [0u8; wire::HEADER];
            let _ = connect::send(&mut conn, self.shared.id, wire::MSG_KICKED, &mut msg);
        }
        connect::close(&mut conn);
    }

    /// P3 `StartRequestListening`: the server listens on its TCP port. 1 = listening; 0 = not a server, listening
    /// already, or the port cannot be opened.
    pub fn start_listening(&self) -> i32 {
        let mut inner = self.lock();
        inner.listening = true;
        inner.requests.clear();
        if !inner.server || inner.listener.is_some() {
            return FAIL;
        }
        match self.shared.net.listen(wire::port(inner.tcp_port)) {
            Ok(listener) => {
                inner.listener = Some(listener);
                OK
            }
            Err(_) => FAIL,
        }
    }

    /// `StopRequestListening`: no more join requests (P2: those not read are dropped) / connections (P3: the
    /// listening socket is closed).
    pub fn stop_listening(&self) {
        let mut inner = self.lock();
        inner.listening = false;
        inner.requests.clear();
        inner.listener = None;
    }

    /// P3 `CheckForNewClients(conn, &address)`: a client that connected. 1 = `conn` connected, `address` = its
    /// address; 0 = none (`conn` closed).
    pub fn check_for_new_clients(&self, conn: &mut Connect, address: &mut u32) -> i32 {
        let accepted = self.lock().listener.as_ref().map(|l| l.accept());
        match accepted {
            Some(Ok((stream, from))) => {
                connect::attach(conn, stream);
                connect::settings(conn, DEFAULT_BUFFER, DEFAULT_BUFFER, DEFAULT_BUFFER);
                *address = from;
                OK
            }
            _ => {
                connect::close(conn);
                FAIL
            }
        }
    }

    /// P3 `JoinServer(conn, address, tcp_port)`: connects to the server (blocking, one try). 1 = connected (in a
    /// game); 0 = no connection; 700 = `conn` in use.
    pub fn join_server(&self, conn: &mut Connect, address: u32, tcp_port: u16) -> i32 {
        self.lock().tcp_port = tcp_port;
        if conn.is_open() {
            return IN_USE;
        }
        match self.shared.net.connect(address, wire::port(tcp_port)) {
            Ok(stream) => {
                connect::attach(conn, stream);
                connect::settings(conn, DEFAULT_BUFFER, DEFAULT_BUFFER, DEFAULT_BUFFER);
                self.lock().state = State::Game;
                OK
            }
            Err(_) => {
                connect::close(conn);
                FAIL
            }
        }
    }

    /// `SendMessage(msg, conn, &sent)`: sends `msg` (its first [`wire::HEADER`] bytes are the header, written
    /// here). 1 = sent (`sent` = bytes); 0 = socket full; 999 = error; 800 = no socket; 666 = below 8 bytes.
    /// P3 sets `sent` to -1 when nothing was sent.
    pub fn send(&self, conn: &mut Connect, msg: &mut [u8], sent: Option<&mut i32>) -> i32 {
        let result = connect::send(conn, self.shared.id, wire::MSG_GAME, msg);
        match (result, sent) {
            (Ok(n), Some(sent)) => *sent = n as i32,
            (Err(_), Some(sent)) if self.shared.game == Game::P3 => *sent = -1,
            _ => {}
        }
        match result {
            Ok(_) => OK,
            Err(code) => code,
        }
    }

    /// `ReceiveMessage(buffer, conn, &got)`: next message of the game. 1 = a message (`got` = its length, header
    /// included); 0 = none yet, or a message of the join protocol (dropped); 800 = no socket.
    pub fn receive(&self, conn: &mut Connect, out: &mut [u8], got: Option<&mut i32>) -> i32 {
        match connect::receive(conn, self.shared.id, out) {
            Ok(n) => {
                if let Some(got) = got {
                    *got = n as i32;
                }
                if out[3] == wire::MSG_GAME {
                    OK
                } else {
                    FAIL
                }
            }
            Err(code) => code,
        }
    }
}

impl Drop for Com {
    /// `ShutdownCom`: stops the LAN thread, closes the UDP port and the listening socket.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let mut inner = self.lock();
        inner.udp = None;
        inner.listener = None;
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The LAN thread: every [`Timing::tick_ms`], all packets received, then the join requests due.
    fn run(&self) {
        let mut buf = vec![0u8; wire::UDP_BUFFER];
        loop {
            sleep(self.timing.tick_ms);
            {
                let mut inner = self.lock();
                if let Some(udp) = inner.udp.take() {
                    while let Ok(n) = udp.recv(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        self.packet(&mut inner, udp.as_ref(), &buf[..n]);
                    }
                    self.join_tick(&mut inner, udp.as_ref());
                    if inner.udp.is_none() {
                        inner.udp = Some(udp);
                    }
                }
            }
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
        }
    }

    fn join_tick(&self, inner: &mut Inner, udp: &dyn Datagram) {
        if inner.state != State::Join {
            return;
        }
        let Some(join) = inner.join.as_mut() else { return };
        join.timer -= self.timing.tick_ms as i32;
        if join.timer < 0 {
            let _ = udp.broadcast(&join.packet);
            join.left -= 1;
            join.timer = self.timing.step_ms as i32;
            if join.left < 0 {
                inner.state = State::Idle;
            }
        }
    }

    fn packet(&self, inner: &mut Inner, udp: &dyn Datagram, p: &[u8]) {
        if p.len() < LAN_HEADER {
            return;
        }
        let kind = p[3];
        match inner.state {
            State::Game if inner.server => {
                if kind == wire::LAN_SEARCH && p[0] == self.id[0] && p.len() >= SEARCH_SIZE {
                    let listed = (0..MAX_FOUND).any(|i| wire::get32(p, 16 + 4 * i) == self.address);
                    if !listed {
                        let _ = udp.broadcast(&inner.announcement);
                    }
                } else if kind == wire::LAN_JOIN
                    && self.game == Game::P2
                    && inner.listening
                    && inner.requests.len() < MAX_REQUESTS
                    && wire::same_game(p, self.id)
                    && wire::get32(p, 16) == self.address
                {
                    let from = wire::get32(p, 12);
                    if !inner.requests.iter().any(|r| wire::get32(r, 12) == from) {
                        let mut request = [0u8; JOIN_SIZE];
                        let n = p.len().min(JOIN_SIZE);
                        request[..n].copy_from_slice(&p[..n]);
                        inner.requests.push(request);
                    }
                }
            }
            State::Search if kind == wire::LAN_GAME && wire::same_game(p, self.id) => {
                let from = wire::get32(p, 12);
                let Some(slot) = inner.found.iter().position(|&a| a == from || a == END) else { return };
                if inner.found[slot] == from {
                    return;
                }
                inner.found[slot] = from;
                let info = wire::get32(p, 16) as i64;
                let size = info + LAN_HEADER as i64;
                if info <= MAX_INFO as i64 && size == p.len() as i64 && info + 0x18 < inner.results_room {
                    inner.results_room -= size;
                    inner.results.extend_from_slice(p);
                    inner.results_count += 1;
                }
            }
            _ => {}
        }
    }
}
