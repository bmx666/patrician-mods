//! Network layer of the multiplayer of Patrician II / III (Ascaron): what `SchnellTransfer.dll` does, without MFC.
//! The two games ship different DLLs (other exports, other join protocol); `schnell-p2` and `schnell-p3` give each
//! game its export set over this crate.
//!
//! - [`wire`]: the bytes on the network (LAN packets over UDP broadcast, messages over TCP), as the originals send
//!   them, so a game with this DLL plays with a game that has the original one.
//! - [`Com`]: one network session of the game (`Network_InitializeCom` .. `Network_ShutdownCom`): its background
//!   thread answers searches, collects search results and join requests, as the MFC thread of the original.
//! - [`Connect`]: a TCP connection of the game (`Network_Connect`, 16 bytes in the game's memory), with the
//!   message framing of `Network_SendMessage` / `Network_ReceiveMessage`.
//! - [`net`]: the sockets behind a [`Com`]: [`net::StdNet`] (the real network) or [`sim::Lan`] (a simulated LAN,
//!   any number of stations in one process, for tests: `cargo test -p schnell --target <host>`).
//! - [`exports`]: the bodies of the exports (raw pointers of the game), shared by both DLLs.
//!
//! Session of both games (the server is a player too):
//! 1. Both: `Network_Initialize` (Winsock, own IPv4 address), `Network_InitializeCom(1, 1, 1, &com)`.
//! 2. Server: `StartGame(com, info, len, tcp_port, udp_port)`: from now on it answers LAN searches (UDP) with an
//!    announcement (address, TCP port, `info` of the game).
//! 3. Client: `SearchForGames(com, buffer, len, &count, udp_port)`: 10 broadcasts, 500 ms apart (5 s, blocking);
//!    the buffer gets one entry per server (announcement), read with `Network_GetInfoBlock`.
//! 4. Join. P2: the client broadcasts join requests (UDP) and listens on the server's TCP port; the server game
//!    reads them (`CheckForRequests`) and connects to the client (`AcceptRequest`, message "accepted") or tells it
//!    no (`KickRequest`, message "kicked"). P3: the server listens (`StartRequestListening`), the client connects
//!    (`JoinServer`), the server game takes it (`CheckForNewClients`).
//! 5. Game: `SendMessage` / `ReceiveMessage` over the connections (non-blocking, one message per call).
//! 6. `CloseConnect`, `ShutdownCom`, `Network_Shutdown`.
//!
//! Differences from the originals (same results for the games), listed in [`exports`].

pub mod com;
pub mod connect;
pub mod exports;
pub mod net;
pub mod sim;
pub mod wire;

#[cfg(windows)]
mod sys;

pub use com::{Com, Game, State, Timing};
pub use connect::Connect;

/// Results of the exports, as the originals return them.
pub const OK: i32 = 1;
/// Failed, or nothing to give (no message, no new client, no request).
pub const FAIL: i32 = 0;
/// `Network_Initialize`: own host name or address not found.
pub const NO_HOST: i32 = 100;
/// `Network_Initialize`: `WSAStartup` failed.
pub const NO_WINSOCK: i32 = 200;
/// Session not ready: no network thread (originals), or not a server (`UpdateInfoBlock`).
pub const NOT_READY: i32 = 400;
/// Bad parameter (null pointer, buffer too small).
pub const BAD_PARAMETER: i32 = 666;
/// The connection given is in use already.
pub const IN_USE: i32 = 700;
/// The connection given has no socket.
pub const NO_SOCKET: i32 = 800;
/// `send` failed (other than "would block").
pub const SEND_FAILED: i32 = 999;
