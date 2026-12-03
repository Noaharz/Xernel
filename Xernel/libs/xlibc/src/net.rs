//! Sockets: `sys/socket.h`, `netinet/in.h`, `arpa/inet.h` — a client of the
//! network server speaking `xstd::net`.
//!
//! Like files, sockets are not a kernel concept: xlibc looks up `"net"` at the
//! name service (via `XERNEL_NAMES`) on first use, opens a session and maps
//! its shared frame. Socket descriptors share the descriptor table with files
//! (`crate::fs`), so `read`/`write`/`close` work on them too.
//!
//! Today: IPv4 TCP clients (`socket`, `connect`, `send`, `recv`, `close`,
//! `SO_RCVTIMEO`). No `bind`/`listen`/`accept`, no UDP sockets yet.

use crate::errno;
use crate::types::{c_char, c_int, c_void, size_t, ssize_t};
use crate::Global;
use xstd::ipc::{self, Msg};
use xstd::net::{self, FRAME_BYTES};

pub const AF_INET: c_int = 2;
pub const SOCK_STREAM: c_int = 1;
pub const IPPROTO_TCP: c_int = 6;
pub const SOL_SOCKET: c_int = 1;
pub const SO_RCVTIMEO: c_int = 20;

pub type socklen_t = u32;

#[repr(C)]
pub struct sockaddr_in {
    pub sin_family: u16,
    pub sin_port: u16,
    pub sin_addr: u32,
    pub sin_zero: [u8; 8],
}

#[repr(C)]
pub struct timeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

#[derive(Clone, Copy)]
struct Session {
    req: u64,
    frame: u64,
}

/// 0 = not tried, 1 = connected, 2 = no network service.
static STATE: Global<(u8, Session)> = Global::new((0, Session { req: 0, frame: 0 }));
/// One call at a time per process: the frame is the session's.
static NET_LOCK: xstd::sync::RawMutex = xstd::sync::RawMutex::new();

struct Guard;

impl Guard {
    fn new() -> Self {
        NET_LOCK.lock();
        Self
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        NET_LOCK.unlock();
    }
}

fn open_session() -> Option<Session> {
    let names = crate::fs::names_slot()?;
    let tmp = crate::xernel::xernel_slot_alloc();
    let req = crate::xernel::xernel_slot_alloc();
    let frame = crate::xernel::xernel_slot_alloc();
    let ok = (|| {
        xstd::names::lookup(names, b"net", tmp).ok()?;
        let mut m = Msg::new(net::OP_SESSION);
        ipc::call(tmp, &mut m, ipc::NO_CAP, req).ok()?;
        if (m.word as i64) < 0 {
            return None;
        }
        let mut m = Msg::new(net::OP_ATTACH_FRAME);
        ipc::call(req, &mut m, ipc::NO_CAP, frame).ok()?;
        xstd::shm::map(frame).ok()
    })();
    crate::xernel::xernel_slot_free(tmp);
    match ok {
        Some(va) => Some(Session { req, frame: va }),
        None => {
            crate::xernel::xernel_slot_free(req);
            crate::xernel::xernel_slot_free(frame);
            None
        }
    }
}

/// Callers hold the [`Guard`].
fn session() -> Result<Session, c_int> {
    // SAFETY: under NET_LOCK.
    let st = unsafe { &mut *STATE.get() };
    if st.0 == 0 {
        st.0 = 2;
        if let Some(s) = open_session() {
            st.1 = s;
            st.0 = 1;
        }
    }
    if st.0 == 1 {
        Ok(st.1)
    } else {
        Err(errno::ENOSYS)
    }
}

fn call(op: u64, a: u64, b: u64, c: u64) -> Result<u64, c_int> {
    let s = session()?;
    let mut m = Msg::with_data(op, &net::args(a, b, c));
    ipc::call(s.req, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| errno::EIO)?;
    let w = m.word as i64;
    if w < 0 {
        Err(w.unsigned_abs() as c_int)
    } else {
        Ok(w as u64)
    }
}

fn fail<T>(e: c_int, v: T) -> T {
    errno::set(e);
    v
}

#[no_mangle]
pub extern "C" fn socket(domain: c_int, ty: c_int, proto: c_int) -> c_int {
    if domain != AF_INET {
        return fail(errno::EAFNOSUPPORT, -1);
    }
    if ty != SOCK_STREAM || (proto != 0 && proto != IPPROTO_TCP) {
        return fail(errno::EPROTONOSUPPORT, -1);
    }
    let h = {
        let _g = Guard::new();
        match call(net::OP_SOCKET, 0, 0, 0) {
            Ok(h) => h,
            Err(e) => return fail(e, -1),
        }
    };
    match crate::fs::socket_fd(h) {
        Ok(fd) => fd,
        Err(e) => {
            let _g = Guard::new();
            let _ = call(net::OP_CLOSE, h, 0, 0);
            fail(e, -1)
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn connect(fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    let (h, _) = match crate::fs::socket_of(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    if addr.is_null() || (len as usize) < core::mem::size_of::<sockaddr_in>() {
        return fail(errno::EINVAL, -1);
    }
    // SAFETY: C contract — `addr` points at `len` readable bytes.
    let sa = unsafe { core::ptr::read_unaligned(addr.cast::<sockaddr_in>()) };
    if c_int::from(sa.sin_family) != AF_INET {
        return fail(errno::EAFNOSUPPORT, -1);
    }
    let ip = u32::from_be(sa.sin_addr);
    let port = u16::from_be(sa.sin_port);
    let _g = Guard::new();
    match call(net::OP_CONNECT, h, u64::from(ip), u64::from(port)) {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

/// Send all `n` bytes; returns when the peer has acknowledged them.
#[no_mangle]
pub unsafe extern "C" fn send(fd: c_int, buf: *const c_void, n: size_t, _flags: c_int) -> ssize_t {
    let (h, _) = match crate::fs::socket_of(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let _g = Guard::new();
    let s = match session() {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let mut done = 0usize;
    while done < n {
        let k = (n - done).min(FRAME_BYTES);
        // SAFETY: C contract — `buf` holds `n` bytes; the frame FRAME_BYTES.
        unsafe { core::ptr::copy_nonoverlapping(buf.cast::<u8>().add(done), s.frame as *mut u8, k) };
        match call(net::OP_SEND, h, k as u64, 0) {
            Ok(w) => done += w as usize,
            Err(e) if done == 0 => return fail(e, -1),
            Err(_) => break,
        }
    }
    done as ssize_t
}

/// Up to `n` bytes; blocks until some arrive (or `SO_RCVTIMEO` passes:
/// `EAGAIN`). 0 = the peer closed.
#[no_mangle]
pub unsafe extern "C" fn recv(fd: c_int, buf: *mut c_void, n: size_t, _flags: c_int) -> ssize_t {
    let (h, timeout) = match crate::fs::socket_of(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    if n == 0 {
        return 0;
    }
    let _g = Guard::new();
    let s = match session() {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    match call(net::OP_RECV, h, n.min(FRAME_BYTES) as u64, timeout) {
        Ok(got) => {
            let got = (got as usize).min(n);
            // SAFETY: the server wrote `got` bytes at the frame start; C
            // contract — `buf` holds `n` bytes.
            unsafe { core::ptr::copy_nonoverlapping(s.frame as *const u8, buf.cast::<u8>(), got) };
            got as ssize_t
        }
        Err(e) => fail(e, -1),
    }
}

/// Called by `close()` for a socket descriptor.
pub(crate) fn close_handle(h: u64) -> c_int {
    let _g = Guard::new();
    match call(net::OP_CLOSE, h, 0, 0) {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

#[no_mangle]
pub unsafe extern "C" fn setsockopt(fd: c_int, level: c_int, opt: c_int, val: *const c_void, len: socklen_t) -> c_int {
    if level != SOL_SOCKET || opt != SO_RCVTIMEO || val.is_null() || (len as usize) < core::mem::size_of::<timeval>() {
        return fail(errno::EINVAL, -1);
    }
    // SAFETY: C contract — `val` points at a timeval.
    let tv = unsafe { core::ptr::read_unaligned(val.cast::<timeval>()) };
    if tv.tv_sec < 0 || tv.tv_usec < 0 {
        return fail(errno::EINVAL, -1);
    }
    let ms = (tv.tv_sec as u64).saturating_mul(1000).saturating_add((tv.tv_usec as u64).div_ceil(1000));
    match crate::fs::socket_set_timeout(fd, ms) {
        Ok(()) => 0,
        Err(e) => fail(e, -1),
    }
}

#[no_mangle]
pub extern "C" fn htons(v: u16) -> u16 {
    v.to_be()
}

#[no_mangle]
pub extern "C" fn ntohs(v: u16) -> u16 {
    u16::from_be(v)
}

#[no_mangle]
pub extern "C" fn htonl(v: u32) -> u32 {
    v.to_be()
}

#[no_mangle]
pub extern "C" fn ntohl(v: u32) -> u32 {
    u32::from_be(v)
}

/// Dotted quad -> address in network byte order; `None` if malformed.
unsafe fn parse_ipv4(s: *const c_char) -> Option<u32> {
    if s.is_null() {
        return None;
    }
    // SAFETY: C contract — NUL-terminated.
    let b = unsafe { core::slice::from_raw_parts(s.cast::<u8>(), crate::types::cstr_len(s)) };
    let mut out = [0u8; 4];
    let mut parts = b.split(|&c| c == b'.');
    for o in &mut out {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *o = p.iter().try_fold(0u16, |a, &d| Some(a * 10 + u16::from(d - b'0'))).filter(|&v| v <= 255)? as u8;
    }
    parts.next().is_none().then(|| u32::from_ne_bytes(out))
}

/// `inet_pton(AF_INET, src, dst)`: 1 = ok, 0 = not an address.
#[no_mangle]
pub unsafe extern "C" fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int {
    if af != AF_INET {
        return fail(errno::EAFNOSUPPORT, -1);
    }
    // SAFETY: forwarded C contract.
    match unsafe { parse_ipv4(src) } {
        Some(a) => {
            // SAFETY: C contract — `dst` holds an in_addr (4 bytes).
            unsafe { core::ptr::write_unaligned(dst.cast::<u32>(), a) };
            1
        }
        None => 0,
    }
}

/// `inet_addr`: the address in network byte order, `INADDR_NONE` (all ones)
/// if malformed.
#[no_mangle]
pub unsafe extern "C" fn inet_addr(src: *const c_char) -> u32 {
    // SAFETY: forwarded C contract.
    unsafe { parse_ipv4(src) }.unwrap_or(u32::MAX)
}
