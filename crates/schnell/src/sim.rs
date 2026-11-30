//! A simulated LAN in one process, for tests: stations with addresses of their own, UDP broadcast to every
//! socket of the same port (the sender's too, as on a real LAN), TCP connections as byte pipes. A station binds a
//! port once (a second bind fails, as with the originals); [`Lan::with_chunk`] makes every `recv` of a TCP stream
//! give at most that many bytes, to cut messages anywhere.

use crate::net::{Datagram, Listener, Net, Stream};
use crate::wire;
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

type Queue<T> = Arc<Mutex<VecDeque<T>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Ports {
    udp: Vec<(u32, u16, Weak<Mutex<VecDeque<Vec<u8>>>>)>,
    tcp: HashMap<(u32, u16), Weak<Mutex<VecDeque<(SimStream, u32)>>>>,
}

/// The LAN: every station made by [`Lan::station`] is on it.
pub struct Lan {
    ports: Mutex<Ports>,
    chunk: usize,
}

impl Lan {
    pub fn new() -> Arc<Lan> {
        Self::with_chunk(usize::MAX)
    }

    /// A LAN whose TCP `recv` gives at most `chunk` bytes at a time.
    pub fn with_chunk(chunk: usize) -> Arc<Lan> {
        Arc::new(Lan { ports: Mutex::new(Ports::default()), chunk: chunk.max(1) })
    }

    /// A station with address `ip`.
    pub fn station(self: &Arc<Self>, ip: Ipv4Addr) -> Arc<dyn Net> {
        Arc::new(Station { lan: self.clone(), address: wire::raw_address(ip) })
    }
}

struct Station {
    lan: Arc<Lan>,
    address: u32,
}

impl Net for Station {
    fn address(&self) -> u32 {
        self.address
    }

    fn udp(&self, port: u16) -> io::Result<Box<dyn Datagram>> {
        let mut ports = lock(&self.lan.ports);
        ports.udp.retain(|(_, _, q)| q.strong_count() > 0);
        if ports.udp.iter().any(|(a, p, _)| *a == self.address && *p == port) {
            return Err(ErrorKind::AddrInUse.into());
        }
        let queue: Queue<Vec<u8>> = Arc::default();
        ports.udp.push((self.address, port, Arc::downgrade(&queue)));
        Ok(Box::new(SimUdp { lan: self.lan.clone(), port, queue }))
    }

    fn listen(&self, port: u16) -> io::Result<Box<dyn Listener>> {
        let mut ports = lock(&self.lan.ports);
        let key = (self.address, port);
        if ports.tcp.get(&key).is_some_and(|q| q.strong_count() > 0) {
            return Err(ErrorKind::AddrInUse.into());
        }
        let queue: Queue<(SimStream, u32)> = Arc::default();
        ports.tcp.insert(key, Arc::downgrade(&queue));
        Ok(Box::new(SimListener(queue)))
    }

    fn connect(&self, address: u32, port: u16) -> io::Result<Box<dyn Stream>> {
        let queue = lock(&self.lan.ports).tcp.get(&(address, port)).and_then(Weak::upgrade);
        let Some(queue) = queue else { return Err(ErrorKind::ConnectionRefused.into()) };
        let (a, b) = (Arc::new(Mutex::new(Pipe::default())), Arc::new(Mutex::new(Pipe::default())));
        let chunk = self.lan.chunk;
        let client = SimStream { rx: a.clone(), tx: b.clone(), chunk };
        let server = SimStream { rx: b, tx: a, chunk };
        lock(&queue).push_back((server, self.address));
        Ok(Box::new(client))
    }
}

struct SimUdp {
    lan: Arc<Lan>,
    port: u16,
    queue: Queue<Vec<u8>>,
}

impl Datagram for SimUdp {
    fn broadcast(&self, data: &[u8]) -> io::Result<()> {
        let targets: Vec<_> = lock(&self.lan.ports)
            .udp
            .iter()
            .filter(|(_, p, _)| *p == self.port)
            .filter_map(|(_, _, q)| q.upgrade())
            .collect();
        for q in targets {
            lock(&q).push_back(data.to_vec());
        }
        Ok(())
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(d) = lock(&self.queue).pop_front() else { return Err(ErrorKind::WouldBlock.into()) };
        let n = d.len().min(buf.len());
        buf[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
}

struct SimListener(Queue<(SimStream, u32)>);

impl Listener for SimListener {
    fn accept(&self) -> io::Result<(Box<dyn Stream>, u32)> {
        match lock(&self.0).pop_front() {
            Some((s, from)) => Ok((Box::new(s), from)),
            None => Err(ErrorKind::WouldBlock.into()),
        }
    }
}

#[derive(Default)]
struct Pipe {
    data: VecDeque<u8>,
    closed: bool,
}

struct SimStream {
    rx: Arc<Mutex<Pipe>>,
    tx: Arc<Mutex<Pipe>>,
    chunk: usize,
}

impl Stream for SimStream {
    fn send(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut tx = lock(&self.tx);
        if tx.closed {
            return Err(ErrorKind::ConnectionReset.into());
        }
        tx.data.extend(data);
        Ok(data.len())
    }

    fn send_rest(&mut self, data: &[u8]) -> io::Result<()> {
        self.send(data).map(|_| ())
    }

    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut rx = lock(&self.rx);
        let n = rx.data.len().min(buf.len()).min(self.chunk);
        if n == 0 {
            return if rx.closed { Ok(0) } else { Err(ErrorKind::WouldBlock.into()) };
        }
        for (b, d) in buf.iter_mut().zip(rx.data.drain(..n)) {
            *b = d;
        }
        Ok(n)
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        lock(&self.tx).closed = true;
        lock(&self.rx).closed = true;
    }
}
