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
//! acknowledged everything, `RECV` until data arrives) are answered **later**:
//! the server keeps the reply cap and serves others meanwhile. One call per
//! session at a time (the frame is the session's).
//!
//! Reply word: `>= 0` result, `< 0` is `-errno` ([`crate::vfs::err`] plus
//! the network codes below).

pub const FRAME_PAGES: u64 = 4;
pub const FRAME_BYTES: usize = 4096 * FRAME_PAGES as usize;

pub const OP_SOCKET: u64 = 1; //                          -> socket handle
pub const OP_CONNECT: u64 = 2; // sock, ipv4 (be u32), port -> 0 once established
pub const OP_SEND: u64 = 3; // sock, len (data at frame 0)  -> len once ACKed
pub const OP_RECV: u64 = 4; // sock, max, timeout_ms (0 = forever) -> n, 0 = EOF
pub const OP_CLOSE: u64 = 5; // sock                       -> 0
pub const OP_INFO: u64 = 6; //                             -> our IPv4 (be u32)
pub const OP_ATTACH_FRAME: u64 = 100;
pub const OP_SESSION: u64 = 102;

pub const FIRST_CLIENT_BADGE: u64 = 1;

/// The network errno values; they live in the one list, [`crate::vfs::err`].
pub mod err {
    pub use crate::vfs::err::{ECONNREFUSED, ECONNRESET, EHOSTUNREACH, EISCONN, ENOTCONN, ETIMEDOUT};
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
