//! The file-service protocol: what a client (xlibc) and a file server
//! (`servers/vfs`) agree on. Not kernel ABI — a user-space contract built from
//! kernel primitives:
//!
//! - a **badged request endpoint**: the server tells clients apart by the badge
//!   the kernel stamps on each message (unforgeable);
//! - a per-client **reply endpoint**;
//! - a per-client **shared frame** ([`FRAME_PAGES`] pages) holding the request
//!   header, the path and the data — bulk bytes never travel in IPC words.
//!
//! A request: fill the header (+ path / data) in the frame, `SEND(op)` on the
//! request endpoint, `RECV` the reply word. The reply is an `i64`: `>= 0` is
//! the result, `< 0` is `-errno` (values in [`err`], shared with xlibc).
//!
//! Session setup (by whoever introduces client and server — today the root):
//! send [`ATTACH_FRAME`] carrying the frame cap and [`ATTACH_REPLY`] carrying
//! the reply-endpoint cap, both through the client's badged request cap.

/// Pages in a session's shared frame.
pub const FRAME_PAGES: u64 = 4;
pub const FRAME_BYTES: usize = 4096 * FRAME_PAGES as usize;
/// Where the path starts in the frame, and how long it may be.
pub const PATH_OFF: usize = 64;
pub const PATH_MAX: usize = 1024;
/// Where file data / result structs live in the frame, and how much fits.
pub const DATA_OFF: usize = 2048;
pub const DATA_MAX: usize = FRAME_BYTES - DATA_OFF;
/// Longest single path component.
pub const NAME_MAX: usize = 255;

/// Request header at offset 0 of the frame.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Request {
    pub fd: u64,
    pub flags: u64,
    pub offset: u64,
    pub len: u64,
    pub path_len: u64,
}

/// `STAT`/`FSTAT` result, written at [`DATA_OFF`].
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Stat {
    pub ino: u64,
    pub kind: u64,
    pub size: u64,
    pub nlink: u64,
}

/// `READDIR` result at [`DATA_OFF`]: header, then `name_len` bytes of name.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DirEntry {
    pub ino: u64,
    pub kind: u64,
    pub name_len: u64,
}

pub const KIND_FILE: u64 = 1;
pub const KIND_DIR: u64 = 2;

// Operations (the request word).
pub const OP_OPEN: u64 = 1; // path, flags            -> server fd
pub const OP_CLOSE: u64 = 2; // fd                    -> 0
pub const OP_PREAD: u64 = 3; // fd, offset, len        -> n, bytes at DATA_OFF
pub const OP_PWRITE: u64 = 4; // fd, offset, len, data -> n
pub const OP_STAT: u64 = 5; // path                   -> 0, Stat at DATA_OFF
pub const OP_FSTAT: u64 = 6; // fd                    -> 0, Stat at DATA_OFF
pub const OP_READDIR: u64 = 7; // fd, offset = index   -> 1 + DirEntry, 0 = end
pub const OP_MKDIR: u64 = 8; // path                  -> 0
pub const OP_UNLINK: u64 = 9; // path, flags (UNLINK_DIR = rmdir) -> 0
pub const OP_TRUNCATE: u64 = 10; // fd, len            -> 0
/// Stop the server. Accepted only from the admin badge.
pub const OP_SHUTDOWN: u64 = 99;
pub const OP_ATTACH_FRAME: u64 = 100;
pub const OP_ATTACH_REPLY: u64 = 101;

pub const UNLINK_DIR: u64 = 1;
/// Badge reserved for the session that may shut the server down.
pub const ADMIN_BADGE: u64 = 1;

/// Open flags — the values glibc uses on x86_64, so ported code needs no
/// translation table.
pub mod flags {
    pub const O_RDONLY: u64 = 0;
    pub const O_WRONLY: u64 = 1;
    pub const O_RDWR: u64 = 2;
    pub const O_ACCMODE: u64 = 3;
    pub const O_CREAT: u64 = 0o100;
    pub const O_EXCL: u64 = 0o200;
    pub const O_TRUNC: u64 = 0o1000;
    pub const O_APPEND: u64 = 0o2000;
    pub const O_DIRECTORY: u64 = 0o200_000;
}

/// errno values — the single list xlibc publishes in `errno.h` and servers
/// return (negated). Classic Unix numbering.
pub mod err {
    pub const EPERM: i64 = 1;
    pub const ENOENT: i64 = 2;
    pub const EIO: i64 = 5;
    pub const EBADF: i64 = 9;
    pub const ENOMEM: i64 = 12;
    pub const EACCES: i64 = 13;
    pub const EFAULT: i64 = 14;
    pub const EBUSY: i64 = 16;
    pub const EEXIST: i64 = 17;
    pub const ENOTDIR: i64 = 20;
    pub const EISDIR: i64 = 21;
    pub const EINVAL: i64 = 22;
    pub const EMFILE: i64 = 24;
    pub const EFBIG: i64 = 27;
    pub const ENOSPC: i64 = 28;
    pub const ESPIPE: i64 = 29;
    pub const ERANGE: i64 = 34;
    pub const ENAMETOOLONG: i64 = 36;
    pub const ENOSYS: i64 = 38;
    pub const ENOTEMPTY: i64 = 39;
}
