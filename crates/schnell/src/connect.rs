//! `Network_Connect`: a TCP connection as the game keeps it (16 bytes in its memory), and the message framing.
//!
//! The socket field holds a handle of this crate (never -1), the stream behind it lives in a table here. The
//! buffer is the receive buffer of the framing (allocated here, size from `Network_ConnectSettings`, freed by
//! `Network_CloseConnect`); `used` = bytes of the next messages received so far.

use crate::net::Stream;
use crate::wire::{self, HEADER};
use crate::{BAD_PARAMETER, FAIL, NO_SOCKET, OK, SEND_FAILED};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Buffer size when the game never called `Network_ConnectSettings`, and the size the originals set on the
/// connections they make (join, accept).
pub const DEFAULT_BUFFER: i32 = 0x2000;

/// `Network_Connect` (game memory): socket (-1 = none), receive buffer, its size, bytes in it.
#[repr(C)]
#[derive(Debug)]
pub struct Connect {
    pub socket: i32,
    pub buffer: *mut u8,
    pub size: i32,
    pub used: i32,
}

// The buffer belongs to the connection alone.
unsafe impl Send for Connect {}

impl Default for Connect {
    fn default() -> Self {
        Self::new()
    }
}

impl Connect {
    /// What `Network_InitConnect` sets.
    pub const fn new() -> Self {
        Self { socket: -1, buffer: core::ptr::null_mut(), size: 0, used: 0 }
    }

    /// Connected (has a socket).
    pub fn is_open(&self) -> bool {
        self.socket != -1
    }

    fn buffer(&mut self) -> &mut [u8] {
        if self.buffer.is_null() || self.size <= 0 {
            return &mut [];
        }
        unsafe { core::slice::from_raw_parts_mut(self.buffer, self.size as usize) }
    }

    /// Makes the buffer `size` bytes (never smaller than what it holds).
    fn grow(&mut self, size: i32) {
        if size <= self.size {
            return;
        }
        let mut data = vec![0u8; size as usize];
        let used = self.used.clamp(0, self.size.max(0)) as usize;
        data[..used].copy_from_slice(&self.buffer()[..used]);
        self.free();
        self.used = used as i32;
        self.size = size;
        self.buffer = Box::into_raw(data.into_boxed_slice()) as *mut u8;
    }

    fn free(&mut self) {
        if !self.buffer.is_null() && self.size > 0 {
            unsafe {
                drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(self.buffer, self.size as usize)));
            }
        }
        self.buffer = core::ptr::null_mut();
        self.size = 0;
        self.used = 0;
    }
}

static NEXT: AtomicI32 = AtomicI32::new(0x100);

fn streams() -> MutexGuard<'static, HashMap<i32, Box<dyn Stream>>> {
    static STREAMS: OnceLock<Mutex<HashMap<i32, Box<dyn Stream>>>> = OnceLock::new();
    let table = STREAMS.get_or_init(|| Mutex::new(HashMap::new()));
    table.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on the stream of `socket`, out of the table while it runs (a blocking send never holds the table).
fn with_stream<R>(socket: i32, f: impl FnOnce(&mut dyn Stream) -> R) -> Option<R> {
    let mut stream = streams().remove(&socket)?;
    let result = f(stream.as_mut());
    streams().insert(socket, stream);
    Some(result)
}

/// Gives `conn` the socket `stream` (the one it had is closed).
pub fn attach(conn: &mut Connect, stream: Box<dyn Stream>) {
    if conn.is_open() {
        streams().remove(&conn.socket);
    }
    let mut socket = NEXT.fetch_add(1, Ordering::Relaxed);
    if socket == -1 {
        socket = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    streams().insert(socket, stream);
    conn.socket = socket;
}

/// `Network_InitConnect`: an empty connection (what it had is not freed, as by the original).
pub fn init(conn: &mut Connect) -> i32 {
    *conn = Connect::new();
    OK
}

/// `Network_CloseConnect`: closes the socket, frees the buffer.
pub fn close(conn: &mut Connect) -> i32 {
    if conn.is_open() {
        streams().remove(&conn.socket);
        conn.socket = -1;
    }
    conn.free();
    OK
}

/// `Network_ConnectSettings`: socket buffer sizes, receive buffer of at least `size` bytes.
pub fn settings(conn: &mut Connect, recv: i32, send: i32, size: i32) -> i32 {
    if !conn.is_open() {
        return NO_SOCKET;
    }
    conn.grow(size);
    with_stream(conn.socket, |s| s.set_buffers(recv, send));
    OK
}

/// Sends `msg` (header written here: `id`, `kind`, length) as one message. `Ok(bytes sent)`; `Err(FAIL)` when the
/// socket is full, `Err(SEND_FAILED)` on an error, `Err(NO_SOCKET)`, `Err(BAD_PARAMETER)` below [`HEADER`] bytes.
///
/// The originals send once and report a part sent as success, which leaves a cut message on the stream; here the
/// rest of a part sent is sent at once (blocking), so the stream stays whole.
pub fn send(conn: &mut Connect, id: [u8; 3], kind: u8, msg: &mut [u8]) -> Result<usize, i32> {
    if !conn.is_open() {
        return Err(NO_SOCKET);
    }
    if msg.len() < HEADER {
        return Err(BAD_PARAMETER);
    }
    let len = msg.len() as u32;
    wire::message_header(msg, id, kind, len);
    let result = with_stream(conn.socket, |s| match s.send(msg) {
        Ok(n) if n == msg.len() => Ok(n),
        Ok(n) => s.send_rest(&msg[n..]).map(|_| msg.len()).map_err(|_| SEND_FAILED),
        Err(e) if e.kind() == ErrorKind::WouldBlock => Err(FAIL),
        Err(_) => Err(SEND_FAILED),
    });
    result.unwrap_or(Err(NO_SOCKET))
}

/// Next whole message into `out` (header included): `Ok(length)`; `Err(FAIL)` when none is complete yet (or it
/// is longer than `out`: it then waits, as with the originals); `Err(NO_SOCKET)`. One `recv` per call at most.
/// Bytes of another game (first two id bytes) are dropped.
pub fn receive(conn: &mut Connect, id: [u8; 3], out: &mut [u8]) -> Result<usize, i32> {
    if !conn.is_open() {
        return Err(NO_SOCKET);
    }
    if let Some(result) = take(conn, id, out) {
        return result;
    }
    if conn.size <= 0 {
        conn.grow(DEFAULT_BUFFER);
    }
    if conn.used as usize >= HEADER {
        // A message longer than the buffer: room for all of it (the originals take such a message only when one
        // recv brings it whole).
        let len = wire::get32(conn.buffer(), 4) as usize;
        if len > conn.size as usize && len <= out.len() {
            conn.grow(len as i32);
        }
    }
    let (socket, used) = (conn.socket, conn.used as usize);
    let free = &mut conn.buffer()[used..];
    if free.is_empty() {
        return Err(FAIL);
    }
    let got = with_stream(socket, |s| s.recv(free));
    match got {
        None => return Err(NO_SOCKET),
        Some(Ok(n)) if n > 0 => conn.used += n as i32,
        // Nothing yet, peer closed or error: no message (the originals tell these apart only in their trace).
        Some(_) => return Err(FAIL),
    }
    take(conn, id, out).unwrap_or(Err(FAIL))
}

/// A whole message from the buffer, if there is one.
fn take(conn: &mut Connect, id: [u8; 3], out: &mut [u8]) -> Option<Result<usize, i32>> {
    let used = conn.used.max(0) as usize;
    if used == 0 {
        return None;
    }
    let buffer = conn.buffer();
    if !wire::same_game(&buffer[..used], id) && used >= 2 {
        conn.used = 0;
        return Some(Err(FAIL));
    }
    if used < HEADER {
        return None;
    }
    let len = wire::get32(buffer, 4) as usize;
    if len < HEADER {
        conn.used = 0;
        return Some(Err(FAIL));
    }
    if used < len {
        return None;
    }
    if len > out.len() {
        return Some(Err(FAIL));
    }
    out[..len].copy_from_slice(&buffer[..len]);
    buffer.copy_within(len..used, 0);
    conn.used = (used - len) as i32;
    Some(Ok(len))
}
