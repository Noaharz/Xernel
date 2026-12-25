//! The socket protocol: what the network server (`servers/netstack`) and its
//! clients (xlibc's `socket`/`connect`/`send`/`recv`) agree on. A user-space
//! contract, built like [`crate::vfs`] and [`crate::blk`]:
//!
//! - the server is published as `"net"` at the name service;
//! - `CALL(OP_SESSION)` on that cap returns a **badged** session cap;
//!   `CALL(OP_ATTACH_FRAME)` on it returns the session's shared frame
//!   ([`FRAME_PAGES`] pages) — payload bytes travel there, never in messages;
//! - every other request is a `CALL` on the session cap with up to three
//!   little-endian u64 arguments in the message payload ([`args`]).
//!
//! Calls that have to wait for the network (`CONNECT`, `SEND` until the peer
//! acknowledged everything, `RECV`/`RECVFROM`/`ACCEPT` until something
//! arrives) are answered **later**: the server keeps the reply cap and serves
//! others meanwhile. One call per session at a time (the frame is the
//! session's), and one waiting call per socket.
//!
//! **Sessions and groups (since 0.49):** `CALL(OP_SESSION)` on a *session*
//! cap opens another session of the same **group**. Sockets belong to the
//! group, so every session of a process can use every socket of it — a
//! thread blocked in `ACCEPT` on one session does not stop another thread
//! from sending on a second. `OP_GROUP_CLOSE` ends the whole group: all its
//! sockets are closed, its sessions freed (xlibc does it at exit).
//!
//! **Sign of life (since 0.50):** the `OP_SESSION` that opens a group may
//! carry a `Token` cap of the client (`ipc::token_new`). The server checks
//! it every 100 ms; once the client has ended — by crash or `KILL` too — the
//! group is closed as by `OP_GROUP_CLOSE`.
//!
//! **Addresses** travel as one word: `ipv4 (host order) << 16 | port`
//! ([`addr`], [`split`]). Calls that report a peer (`RECVFROM`, `ACCEPT`)
//! write it to the first 8 bytes of the frame (`ip` big-endian, `port`
//! big-endian, 2 bytes zero); `RECVFROM` data follows at offset 8.
//!
//! Timeouts in ms: 0 = wait forever, [`NO_WAIT`] = only try.
//!
//! Reply word: `>= 0` result, `< 0` is `-errno` ([`crate::vfs::err`] plus
//! the network codes below).

pub const FRAME_PAGES: u64 = 4;
pub const FRAME_BYTES: usize = 4096 * FRAME_PAGES as usize;
/// Where `RECVFROM` puts the data (after the peer address).
pub const FROM_HDR: usize = 8;
/// Largest UDP payload (since 0.50 sent in IP fragments when it does not
/// fit one 1500-byte frame, and put together again on arrival).
pub const UDP_MAX: usize = 8192;
/// Timeout value: do not wait at all.
pub const NO_WAIT: u64 = u64::MAX;

/// `OP_SOCKET` kinds.
pub const KIND_TCP: u64 = 0;
pub const KIND_UDP: u64 = 1;

pub const OP_SOCKET: u64 = 1; //   kind                       -> socket handle
pub const OP_CONNECT: u64 = 2; //  sock, ipv4 (host order), port -> 0 once established
//                                 (UDP: sets the default peer, at once)
pub const OP_SEND: u64 = 3; //     sock, len (data at frame 0)  -> len once ACKed
//                                 (UDP: one datagram to the default peer)
pub const OP_RECV: u64 = 4; //     sock, max, timeout_ms        -> n, 0 = EOF
//                                 (UDP: one datagram, the rest of it is dropped)
pub const OP_CLOSE: u64 = 5; //    sock                         -> 0
pub const OP_INFO: u64 = 6; //     which ([`INFO_IP`] ..)       -> ipv4 (host order)
pub const OP_BIND: u64 = 7; //     sock, ipv4, port (0 = any)   -> 0
pub const OP_LISTEN: u64 = 8; //   sock, backlog                -> 0
pub const OP_ACCEPT: u64 = 9; //   sock, timeout_ms             -> new socket, peer at frame 0
pub const OP_SENDTO: u64 = 10; //  sock, len, addr              -> len (UDP)
pub const OP_RECVFROM: u64 = 11; // sock, max, timeout_ms       -> n, peer at 0, data at 8
pub const OP_NAME: u64 = 12; //    sock, 0 = local / 1 = peer   -> addr word
pub const OP_POLL: u64 = 13; //    count, timeout_ms            -> number ready
//                                 (entries [`PollEntry`] at frame 0, revents written back)
pub const OP_SHUTDOWN: u64 = 14; // sock, how (0 read / 1 write / 2 both) -> 0
pub const OP_STATUS: u64 = 15; //  sock                         -> kind << 32 | pending error
pub const OP_ATTACH_FRAME: u64 = 100;
pub const OP_SESSION: u64 = 102;
pub const OP_GROUP_CLOSE: u64 = 103;

/// Most entries one `OP_POLL` takes.
pub const POLL_MAX: usize = 1024;

/// `OP_POLL` entry in the frame, 8 bytes, little-endian: socket handle,
/// wanted events, events that are there (written by the server).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollEntry {
    pub sock: u32,
    pub events: u16,
    pub revents: u16,
}

/// Poll events — the values of Linux `poll.h`, so xlibc passes them as is.
pub const POLLIN: u16 = 0x001;
pub const POLLOUT: u16 = 0x004;
pub const POLLERR: u16 = 0x008;
pub const POLLHUP: u16 = 0x010;
pub const POLLNVAL: u16 = 0x020;

/// `OP_INFO` keys.
pub const INFO_IP: u64 = 0;
pub const INFO_DNS: u64 = 1;
pub const INFO_GATEWAY: u64 = 2;
pub const INFO_NETMASK: u64 = 3;
/// Interrupts the NIC has raised so far (since 0.54; `EOPNOTSUPP` when the
/// server polls it). Not an address: the answer is the plain count.
pub const INFO_INTERRUPTS: u64 = 4;

/// One word for an IPv4 address (host order) and a port.
pub fn addr(ip: u32, port: u16) -> u64 {
    (u64::from(ip) << 16) | u64::from(port)
}

/// The inverse of [`addr`].
pub fn split(w: u64) -> (u32, u16) {
    ((w >> 16) as u32, w as u16)
}

pub const FIRST_CLIENT_BADGE: u64 = 1;

/// The network errno values; they live in the one list, [`crate::vfs::err`].
pub mod err {
    pub use crate::vfs::err::{
        EADDRINUSE, EADDRNOTAVAIL, ECONNREFUSED, ECONNRESET, EDESTADDRREQ, EHOSTUNREACH, EISCONN, EMSGSIZE, ENETUNREACH,
        ENOTCONN, EOPNOTSUPP, ETIMEDOUT,
    };
}

/// Pack request arguments into a message payload.
pub fn args(a: u64, b: u64, c: u64) -> [u8; 24] {
    let mut out = [0u8; 24];
    out[..8].copy_from_slice(&a.to_le_bytes());
    out[8..16].copy_from_slice(&b.to_le_bytes());
    out[16..].copy_from_slice(&c.to_le_bytes());
    out
}

/// Unpack them on the server side.
pub fn unpack(data: &[u8]) -> (u64, u64, u64) {
    let w = |i: usize| {
        let mut a = [0u8; 8];
        a.copy_from_slice(&data[i * 8..i * 8 + 8]);
        u64::from_le_bytes(a)
    };
    (w(0), w(1), w(2))
}
