//! The sockets a [`crate::Com`] works with. Ports are port numbers here ([`crate::wire::port`] of the game's
//! values); addresses are address dwords ([`crate::wire::address`]). Everything is non-blocking but
//! [`Net::connect`] and [`Stream::send_rest`], as in the originals.

use crate::wire;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};

/// UDP socket bound to a port of every interface, broadcast allowed.
pub trait Datagram: Send {
    /// Sends `data` to every station of the LAN (255.255.255.255) on the socket's port.
    fn broadcast(&self, data: &[u8]) -> io::Result<()>;
    /// Next datagram into `buf` (cut to its size); `WouldBlock` when there is none.
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize>;
}

/// Connected TCP socket.
pub trait Stream: Send {
    /// Sends what fits now; `WouldBlock` when nothing does.
    fn send(&mut self, data: &[u8]) -> io::Result<usize>;
    /// Sends all of `data`, waiting while the socket is full.
    fn send_rest(&mut self, data: &[u8]) -> io::Result<()>;
    /// Bytes received so far (at most `buf.len()`); `WouldBlock` when none, `Ok(0)` when the peer closed.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// `SO_RCVBUF` / `SO_SNDBUF` (`Network_ConnectSettings`); errors ignored, as by the originals.
    fn set_buffers(&mut self, _recv: i32, _send: i32) {}
}

/// Listening TCP socket on a port of every interface.
pub trait Listener: Send {
    /// Next connection and the address dword of its peer; `WouldBlock` when none is waiting.
    fn accept(&self) -> io::Result<(Box<dyn Stream>, u32)>;
}

/// A station of the network.
pub trait Net: Send + Sync {
    /// Own address dword (the originals: first address of `gethostbyname(gethostname())`).
    fn address(&self) -> u32;
    fn udp(&self, port: u16) -> io::Result<Box<dyn Datagram>>;
    fn listen(&self, port: u16) -> io::Result<Box<dyn Listener>>;
    /// Connects (blocking, as the originals), then makes the socket non-blocking.
    fn connect(&self, address: u32, port: u16) -> io::Result<Box<dyn Stream>>;
}

/// The real network (`std::net`, Winsock on Windows).
pub struct StdNet {
    pub address: u32,
}

impl Net for StdNet {
    fn address(&self) -> u32 {
        self.address
    }

    fn udp(&self, port: u16) -> io::Result<Box<dyn Datagram>> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
        socket.set_broadcast(true)?;
        socket.set_nonblocking(true)?;
        Ok(Box::new(StdUdp { socket, port }))
    }

    fn listen(&self, port: u16) -> io::Result<Box<dyn Listener>> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?;
        listener.set_nonblocking(true)?;
        Ok(Box::new(StdListener(listener)))
    }

    fn connect(&self, address: u32, port: u16) -> io::Result<Box<dyn Stream>> {
        let stream = TcpStream::connect((wire::address(address), port))?;
        stream.set_nonblocking(true)?;
        Ok(Box::new(StdStream(stream)))
    }
}

struct StdUdp {
    socket: UdpSocket,
    port: u16,
}

impl Datagram for StdUdp {
    fn broadcast(&self, data: &[u8]) -> io::Result<()> {
        self.socket.send_to(data, (Ipv4Addr::BROADCAST, self.port)).map(|_| ())
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.recv_from(buf).map(|(n, _)| n)
    }
}

struct StdListener(TcpListener);

impl Listener for StdListener {
    fn accept(&self) -> io::Result<(Box<dyn Stream>, u32)> {
        let (stream, peer) = self.0.accept()?;
        stream.set_nonblocking(true)?;
        let address = match peer {
            SocketAddr::V4(v4) => wire::raw_address(*v4.ip()),
            SocketAddr::V6(v6) => v6.ip().to_ipv4_mapped().map(wire::raw_address).unwrap_or(0),
        };
        Ok((Box::new(StdStream(stream)), address))
    }
}

struct StdStream(TcpStream);

impl Stream for StdStream {
    fn send(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }

    fn send_rest(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.set_nonblocking(false)?;
        let result = self.0.write_all(data);
        self.0.set_nonblocking(true)?;
        result
    }

    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }

    fn set_buffers(&mut self, recv: i32, send: i32) {
        #[cfg(windows)]
        crate::sys::set_buffers(&self.0, recv, send);
        #[cfg(not(windows))]
        let _ = (recv, send);
    }
}
