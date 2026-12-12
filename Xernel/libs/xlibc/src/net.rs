//! Sockets: `sys/socket.h`, `netinet/in.h`, `arpa/inet.h`, `netdb.h` — a
//! client of the network server speaking `xstd::net`.
//!
//! Like files, sockets are not a kernel concept: xlibc looks up `"net"` at the
//! name service (via `XERNEL_NAMES`) on first use, opens a session and maps
//! its shared frame. Socket descriptors share the descriptor table with files
//! (`crate::fs`), so `read`/`write`/`close` work on them too.
//!
//! IPv4: TCP clients and servers (`connect`, `bind`/`listen`/`accept`), UDP
//! (`sendto`/`recvfrom`, connected UDP), `getsockname`/`getpeername`,
//! `MSG_DONTWAIT`, `SO_RCVTIMEO`; names via `getaddrinfo`/`gethostbyname`
//! (a DNS resolver over UDP, see [`resolve`]).
//!
//! **Sessions (since 0.49):** a call that waits (`accept`, `recv`) occupies
//! its session — the frame is the session's. So the process keeps a small
//! pool: a call takes a free session, or opens another one of the same group
//! (the server lets every session of the group use every socket of it). A
//! thread blocked in `accept` no longer stops the others.

use crate::errno;
use crate::types::{c_char, c_int, c_void, size_t, ssize_t};
use crate::Global;
use xstd::ipc::{self, Msg};
use xstd::net::{self, FRAME_BYTES};
use xstd::sync::RawMutex;

pub const AF_INET: c_int = 2;
pub const AF_UNSPEC: c_int = 0;
pub const SOCK_STREAM: c_int = 1;
pub const SOCK_DGRAM: c_int = 2;
pub const IPPROTO_TCP: c_int = 6;
pub const IPPROTO_UDP: c_int = 17;
pub const SOL_SOCKET: c_int = 1;
pub const SO_REUSEADDR: c_int = 2;
pub const SO_RCVTIMEO: c_int = 20;
pub const MSG_DONTWAIT: c_int = 0x40;
pub const SO_TYPE: c_int = 3;
pub const SO_ERROR: c_int = 4;
/// Or'ed into the `type` of `socket()` (Linux values).
pub const SOCK_NONBLOCK: c_int = 0o4000;
pub const SOCK_CLOEXEC: c_int = 0o2_000_000;
pub const SHUT_RD: c_int = 0;
pub const SHUT_WR: c_int = 1;
pub const SHUT_RDWR: c_int = 2;

pub type socklen_t = u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sockaddr_in {
    pub sin_family: u16,
    pub sin_port: u16,
    pub sin_addr: u32,
    pub sin_zero: [u8; 8],
}

pub use crate::time::timeval;

#[derive(Clone, Copy)]
struct Session {
    req: u64,
    frame: u64,
}

/// Sessions a process opens at most (each costs the server a slot).
const POOL: usize = 4;

struct Pool {
    /// 0 = not tried, 1 = connected, 2 = no network service.
    state: u8,
    open: usize,
    sess: [Session; POOL],
}

static STATE: Global<Pool> = Global::new(Pool { state: 0, open: 0, sess: [Session { req: 0, frame: 0 }; POOL] });
/// Guards `STATE` (opening sessions), never held across a network call.
static POOL_LOCK: RawMutex = RawMutex::new();
/// One per session: held for the length of a call (the frame is the
/// session's).
static BUSY: [RawMutex; POOL] = [const { RawMutex::new() }; POOL];

fn slot_free(s: u64) {
    crate::xernel::xernel_slot_free(s);
}

/// `OP_SESSION` on `via` (the name-service cap: a new group; a session cap:
/// one more session of its group), then map the session's frame.
fn open_session(via: u64, via_is_service: bool) -> Option<Session> {
    let req = crate::xernel::xernel_slot_alloc();
    let frame = crate::xernel::xernel_slot_alloc();
    // A new group carries our sign of life: the server notices our end
    // even if `exit` never runs (crash, KILL).
    let token = crate::xernel::xernel_slot_alloc();
    let send_token = via_is_service && token != crate::xernel::NO_CAP && ipc::token_new(token).is_ok();
    let ok = (|| {
        let mut m = Msg::new(net::OP_SESSION);
        let r = ipc::call(via, &mut m, if send_token { token } else { ipc::NO_CAP }, req);
        slot_free(token);
        r.ok()?;
        if (m.word as i64) < 0 {
            return None;
        }
        let mut m = Msg::new(net::OP_ATTACH_FRAME);
        ipc::call(req, &mut m, ipc::NO_CAP, frame).ok()?;
        xstd::shm::map(frame).ok()
    })();
    match ok {
        Some(va) => Some(Session { req, frame: va }),
        None => {
            slot_free(req);
            slot_free(frame);
            None
        }
    }
}

fn open_first() -> Option<Session> {
    let names = crate::fs::names_slot()?;
    let tmp = crate::xernel::xernel_slot_alloc();
    let s = xstd::names::lookup(names, b"net", tmp).ok().and_then(|()| open_session(tmp, true));
    slot_free(tmp);
    s
}

/// A session held for one call; released on drop.
struct Lease {
    k: usize,
    s: Session,
}

impl Drop for Lease {
    fn drop(&mut self) {
        BUSY[self.k].unlock();
    }
}

impl Lease {
    fn call(&self, op: u64, a: u64, b: u64, c: u64) -> Result<u64, c_int> {
        let mut m = Msg::with_data(op, &net::args(a, b, c));
        ipc::call(self.s.req, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| errno::EIO)?;
        let w = m.word as i64;
        if w < 0 {
            Err(w.unsigned_abs() as c_int)
        } else {
            Ok(w as u64)
        }
    }

    fn frame(&self) -> *mut u8 {
        self.s.frame as *mut u8
    }
}

/// Take a session for one call: a free one, else a new one of our group,
/// else wait for the first.
fn lease() -> Result<Lease, c_int> {
    POOL_LOCK.lock();
    // SAFETY: under POOL_LOCK.
    let p = unsafe { &mut *STATE.get() };
    if p.state == 0 {
        p.state = 2;
        if let Some(s) = open_first() {
            p.sess[0] = s;
            p.open = 1;
            p.state = 1;
        }
    }
    if p.state != 1 {
        POOL_LOCK.unlock();
        return Err(errno::ENOSYS);
    }
    for k in 0..p.open {
        if BUSY[k].try_lock() {
            let s = p.sess[k];
            POOL_LOCK.unlock();
            return Ok(Lease { k, s });
        }
    }
    if p.open < POOL {
        if let Some(s) = open_session(p.sess[0].req, false) {
            let k = p.open;
            p.sess[k] = s;
            p.open += 1;
            BUSY[k].lock();
            POOL_LOCK.unlock();
            return Ok(Lease { k, s });
        }
    }
    let s = p.sess[0];
    POOL_LOCK.unlock();
    BUSY[0].lock();
    Ok(Lease { k: 0, s })
}

/// At exit (`_Exit`): close every socket of this process at the server and
/// free its sessions there.
pub(crate) fn close_all_at_exit() {
    // SAFETY: the process is ending; nobody else opens sessions now.
    let p = unsafe { &mut *STATE.get() };
    if p.state == 1 {
        let mut m = Msg::new(net::OP_GROUP_CLOSE);
        let _ = ipc::call(p.sess[0].req, &mut m, ipc::NO_CAP, ipc::NO_CAP);
        p.state = 2;
    }
}

/// One call on a leased session.
fn call(op: u64, a: u64, b: u64, c: u64) -> Result<u64, c_int> {
    lease()?.call(op, a, b, c)
}

fn fail<T>(e: c_int, v: T) -> T {
    errno::set(e);
    v
}

/// Read a `sockaddr_in` from C.
unsafe fn read_addr(addr: *const c_void, len: socklen_t) -> Result<(u32, u16), c_int> {
    if addr.is_null() || (len as usize) < core::mem::size_of::<sockaddr_in>() {
        return Err(errno::EINVAL);
    }
    // SAFETY: C contract — `addr` points at `len` readable bytes.
    let sa = unsafe { core::ptr::read_unaligned(addr.cast::<sockaddr_in>()) };
    if c_int::from(sa.sin_family) != AF_INET {
        return Err(errno::EAFNOSUPPORT);
    }
    Ok((u32::from_be(sa.sin_addr), u16::from_be(sa.sin_port)))
}

/// Write a `sockaddr_in` to C (`addr`/`len` may be null: nothing written).
unsafe fn write_addr(addr: *mut c_void, len: *mut socklen_t, ip: u32, port: u16) {
    if addr.is_null() || len.is_null() {
        return;
    }
    let sa = sockaddr_in { sin_family: AF_INET as u16, sin_port: port.to_be(), sin_addr: ip.to_be(), sin_zero: [0; 8] };
    // SAFETY: C contract — `*len` bytes at `addr` are writable.
    unsafe {
        let n = (*len as usize).min(core::mem::size_of::<sockaddr_in>());
        core::ptr::copy_nonoverlapping((&raw const sa).cast::<u8>(), addr.cast::<u8>(), n);
        *len = core::mem::size_of::<sockaddr_in>() as socklen_t;
    }
}

/// The peer address the server put at the start of the frame.
fn frame_peer(f: *const u8) -> (u32, u16) {
    // SAFETY: the frame is FRAME_BYTES long.
    let b = unsafe { core::slice::from_raw_parts(f, 8) };
    (u32::from_be_bytes([b[0], b[1], b[2], b[3]]), u16::from_be_bytes([b[4], b[5]]))
}

/// Receive timeout for one call: `MSG_DONTWAIT` = only try.
fn timeout(sock_timeout: u64, flags: c_int) -> u64 {
    if flags & MSG_DONTWAIT != 0 {
        net::NO_WAIT
    } else {
        sock_timeout
    }
}

#[no_mangle]
pub extern "C" fn socket(domain: c_int, ty: c_int, proto: c_int) -> c_int {
    if domain != AF_INET {
        return fail(errno::EAFNOSUPPORT, -1);
    }
    let nonblock = ty & SOCK_NONBLOCK != 0;
    let ty = ty & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    let kind = match (ty, proto) {
        (SOCK_STREAM, 0 | IPPROTO_TCP) => net::KIND_TCP,
        (SOCK_DGRAM, 0 | IPPROTO_UDP) => net::KIND_UDP,
        _ => return fail(errno::EPROTONOSUPPORT, -1),
    };
    let h = match call(net::OP_SOCKET, kind, 0, 0) {
        Ok(h) => h,
        Err(e) => return fail(e, -1),
    };
    let fd = adopt(h);
    if fd >= 0 && nonblock {
        let _ = crate::fs::set_status_flags(fd, crate::fs::O_NONBLOCK);
    }
    fd
}

/// A new server socket handle becomes a descriptor.
fn adopt(h: u64) -> c_int {
    match crate::fs::socket_fd(h) {
        Ok(fd) => fd,
        Err(e) => {
            let _ = call(net::OP_CLOSE, h, 0, 0);
            fail(e, -1)
        }
    }
}

fn handle(fd: c_int) -> Result<(u64, u64), c_int> {
    crate::fs::socket_of(fd)
}

#[no_mangle]
pub unsafe extern "C" fn connect(fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    let r = (|| {
        let (h, _) = handle(fd)?;
        // SAFETY: forwarded C contract.
        let (ip, port) = unsafe { read_addr(addr, len) }?;
        call(net::OP_CONNECT, h, u64::from(ip), u64::from(port))
    })();
    match r {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

/// Give the socket a local address (`INADDR_ANY` or one of ours; port 0 =
/// any free one).
#[no_mangle]
pub unsafe extern "C" fn bind(fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    let r = (|| {
        let (h, _) = handle(fd)?;
        // SAFETY: forwarded C contract.
        let (ip, port) = unsafe { read_addr(addr, len) }?;
        call(net::OP_BIND, h, u64::from(ip), u64::from(port))
    })();
    match r {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

/// Accept connections (at most `backlog`, 1..=16, waiting to be accepted).
#[no_mangle]
pub extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    let r = handle(fd).and_then(|(h, _)| call(net::OP_LISTEN, h, backlog.max(0) as u64, 0));
    match r {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

/// The next established connection (waits; `SO_RCVTIMEO` limits it:
/// `EAGAIN`). The peer's address goes to `addr`.
#[no_mangle]
pub unsafe extern "C" fn accept(fd: c_int, addr: *mut c_void, len: *mut socklen_t) -> c_int {
    let (h, t) = match handle(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let r = (|| {
        let l = lease()?;
        let c = l.call(net::OP_ACCEPT, h, t, 0)?;
        Ok::<_, c_int>((c, frame_peer(l.frame())))
    })();
    match r {
        Ok((c, (ip, port))) => {
            // SAFETY: forwarded C contract.
            unsafe { write_addr(addr, len, ip, port) };
            adopt(c)
        }
        Err(e) => fail(e, -1),
    }
}

/// Copy `buf` through the frame in pieces and send each with `op`.
unsafe fn send_with(fd: c_int, buf: *const c_void, n: size_t, op: u64, to: u64) -> ssize_t {
    let (h, _) = match handle(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let l = match lease() {
        Ok(l) => l,
        Err(e) => return fail(e, -1),
    };
    let mut done = 0usize;
    loop {
        let k = (n - done).min(FRAME_BYTES);
        // SAFETY: C contract — `buf` holds `n` bytes; the frame FRAME_BYTES.
        unsafe { core::ptr::copy_nonoverlapping(buf.cast::<u8>().add(done), l.frame(), k) };
        match l.call(op, h, k as u64, to) {
            Ok(w) => done += w as usize,
            Err(e) if done == 0 => return fail(e, -1),
            Err(_) => break,
        }
        if done >= n {
            break;
        }
    }
    done as ssize_t
}

/// TCP: send all `n` bytes; returns when the peer has acknowledged them.
/// UDP (connected): one datagram.
#[no_mangle]
pub unsafe extern "C" fn send(fd: c_int, buf: *const c_void, n: size_t, _flags: c_int) -> ssize_t {
    // SAFETY: forwarded C contract.
    unsafe { send_with(fd, buf, n, net::OP_SEND, 0) }
}

/// UDP: one datagram to `addr` (at most 1472 bytes: `EMSGSIZE`). On a TCP
/// socket the address is ignored (POSIX).
#[no_mangle]
pub unsafe extern "C" fn sendto(fd: c_int, buf: *const c_void, n: size_t, flags: c_int, addr: *const c_void, len: socklen_t) -> ssize_t {
    if addr.is_null() {
        // SAFETY: forwarded C contract.
        return unsafe { send(fd, buf, n, flags) };
    }
    // SAFETY: forwarded C contract.
    let (ip, port) = match unsafe { read_addr(addr, len) } {
        Ok(a) => a,
        Err(e) => return fail(e, -1),
    };
    // SAFETY: forwarded C contract.
    unsafe { send_with(fd, buf, n, net::OP_SENDTO, net::addr(ip, port)) }
}

/// Up to `n` bytes; blocks until some arrive (or `SO_RCVTIMEO` passes /
/// `MSG_DONTWAIT`: `EAGAIN`). TCP: 0 = the peer closed. UDP: one datagram,
/// cut to `n`.
#[no_mangle]
pub unsafe extern "C" fn recv(fd: c_int, buf: *mut c_void, n: size_t, flags: c_int) -> ssize_t {
    // SAFETY: forwarded C contract.
    unsafe { recvfrom(fd, buf, n, flags, core::ptr::null_mut(), core::ptr::null_mut()) }
}

#[no_mangle]
pub unsafe extern "C" fn recvfrom(fd: c_int, buf: *mut c_void, n: size_t, flags: c_int, addr: *mut c_void, len: *mut socklen_t) -> ssize_t {
    let (h, t) = match handle(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    if n == 0 {
        return 0;
    }
    let l = match lease() {
        Ok(l) => l,
        Err(e) => return fail(e, -1),
    };
    let max = n.min(FRAME_BYTES - net::FROM_HDR) as u64;
    match l.call(net::OP_RECVFROM, h, max, timeout(t, flags)) {
        Ok(got) => {
            let got = (got as usize).min(n);
            let (ip, port) = frame_peer(l.frame());
            // SAFETY: the server wrote `got` bytes after the header; C
            // contract — `buf` holds `n` bytes, `addr`/`len` as given.
            unsafe {
                core::ptr::copy_nonoverlapping(l.frame().add(net::FROM_HDR), buf.cast::<u8>(), got);
                write_addr(addr, len, ip, port);
            }
            got as ssize_t
        }
        Err(e) => fail(e, -1),
    }
}

unsafe fn name_of(fd: c_int, which: u64, addr: *mut c_void, len: *mut socklen_t) -> c_int {
    if addr.is_null() || len.is_null() {
        return fail(errno::EINVAL, -1);
    }
    match handle(fd).and_then(|(h, _)| call(net::OP_NAME, h, which, 0)) {
        Ok(w) => {
            let (ip, port) = net::split(w);
            // SAFETY: forwarded C contract.
            unsafe { write_addr(addr, len, ip, port) };
            0
        }
        Err(e) => fail(e, -1),
    }
}

/// Our own address and port of the socket.
#[no_mangle]
pub unsafe extern "C" fn getsockname(fd: c_int, addr: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { name_of(fd, 0, addr, len) }
}

/// The peer's address (`ENOTCONN` if there is none).
#[no_mangle]
pub unsafe extern "C" fn getpeername(fd: c_int, addr: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { name_of(fd, 1, addr, len) }
}

/// Called by `close()` for a socket descriptor.
pub(crate) fn close_handle(h: u64) -> c_int {
    match call(net::OP_CLOSE, h, 0, 0) {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

/// `SO_RCVTIMEO` (receive and accept timeout); `SO_REUSEADDR` is accepted
/// and has no effect — there is no TIME_WAIT that would hold a port.
#[no_mangle]
pub unsafe extern "C" fn setsockopt(fd: c_int, level: c_int, opt: c_int, val: *const c_void, len: socklen_t) -> c_int {
    if level == SOL_SOCKET && opt == SO_REUSEADDR {
        return match handle(fd) {
            Ok(_) => 0,
            Err(e) => fail(e, -1),
        };
    }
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

/// Dotted quad -> address (host order); `None` if malformed.
fn parse_ipv4_bytes(b: &[u8]) -> Option<u32> {
    let mut out = [0u8; 4];
    let mut parts = b.split(|&c| c == b'.');
    for o in &mut out {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *o = p.iter().try_fold(0u16, |a, &d| Some(a * 10 + u16::from(d - b'0'))).filter(|&v| v <= 255)? as u8;
    }
    parts.next().is_none().then(|| u32::from_be_bytes(out))
}

unsafe fn cbytes<'a>(s: *const c_char) -> &'a [u8] {
    // SAFETY: C contract — NUL-terminated.
    unsafe { core::slice::from_raw_parts(s.cast::<u8>(), crate::types::cstr_len(s)) }
}

/// Dotted quad -> address in network byte order; `None` if malformed.
unsafe fn parse_ipv4(s: *const c_char) -> Option<u32> {
    if s.is_null() {
        return None;
    }
    // SAFETY: forwarded C contract.
    parse_ipv4_bytes(unsafe { cbytes(s) }).map(u32::to_be)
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

/// Write `ip` (host order) as a dotted quad plus NUL; the length without it.
fn format_ipv4(ip: u32, out: &mut [u8; 16]) -> usize {
    let mut n = 0;
    for (k, b) in ip.to_be_bytes().iter().enumerate() {
        if k > 0 {
            out[n] = b'.';
            n += 1;
        }
        let mut digits = [0u8; 3];
        let mut d = 0;
        let mut v = *b;
        loop {
            digits[d] = b'0' + v % 10;
            d += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        while d > 0 {
            d -= 1;
            out[n] = digits[d];
            n += 1;
        }
    }
    out[n] = 0;
    n
}

/// `inet_ntop(AF_INET, src, dst, size)`: dotted quad, or null (`ENOSPC`).
#[no_mangle]
pub unsafe extern "C" fn inet_ntop(af: c_int, src: *const c_void, dst: *mut c_char, size: socklen_t) -> *const c_char {
    if af != AF_INET {
        return fail(errno::EAFNOSUPPORT, core::ptr::null());
    }
    // SAFETY: C contract — `src` is an in_addr.
    let ip = u32::from_be(unsafe { core::ptr::read_unaligned(src.cast::<u32>()) });
    let mut buf = [0u8; 16];
    let n = format_ipv4(ip, &mut buf);
    if (size as usize) < n + 1 {
        return fail(errno::ENOSPC, core::ptr::null());
    }
    // SAFETY: C contract — `dst` holds `size` bytes.
    unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), dst.cast::<u8>(), n + 1) };
    dst
}

static NTOA: Global<[u8; 16]> = Global::new([0; 16]);

/// `inet_ntoa`: dotted quad in a static buffer (not thread-safe, as in C).
#[no_mangle]
pub extern "C" fn inet_ntoa(a: u32) -> *const c_char {
    // SAFETY: the static buffer; C makes no promise across calls.
    let buf = unsafe { &mut *NTOA.get() };
    format_ipv4(u32::from_be(a), buf);
    buf.as_ptr().cast()
}

/// End reading (`SHUT_RD`: `recv` returns 0, what arrives is dropped),
/// writing (`SHUT_WR`: TCP sends FIN, the peer reads EOF; we can still
/// receive), or both.
#[no_mangle]
pub extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    if !(SHUT_RD..=SHUT_RDWR).contains(&how) {
        return fail(errno::EINVAL, -1);
    }
    match handle(fd).and_then(|(h, _)| call(net::OP_SHUTDOWN, h, how as u64, 0)) {
        Ok(_) => 0,
        Err(e) => fail(e, -1),
    }
}

unsafe fn put_int(val: *mut c_void, len: *mut socklen_t, v: c_int) -> c_int {
    // SAFETY: C contract — `*len` bytes at `val`.
    unsafe {
        if val.is_null() || len.is_null() || (*len as usize) < core::mem::size_of::<c_int>() {
            return fail(errno::EINVAL, -1);
        }
        core::ptr::write_unaligned(val.cast::<c_int>(), v);
        *len = core::mem::size_of::<c_int>() as socklen_t;
    }
    0
}

/// `SO_ERROR` (the socket's error, e.g. `ECONNRESET`; 0 = none),
/// `SO_TYPE`, `SO_RCVTIMEO`, `SO_REUSEADDR` (always 0).
#[no_mangle]
pub unsafe extern "C" fn getsockopt(fd: c_int, level: c_int, opt: c_int, val: *mut c_void, len: *mut socklen_t) -> c_int {
    let (h, _) = match handle(fd) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    if level != SOL_SOCKET {
        return fail(errno::ENOPROTOOPT, -1);
    }
    match opt {
        SO_ERROR | SO_TYPE => match call(net::OP_STATUS, h, 0, 0) {
            Ok(w) => {
                let v = if opt == SO_ERROR {
                    (w & 0xFFFF_FFFF) as c_int
                } else if w >> 32 == net::KIND_UDP {
                    SOCK_DGRAM
                } else {
                    SOCK_STREAM
                };
                // SAFETY: forwarded C contract.
                unsafe { put_int(val, len, v) }
            }
            Err(e) => fail(e, -1),
        },
        // SAFETY: forwarded C contract.
        SO_REUSEADDR => unsafe { put_int(val, len, 0) },
        SO_RCVTIMEO => {
            let ms = crate::fs::socket_timeout(fd).unwrap_or(0);
            // SAFETY: C contract — `*len` bytes at `val`.
            unsafe {
                if val.is_null() || len.is_null() || (*len as usize) < core::mem::size_of::<timeval>() {
                    return fail(errno::EINVAL, -1);
                }
                let tv = timeval { tv_sec: (ms / 1000) as _, tv_usec: ((ms % 1000) * 1000) as _ };
                core::ptr::write_unaligned(val.cast::<timeval>(), tv);
                *len = core::mem::size_of::<timeval>() as socklen_t;
            }
            0
        }
        _ => fail(errno::ENOPROTOOPT, -1),
    }
}

pub const F_GETFD: c_int = 1;
pub const F_SETFD: c_int = 2;
pub const F_GETFL: c_int = 3;
pub const F_SETFL: c_int = 4;

/// `fcntl`: `F_GETFL`/`F_SETFL` (`O_NONBLOCK` on sockets), `F_GETFD`/
/// `F_SETFD` (accepted; there is no exec, so close-on-exec means nothing).
#[no_mangle]
pub unsafe extern "C" fn fcntl(fd: c_int, cmd: c_int, mut args: ...) -> c_int {
    if !crate::fs::fd_valid(fd) {
        return fail(errno::EBADF, -1);
    }
    match cmd {
        F_GETFD => 0,
        F_SETFD => 0,
        F_GETFL => crate::fs::status_flags(fd).unwrap_or(2),
        F_SETFL => {
            // SAFETY: C contract — F_SETFL passes an int.
            let fl: c_int = unsafe { args.next_arg() };
            match crate::fs::set_status_flags(fd, fl) {
                Ok(()) => 0,
                Err(e) => fail(e, -1),
            }
        }
        _ => fail(errno::EINVAL, -1),
    }
}

#[repr(C)]
pub struct pollfd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}

/// Timeout for the server: C's -1 (forever) / 0 (just look) / ms.
fn poll_timeout(ms: c_int) -> u64 {
    match ms {
        t if t < 0 => 0,
        0 => net::NO_WAIT,
        t => t as u64,
    }
}

/// `poll`: sockets through the network server (it answers once one of
/// them is ready or the time is up); files and the console count as always
/// ready, as POSIX has it for regular files.
#[no_mangle]
pub unsafe extern "C" fn poll(fds: *mut pollfd, n: u64, timeout: c_int) -> c_int {
    if n as usize > net::POLL_MAX || (n > 0 && fds.is_null()) {
        return fail(errno::EINVAL, -1);
    }
    // SAFETY: C contract — `n` entries at `fds`.
    let fds = unsafe { core::slice::from_raw_parts_mut(fds, n as usize) };
    let mut ready = 0;
    let mut socks = 0usize;
    for p in fds.iter_mut() {
        p.revents = 0;
        if p.fd < 0 {
            continue;
        }
        if !crate::fs::fd_valid(p.fd) {
            p.revents = net::POLLNVAL as i16;
            ready += 1;
        } else if crate::fs::is_socket(p.fd) {
            socks += 1;
        } else {
            p.revents = p.events & (net::POLLIN | net::POLLOUT) as i16;
            if p.revents != 0 {
                ready += 1;
            }
        }
    }
    if socks == 0 {
        if ready == 0 && timeout != 0 {
            // Nothing that could ever become ready: just sleep.
            if timeout > 0 {
                let d = crate::time::timespec { tv_sec: i64::from(timeout / 1000), tv_nsec: i64::from(timeout % 1000) * 1_000_000 };
                // SAFETY: a valid timespec.
                unsafe { crate::pthread::nanosleep(&d, core::ptr::null_mut()) };
            } else {
                return fail(errno::EINVAL, -1); // would sleep forever
            }
        }
        return ready;
    }
    let l = match lease() {
        Ok(l) => l,
        Err(e) => return fail(e, -1),
    };
    let f = l.frame();
    let mut k = 0;
    for p in fds.iter() {
        if p.fd >= 0 && p.revents == 0 && crate::fs::is_socket(p.fd) {
            let (h, _) = crate::fs::socket_of(p.fd).unwrap_or((u64::from(u32::MAX), 0));
            let e = net::PollEntry { sock: h as u32, events: p.events as u16, revents: 0 };
            // SAFETY: k < POLL_MAX entries of 8 bytes fit in the frame.
            unsafe { core::ptr::write_unaligned(f.add(k * 8).cast::<net::PollEntry>(), e) };
            k += 1;
        }
    }
    let t = if ready > 0 { net::NO_WAIT } else { poll_timeout(timeout) };
    if let Err(e) = l.call(net::OP_POLL, k as u64, t, 0) {
        return fail(e, -1);
    }
    let mut k = 0;
    for p in fds.iter_mut() {
        if p.fd >= 0 && p.revents == 0 && crate::fs::is_socket(p.fd) {
            // SAFETY: as written above, now with revents.
            let e = unsafe { core::ptr::read_unaligned(f.add(k * 8).cast::<net::PollEntry>()) };
            p.revents = e.revents as i16;
            if p.revents != 0 {
                ready += 1;
            }
            k += 1;
        }
    }
    ready
}

/// `fd_set`: one bit per descriptor (`FD_SETSIZE` = 64, the size of the
/// descriptor table).
#[repr(C)]
pub struct fd_set {
    pub bits: [u64; 1],
}

/// `select` on top of `poll`. `exceptfds` never fire (no out-of-band data).
#[no_mangle]
pub unsafe extern "C" fn select(nfds: c_int, r: *mut fd_set, w: *mut fd_set, x: *mut fd_set, tv: *mut timeval) -> c_int {
    if !(0..=64).contains(&nfds) {
        return fail(errno::EINVAL, -1);
    }
    let get = |s: *mut fd_set, fd: c_int| -> bool {
        // SAFETY: C contract — a non-null set is a valid fd_set.
        !s.is_null() && unsafe { (*s).bits[0] } & (1u64 << fd) != 0
    };
    let mut list: [pollfd; 64] = core::array::from_fn(|_| pollfd { fd: -1, events: 0, revents: 0 });
    let mut n = 0;
    for fd in 0..nfds {
        let ev = if get(r, fd) { net::POLLIN as i16 } else { 0 } | if get(w, fd) { net::POLLOUT as i16 } else { 0 };
        if ev != 0 {
            list[n] = pollfd { fd, events: ev, revents: 0 };
            n += 1;
        }
    }
    let timeout = if tv.is_null() {
        -1
    } else {
        // SAFETY: C contract.
        let t = unsafe { core::ptr::read_unaligned(tv) };
        if t.tv_sec < 0 || t.tv_usec < 0 {
            return fail(errno::EINVAL, -1);
        }
        (t.tv_sec as i64 * 1000 + (t.tv_usec as i64 + 999) / 1000).min(i64::from(c_int::MAX)) as c_int
    };
    // SAFETY: `list` holds `n` entries.
    let rc = unsafe { poll(list.as_mut_ptr(), n as u64, timeout) };
    if rc < 0 {
        return -1;
    }
    let mut count = 0;
    // SAFETY: C contract — non-null sets are writable.
    unsafe {
        for s in [r, w, x] {
            if !s.is_null() {
                (*s).bits[0] = 0;
            }
        }
        for p in &list[..n] {
            if p.revents & net::POLLNVAL as i16 != 0 {
                return fail(errno::EBADF, -1);
            }
            let any = (net::POLLERR | net::POLLHUP) as i16;
            if !r.is_null() && p.events & net::POLLIN as i16 != 0 && p.revents & (net::POLLIN as i16 | any) != 0 {
                (*r).bits[0] |= 1 << p.fd;
                count += 1;
            }
            if !w.is_null() && p.events & net::POLLOUT as i16 != 0 && p.revents & (net::POLLOUT as i16 | any) != 0 {
                (*w).bits[0] |= 1 << p.fd;
                count += 1;
            }
        }
    }
    count
}

// ------------------------------------------------------------- DNS resolver

/// `getaddrinfo` error codes (`netdb.h`).
pub const EAI_AGAIN: c_int = -3;
pub const EAI_FAIL: c_int = -4;
pub const EAI_FAMILY: c_int = -6;
pub const EAI_MEMORY: c_int = -10;
pub const EAI_NONAME: c_int = -2;
pub const EAI_SERVICE: c_int = -8;
pub const EAI_SOCKTYPE: c_int = -7;
pub const EAI_SYSTEM: c_int = -11;
pub const AI_PASSIVE: c_int = 1;
pub const AI_NUMERICHOST: c_int = 4;

/// At most this many addresses per name.
const MAX_ADDRS: usize = 8;

/// The DNS server: `XERNEL_DNS=a.b.c.d[:port]` in the environment, else the
/// one DHCP named. Host order.
fn dns_server() -> Option<(u32, u16)> {
    if let Some(v) = xstd::env::get(b"XERNEL_DNS") {
        let (host, port) = match v.iter().position(|&c| c == b':') {
            Some(k) => (&v[..k], core::str::from_utf8(&v[k + 1..]).ok()?.parse::<u16>().ok()?),
            None => (v, 53),
        };
        return Some((parse_ipv4_bytes(host)?, port));
    }
    match call(net::OP_INFO, net::INFO_DNS, 0, 0) {
        Ok(ip) if ip != 0 => Some((ip as u32, 53)),
        _ => None,
    }
}

/// Encode `name` as DNS labels into `q`; the new length.
fn put_name(q: &mut [u8], mut n: usize, name: &[u8]) -> Option<usize> {
    let name = name.strip_suffix(b".").unwrap_or(name);
    for label in name.split(|&c| c == b'.') {
        if label.is_empty() || label.len() > 63 || n + 1 + label.len() >= q.len() {
            return None;
        }
        q[n] = label.len() as u8;
        q[n + 1..n + 1 + label.len()].copy_from_slice(label);
        n += 1 + label.len();
    }
    q[n] = 0;
    Some(n + 1)
}

/// Skip a (possibly compressed) name at `i`; the offset after it.
fn skip_name(m: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let l = *m.get(i)?;
        if l & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        if l == 0 {
            return Some(i + 1);
        }
        i += 1 + usize::from(l);
    }
}

/// The A records of a DNS answer to query `id`.
fn parse_answer(m: &[u8], id: u16, out: &mut [u32; MAX_ADDRS], ttl: &mut u32) -> Result<usize, c_int> {
    if m.len() < 12 || u16::from_be_bytes([m[0], m[1]]) != id || m[2] & 0x80 == 0 {
        return Err(EAI_AGAIN); // not ours: keep waiting
    }
    match m[3] & 0x0F {
        0 => {}
        3 => return Err(EAI_NONAME),
        _ => return Err(EAI_FAIL),
    }
    let qd = u16::from_be_bytes([m[4], m[5]]);
    let an = u16::from_be_bytes([m[6], m[7]]);
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(m, i).ok_or(EAI_FAIL)? + 4;
    }
    let mut n = 0;
    for _ in 0..an {
        i = skip_name(m, i).ok_or(EAI_FAIL)?;
        let rr = m.get(i..i + 10).ok_or(EAI_FAIL)?;
        let (ty, class) = (u16::from_be_bytes([rr[0], rr[1]]), u16::from_be_bytes([rr[2], rr[3]]));
        let len = usize::from(u16::from_be_bytes([rr[8], rr[9]]));
        let data = m.get(i + 10..i + 10 + len).ok_or(EAI_FAIL)?;
        if ty == 1 && class == 1 && len == 4 && n < MAX_ADDRS {
            out[n] = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            n += 1;
            *ttl = (*ttl).min(u32::from_be_bytes([rr[4], rr[5], rr[6], rr[7]]));
        }
        i += 10 + len;
    }
    if n == 0 {
        Err(EAI_NONAME) // the name exists, but has no IPv4 address
    } else {
        Ok(n)
    }
}

/// Ask the DNS server for the A records of `name` over UDP: up to three
/// tries, one second each. Host order.
fn dns_query(name: &[u8], out: &mut [u32; MAX_ADDRS], ttl: &mut u32) -> Result<usize, c_int> {
    let (server, port) = dns_server().ok_or(EAI_FAIL)?;
    let id = (xstd::time::monotonic_ns().unwrap_or(0) as u16) ^ 0x5845;
    let mut q = [0u8; 300];
    q[0..2].copy_from_slice(&id.to_be_bytes());
    q[2] = 0x01; // recursion desired
    q[5] = 1; // one question
    let n = put_name(&mut q, 12, name).ok_or(EAI_NONAME)?;
    q[n..n + 4].copy_from_slice(&[0, 1, 0, 1]); // type A, class IN
    let qlen = n + 4;
    let h = call(net::OP_SOCKET, net::KIND_UDP, 0, 0).map_err(|_| EAI_SYSTEM)?;
    let r = (|| {
        let l = lease().map_err(|_| EAI_SYSTEM)?;
        for _ in 0..3 {
            // SAFETY: the frame holds FRAME_BYTES; the query is shorter.
            unsafe { core::ptr::copy_nonoverlapping(q.as_ptr(), l.frame(), qlen) };
            l.call(net::OP_SENDTO, h, qlen as u64, net::addr(server, port)).map_err(|_| EAI_SYSTEM)?;
            let end = xstd::time::monotonic_ns().unwrap_or(0) + 1_000_000_000;
            loop {
                let left = end.saturating_sub(xstd::time::monotonic_ns().unwrap_or(0)) / 1_000_000;
                if left == 0 {
                    break;
                }
                let Ok(got) = l.call(net::OP_RECVFROM, h, 512, left) else {
                    break; // timed out: ask again
                };
                let (from, from_port) = frame_peer(l.frame());
                if from != server || from_port != port {
                    continue;
                }
                // SAFETY: the server wrote `got` bytes after the header.
                let m = unsafe { core::slice::from_raw_parts(l.frame().add(net::FROM_HDR), got as usize) };
                match parse_answer(m, id, out, ttl) {
                    Err(EAI_AGAIN) => continue,
                    r => return r,
                }
            }
        }
        Err(EAI_AGAIN)
    })();
    let _ = call(net::OP_CLOSE, h, 0, 0);
    r
}

/// Names in `/etc/hosts` ("address name alias ..." per line, `#` starts a
/// comment; the first 4 KiB are read). Host order.
fn hosts_lookup(name: &[u8], out: &mut [u32; MAX_ADDRS]) -> Option<usize> {
    let name = name.strip_suffix(b".").unwrap_or(name);
    // SAFETY: the errno lvalue of this thread.
    let saved = unsafe { *errno::__errno_location() };
    // SAFETY: a NUL-terminated path.
    let fd = unsafe { crate::fs::open(b"/etc/hosts\0".as_ptr().cast(), 0) };
    if fd < 0 {
        // SAFETY: as above — a missing file is no error of the caller's.
        unsafe { *errno::__errno_location() = saved };
        return None;
    }
    let mut buf = [0u8; 4096];
    let mut len = 0;
    while len < buf.len() {
        let r = crate::fs::read(fd, buf[len..].as_mut_ptr().cast(), buf.len() - len);
        if r <= 0 {
            break;
        }
        len += r as usize;
    }
    crate::fs::close(fd);
    let mut n = 0;
    for line in buf[..len].split(|&c| c == b'\n') {
        let line = line.split(|&c| c == b'#').next().unwrap_or(&[]);
        let mut words = line.split(|c| c.is_ascii_whitespace()).filter(|w| !w.is_empty());
        let Some(ip) = words.next().and_then(parse_ipv4_bytes) else {
            continue;
        };
        if words.any(|w| w.eq_ignore_ascii_case(name)) && n < MAX_ADDRS {
            out[n] = ip;
            n += 1;
        }
    }
    (n > 0).then_some(n)
}

/// Answers DNS gave, kept for their time to live (at most 16 names, at most
/// one hour). Only positive answers.
struct CacheEntry {
    name: [u8; 64],
    len: usize,
    addrs: [u32; MAX_ADDRS],
    n: usize,
    until_ns: u64,
}

const CACHE: usize = 16;
static DNS_CACHE: Global<[CacheEntry; CACHE]> =
    Global::new([const { CacheEntry { name: [0; 64], len: 0, addrs: [0; MAX_ADDRS], n: 0, until_ns: 0 } }; CACHE]);
static CACHE_LOCK: RawMutex = RawMutex::new();

fn now_ns() -> u64 {
    xstd::time::monotonic_ns().unwrap_or(0)
}

fn cache_get(name: &[u8], out: &mut [u32; MAX_ADDRS]) -> Option<usize> {
    CACHE_LOCK.lock();
    // SAFETY: under CACHE_LOCK.
    let c = unsafe { &*DNS_CACHE.get() };
    let now = now_ns();
    let hit = c.iter().find(|e| e.n > 0 && e.until_ns > now && e.name[..e.len].eq_ignore_ascii_case(name)).map(|e| {
        out[..e.n].copy_from_slice(&e.addrs[..e.n]);
        e.n
    });
    CACHE_LOCK.unlock();
    hit
}

fn cache_put(name: &[u8], addrs: &[u32], ttl: u32) {
    if name.len() > 64 || ttl == 0 {
        return;
    }
    CACHE_LOCK.lock();
    // SAFETY: under CACHE_LOCK.
    let c = unsafe { &mut *DNS_CACHE.get() };
    let now = now_ns();
    // The same name, else an expired entry, else the one that expires first.
    let k = c
        .iter()
        .position(|e| e.n > 0 && e.name[..e.len].eq_ignore_ascii_case(name))
        .or_else(|| c.iter().position(|e| e.until_ns <= now))
        .unwrap_or_else(|| (0..CACHE).min_by_key(|&k| c[k].until_ns).unwrap_or(0));
    let e = &mut c[k];
    e.name[..name.len()].copy_from_slice(name);
    e.len = name.len();
    e.addrs[..addrs.len()].copy_from_slice(addrs);
    e.n = addrs.len();
    e.until_ns = now + u64::from(ttl.min(3600)) * 1_000_000_000;
    CACHE_LOCK.unlock();
}

/// Addresses of `name` (host order): a dotted quad as is, `localhost`
/// without asking anyone, then `/etc/hosts`, then the cache, then DNS.
fn resolve(name: &[u8], numeric_only: bool, out: &mut [u32; MAX_ADDRS]) -> Result<usize, c_int> {
    if let Some(ip) = parse_ipv4_bytes(name) {
        out[0] = ip;
        return Ok(1);
    }
    if numeric_only {
        return Err(EAI_NONAME);
    }
    if name.eq_ignore_ascii_case(b"localhost") || name.eq_ignore_ascii_case(b"localhost.") {
        out[0] = 0x7F00_0001;
        return Ok(1);
    }
    if let Some(n) = hosts_lookup(name, out) {
        return Ok(n);
    }
    let key = name.strip_suffix(b".").unwrap_or(name);
    if let Some(n) = cache_get(key, out) {
        DNS_CACHE_HITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        return Ok(n);
    }
    let mut ttl = u32::MAX;
    let n = dns_query(name, out, &mut ttl)?;
    cache_put(key, &out[..n], ttl);
    Ok(n)
}

/// How many names the cache answered (for tests: `xernel_dns_cache_hits`).
static DNS_CACHE_HITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn xernel_dns_cache_hits() -> u64 {
    DNS_CACHE_HITS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Interrupts the network card has raised so far, -1 with `errno` when the
/// network server polls it (`EOPNOTSUPP`) or is not reachable (since 0.54).
#[no_mangle]
pub extern "C" fn xernel_net_interrupts() -> i64 {
    match call(net::OP_INFO, net::INFO_INTERRUPTS, 0, 0) {
        Ok(n) => n as i64,
        Err(e) => fail(e, -1),
    }
}

/// Well-known service names (there is no `/etc/services`).
const SERVICES: &[(&[u8], u16)] = &[
    (b"echo", 7),
    (b"discard", 9),
    (b"daytime", 13),
    (b"ftp", 21),
    (b"ssh", 22),
    (b"telnet", 23),
    (b"smtp", 25),
    (b"domain", 53),
    (b"http", 80),
    (b"pop3", 110),
    (b"ntp", 123),
    (b"imap", 143),
    (b"https", 443),
    (b"submission", 587),
    (b"imaps", 993),
];

fn service_port(s: &[u8]) -> Option<u16> {
    if let Some(p) = core::str::from_utf8(s).ok().and_then(|t| t.parse::<u16>().ok()) {
        return Some(p);
    }
    SERVICES.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|&(_, p)| p)
}

#[repr(C)]
pub struct addrinfo {
    pub ai_flags: c_int,
    pub ai_family: c_int,
    pub ai_socktype: c_int,
    pub ai_protocol: c_int,
    pub ai_addrlen: socklen_t,
    pub ai_addr: *mut sockaddr_in,
    pub ai_canonname: *mut c_char,
    pub ai_next: *mut addrinfo,
}

/// One allocation per entry: the `addrinfo` followed by its `sockaddr_in`.
#[repr(C)]
struct AiBlock {
    ai: addrinfo,
    sa: sockaddr_in,
}

/// `getaddrinfo(node, service, hints, res)`: IPv4 only. `service` must be
/// numeric. One entry per address and (without a socket type in `hints`)
/// per type, stream first.
#[no_mangle]
pub unsafe extern "C" fn getaddrinfo(node: *const c_char, service: *const c_char, hints: *const addrinfo, res: *mut *mut addrinfo) -> c_int {
    if res.is_null() || (node.is_null() && service.is_null()) {
        return EAI_NONAME;
    }
    // SAFETY: C contract — `hints` is null or an addrinfo.
    let (flags, family, socktype, protocol) = match unsafe { hints.as_ref() } {
        Some(h) => (h.ai_flags, h.ai_family, h.ai_socktype, h.ai_protocol),
        None => (0, AF_UNSPEC, 0, 0),
    };
    if family != AF_UNSPEC && family != AF_INET {
        return EAI_FAMILY;
    }
    let types: &[(c_int, c_int)] = match socktype {
        0 => &[(SOCK_STREAM, IPPROTO_TCP), (SOCK_DGRAM, IPPROTO_UDP)],
        SOCK_STREAM => &[(SOCK_STREAM, IPPROTO_TCP)],
        SOCK_DGRAM => &[(SOCK_DGRAM, IPPROTO_UDP)],
        _ => return EAI_SOCKTYPE,
    };
    let port = if service.is_null() {
        0
    } else {
        // SAFETY: C contract — NUL-terminated.
        match service_port(unsafe { cbytes(service) }) {
            Some(p) => p,
            None => return EAI_SERVICE,
        }
    };
    let mut addrs = [0u32; MAX_ADDRS];
    let n = if node.is_null() {
        addrs[0] = if flags & AI_PASSIVE != 0 { 0 } else { 0x7F00_0001 };
        1
    } else {
        // SAFETY: C contract — NUL-terminated.
        match resolve(unsafe { cbytes(node) }, flags & AI_NUMERICHOST != 0, &mut addrs) {
            Ok(n) => n,
            Err(e) => return e,
        }
    };
    let mut head: *mut addrinfo = core::ptr::null_mut();
    let mut tail: *mut *mut addrinfo = &mut head;
    for &ip in &addrs[..n] {
        for &(ty, proto) in types {
            let b = crate::malloc::calloc(1, core::mem::size_of::<AiBlock>()).cast::<AiBlock>();
            if b.is_null() {
                // SAFETY: the list built so far.
                unsafe { freeaddrinfo(head) };
                return EAI_MEMORY;
            }
            // SAFETY: a fresh, zeroed, suitably aligned block.
            unsafe {
                (*b).sa = sockaddr_in { sin_family: AF_INET as u16, sin_port: port.to_be(), sin_addr: ip.to_be(), sin_zero: [0; 8] };
                (*b).ai = addrinfo {
                    ai_flags: flags,
                    ai_family: AF_INET,
                    ai_socktype: ty,
                    ai_protocol: if protocol != 0 { protocol } else { proto },
                    ai_addrlen: core::mem::size_of::<sockaddr_in>() as socklen_t,
                    ai_addr: &raw mut (*b).sa,
                    ai_canonname: core::ptr::null_mut(),
                    ai_next: core::ptr::null_mut(),
                };
                *tail = &raw mut (*b).ai;
                tail = &raw mut (*b).ai.ai_next;
            }
        }
    }
    // SAFETY: C contract — `res` is writable.
    unsafe { *res = head };
    0
}

#[no_mangle]
pub unsafe extern "C" fn freeaddrinfo(mut ai: *mut addrinfo) {
    while !ai.is_null() {
        // SAFETY: entries come from `getaddrinfo` (the addrinfo is the start
        // of its block).
        let next = unsafe { (*ai).ai_next };
        // SAFETY: as above.
        unsafe { crate::malloc::free(ai.cast()) };
        ai = next;
    }
}

#[no_mangle]
pub extern "C" fn gai_strerror(e: c_int) -> *const c_char {
    let s: &[u8] = match e {
        0 => b"Success\0",
        EAI_AGAIN => b"Temporary failure in name resolution\0",
        EAI_FAIL => b"Non-recoverable failure in name resolution\0",
        EAI_FAMILY => b"Address family not supported\0",
        EAI_MEMORY => b"Out of memory\0",
        EAI_NONAME => b"Name or service not known\0",
        EAI_SERVICE => b"Service not supported\0",
        EAI_SOCKTYPE => b"Socket type not supported\0",
        EAI_SYSTEM => b"System error\0",
        _ => b"Unknown error\0",
    };
    s.as_ptr().cast()
}

#[repr(C)]
pub struct hostent {
    pub h_name: *mut c_char,
    pub h_aliases: *mut *mut c_char,
    pub h_addrtype: c_int,
    pub h_length: c_int,
    pub h_addr_list: *mut *mut c_char,
}

struct HostBuf {
    name: [u8; 256],
    addrs: [u32; MAX_ADDRS],
    list: [*mut c_char; MAX_ADDRS + 1],
    aliases: [*mut c_char; 1],
    h: hostent,
}

static HOST: Global<HostBuf> = Global::new(HostBuf {
    name: [0; 256],
    addrs: [0; MAX_ADDRS],
    list: [core::ptr::null_mut(); MAX_ADDRS + 1],
    aliases: [core::ptr::null_mut(); 1],
    h: hostent {
        h_name: core::ptr::null_mut(),
        h_aliases: core::ptr::null_mut(),
        h_addrtype: 0,
        h_length: 0,
        h_addr_list: core::ptr::null_mut(),
    },
});

/// `h_errno` values.
pub const HOST_NOT_FOUND: c_int = 1;
pub const TRY_AGAIN: c_int = 2;
pub const NO_RECOVERY: c_int = 3;

static H_ERRNO: Global<c_int> = Global::new(0);

#[no_mangle]
pub extern "C" fn __h_errno_location() -> *mut c_int {
    H_ERRNO.get()
}

/// The old interface: one static result (not thread-safe, as in C).
#[no_mangle]
pub unsafe extern "C" fn gethostbyname(name: *const c_char) -> *mut hostent {
    if name.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: C contract — NUL-terminated.
    let bytes = unsafe { cbytes(name) };
    let mut addrs = [0u32; MAX_ADDRS];
    let n = match resolve(bytes, false, &mut addrs) {
        Ok(n) => n,
        Err(e) => {
            // SAFETY: the h_errno global.
            unsafe {
                *H_ERRNO.get() = match e {
                    EAI_NONAME => HOST_NOT_FOUND,
                    EAI_AGAIN => TRY_AGAIN,
                    _ => NO_RECOVERY,
                }
            };
            return core::ptr::null_mut();
        }
    };
    // SAFETY: the static result buffer; C makes no promise across calls.
    let hb = unsafe { &mut *HOST.get() };
    let k = bytes.len().min(255);
    hb.name[..k].copy_from_slice(&bytes[..k]);
    hb.name[k] = 0;
    for i in 0..n {
        hb.addrs[i] = addrs[i].to_be();
        hb.list[i] = (&raw mut hb.addrs[i]).cast();
    }
    hb.list[n] = core::ptr::null_mut();
    hb.aliases[0] = core::ptr::null_mut();
    hb.h = hostent {
        h_name: hb.name.as_mut_ptr().cast(),
        h_aliases: hb.aliases.as_mut_ptr(),
        h_addrtype: AF_INET,
        h_length: 4,
        h_addr_list: hb.list.as_mut_ptr(),
    };
    &raw mut hb.h
}
