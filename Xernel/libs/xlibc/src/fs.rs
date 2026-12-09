//! Files: `fcntl.h`, `sys/stat.h`, `dirent.h` and the file half of `unistd.h`,
//! as a client of a file server speaking `xstd::vfs`.
//!
//! The session is opened on first use: `XERNEL_NAMES=<slot>` (set by the
//! parent) names the cap to the name service; xlibc looks up `"vfs"`, opens a
//! session and attaches the shared frame. Without a name service or a `"vfs"`
//! entry, every file call fails with `ENOSYS` — there is no ambient file
//! system. xlibc keeps its own caps in [`SLOT_VFS`]..=[`SLOT_FRAME`].
//!
//! Descriptors 0–2 stay the console; 3.. map to server-side fds. The file
//! offset is kept here (like a per-descriptor open file description) and
//! translated into `pread`/`pwrite` requests.

use crate::errno;
use crate::types::{c_char, c_int, c_long, c_void, cstr_len, size_t, ssize_t};
use crate::Global;
use xstd::vfs::{self, flags, DirEntry, Request, Stat};

pub const FD_MAX: usize = 64;
const FIRST_FILE_FD: usize = 3;

#[derive(Clone, Copy)]
struct Desc {
    sfd: u64,
    off: u64,
    flags: u64,
}

#[derive(Clone, Copy)]
struct Session {
    /// Slot of our badged session cap.
    req: u64,
    /// Where the shared frame is mapped.
    frame: u64,
}

/// CNode slots xlibc reserves for itself: the top of the CNode (128 slots
/// since 0.50; until then 61..=63, now inside the range `xernel_slot_alloc`
/// hands out).
pub const SLOT_VFS: u64 = 125;
pub const SLOT_SESSION: u64 = 126;
pub const SLOT_FRAME: u64 = 127;

/// 0 = not looked up yet, 1 = connected, 2 = no file service.
static STATE: Global<(u8, Session)> = Global::new((0, Session { req: 0, frame: 0 }));
static FDS: Global<[Option<Desc>; FD_MAX]> = Global::new([None; FD_MAX]);

/// Parse a decimal slot number.
pub(crate) fn parse_slot(v: &[u8]) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    let mut n = 0u64;
    for &d in v {
        n = n.checked_mul(10)?.checked_add(u64::from((d as char).to_digit(10)?))?;
    }
    Some(n)
}

/// Slot of the cap to the name service, from `XERNEL_NAMES`.
pub(crate) fn names_slot() -> Option<u64> {
    xstd::env::get(b"XERNEL_NAMES").and_then(parse_slot)
}

fn connect() -> Option<Session> {
    use xstd::ipc::{self, Msg};
    let names = names_slot()?;
    xstd::names::lookup(names, b"vfs", SLOT_VFS).ok()?;
    let mut m = Msg::new(vfs::OP_SESSION);
    ipc::call(SLOT_VFS, &mut m, ipc::NO_CAP, SLOT_SESSION).ok()?;
    if (m.word as i64) < 0 {
        return None;
    }
    let mut m = Msg::new(vfs::OP_ATTACH_FRAME);
    ipc::call(SLOT_SESSION, &mut m, ipc::NO_CAP, SLOT_FRAME).ok()?;
    let frame = xstd::shm::map(SLOT_FRAME).ok()?;
    Some(Session { req: SLOT_SESSION, frame })
}

/// Serializes everything that touches the shared frame or the fd table: one
/// session per process, used by any number of threads.
static FS_LOCK: xstd::sync::RawMutex = xstd::sync::RawMutex::new();

fn session() -> Result<Session, c_int> {
    // SAFETY: single-threaded process.
    let st = unsafe { &mut *STATE.get() };
    if st.0 == 0 {
        st.0 = 2;
        if let Some(sess) = connect() {
            st.1 = sess;
            st.0 = 1;
        }
    }
    if st.0 == 1 {
        Ok(st.1)
    } else {
        Err(errno::ENOSYS)
    }
}

/// One round trip. `path` and `data` are copied into the shared frame; the
/// reply's data (if any) is read back by the caller from [`data_area`].
/// Holds [`FS_LOCK`] for the whole POSIX call: request AND reading the reply
/// back out of the shared frame must not interleave with another thread.
struct FsGuard;

impl FsGuard {
    fn new() -> Self {
        FS_LOCK.lock();
        Self
    }
}

impl Drop for FsGuard {
    fn drop(&mut self) {
        FS_LOCK.unlock();
    }
}

/// One round trip. Callers hold an [`FsGuard`].
fn call(op: u64, mut req: Request, path: &[u8], data: &[u8]) -> Result<u64, c_int> {
    let s = session()?;
    if path.len() > vfs::PATH_MAX {
        return Err(errno::ENAMETOOLONG);
    }
    req.path_len = path.len() as u64;
    // SAFETY: the frame is FRAME_BYTES long and mapped; offsets are in range.
    unsafe {
        core::ptr::write_volatile(s.frame as *mut Request, req);
        let base = s.frame as *mut u8;
        core::ptr::copy_nonoverlapping(path.as_ptr(), base.add(vfs::PATH_OFF), path.len());
        core::ptr::copy_nonoverlapping(data.as_ptr(), base.add(vfs::DATA_OFF), data.len().min(vfs::DATA_MAX));
    }
    let mut m = xstd::ipc::Msg::new(op);
    xstd::ipc::call(s.req, &mut m, xstd::ipc::NO_CAP, xstd::ipc::NO_CAP).map_err(|_| errno::EIO)?;
    let w = m.word as i64;
    if w < 0 {
        Err(w.unsigned_abs() as c_int)
    } else {
        Ok(w as u64)
    }
}

fn data_area() -> *const u8 {
    // SAFETY: only reached after a successful `call`, so the session exists.
    unsafe { (*STATE.get()).1.frame as *const u8 }.wrapping_add(vfs::DATA_OFF)
}

fn read_back<T: Copy>() -> T {
    // SAFETY: the server wrote a T at DATA_OFF for this reply.
    unsafe { core::ptr::read_unaligned(data_area().cast::<T>()) }
}

/// Map a C result to the C convention: value, or -1 with errno.
fn ret<T: TryFrom<u64> + From<i8>>(r: Result<u64, c_int>) -> T {
    match r {
        Ok(v) => T::try_from(v).unwrap_or_else(|_| T::from(-1)),
        Err(e) => {
            errno::set(e);
            T::from(-1)
        }
    }
}

unsafe fn path_of<'a>(p: *const c_char) -> Result<&'a [u8], c_int> {
    if p.is_null() {
        return Err(errno::EFAULT);
    }
    // SAFETY: C contract — NUL-terminated.
    let s = unsafe { core::slice::from_raw_parts(p.cast::<u8>(), cstr_len(p)) };
    if s.is_empty() {
        return Err(errno::ENOENT); // POSIX: "" names no file
    }
    Ok(s)
}

/// Marks a descriptor as a socket (`crate::net`); `sfd` is then the
/// server's socket handle and `off` the receive timeout in ms.
pub(crate) const F_SOCKET: u64 = 1 << 62;
/// A socket with `O_NONBLOCK`: receiving and accepting never wait.
pub(crate) const F_NONBLOCK: u64 = 1 << 61;

fn raw_desc(fd: c_int) -> Result<Desc, c_int> {
    let i = usize::try_from(fd).map_err(|_| errno::EBADF)?;
    // SAFETY: single-threaded process.
    unsafe { (*FDS.get()).get(i).copied().flatten() }.ok_or(errno::EBADF)
}

/// A FILE descriptor; sockets have no offset, size or path.
fn desc(fd: c_int) -> Result<Desc, c_int> {
    let d = raw_desc(fd)?;
    if d.flags & F_SOCKET != 0 {
        return Err(errno::ESPIPE);
    }
    Ok(d)
}

/// The socket behind `fd`: `(handle, receive timeout in ms)` — the timeout
/// is `xstd::net::NO_WAIT` for a non-blocking socket.
pub(crate) fn socket_of(fd: c_int) -> Result<(u64, u64), c_int> {
    let d = raw_desc(fd)?;
    if d.flags & F_SOCKET == 0 {
        return Err(errno::ENOTSOCK);
    }
    Ok((d.sfd, if d.flags & F_NONBLOCK != 0 { xstd::net::NO_WAIT } else { d.off }))
}

/// The receive timeout set with `SO_RCVTIMEO` (ms, 0 = none).
pub(crate) fn socket_timeout(fd: c_int) -> Result<u64, c_int> {
    let d = raw_desc(fd)?;
    if d.flags & F_SOCKET == 0 {
        return Err(errno::ENOTSOCK);
    }
    Ok(d.off)
}

/// `fcntl(F_GETFL)`: `O_NONBLOCK` on sockets; files report `O_RDWR`.
pub(crate) fn status_flags(fd: c_int) -> Result<c_int, c_int> {
    let d = raw_desc(fd)?;
    Ok(if d.flags & F_NONBLOCK != 0 { O_NONBLOCK | 2 } else { 2 })
}

/// `fcntl(F_SETFL)`: only `O_NONBLOCK`, and only sockets honour it.
pub(crate) fn set_status_flags(fd: c_int, fl: c_int) -> Result<(), c_int> {
    let _guard = FsGuard::new();
    let mut d = raw_desc(fd)?;
    if d.flags & F_SOCKET != 0 {
        if fl & O_NONBLOCK != 0 {
            d.flags |= F_NONBLOCK;
        } else {
            d.flags &= !F_NONBLOCK;
        }
        set_desc(fd, Some(d));
    }
    Ok(())
}

pub(crate) const O_NONBLOCK: c_int = 0o4000;

/// Does `fd` name anything (console 0–2 or a descriptor)?
pub(crate) fn fd_valid(fd: c_int) -> bool {
    (0..FIRST_FILE_FD as c_int).contains(&fd) || raw_desc(fd).is_ok()
}

pub(crate) fn is_socket(fd: c_int) -> bool {
    socket_of(fd).is_ok()
}

/// Enter a socket into the descriptor table.
pub(crate) fn socket_fd(handle: u64) -> Result<c_int, c_int> {
    let _guard = FsGuard::new();
    // SAFETY: under FS_LOCK.
    let slot = unsafe { (*FDS.get()).iter().skip(FIRST_FILE_FD).position(Option::is_none) }
        .map(|i| i + FIRST_FILE_FD)
        .ok_or(errno::EMFILE)?;
    set_desc(slot as c_int, Some(Desc { sfd: handle, off: 0, flags: F_SOCKET }));
    Ok(slot as c_int)
}

pub(crate) fn socket_set_timeout(fd: c_int, ms: u64) -> Result<(), c_int> {
    let _guard = FsGuard::new();
    let mut d = raw_desc(fd)?;
    if d.flags & F_SOCKET == 0 {
        return Err(errno::ENOTSOCK);
    }
    d.off = ms;
    set_desc(fd, Some(d));
    Ok(())
}

fn set_desc(fd: c_int, d: Option<Desc>) {
    // SAFETY: single-threaded; fd validated by the caller.
    unsafe { (*FDS.get())[fd as usize] = d };
}

/// Is `fd` a file (not the console)? Used by unistd/stdio to route.
pub(crate) fn is_file(fd: c_int) -> bool {
    raw_desc(fd).is_ok()
}

// ------------------------------------------------------------------- fcntl.h

/// `open(path, flags[, mode])`. Permissions (`mode`) are accepted and ignored:
/// Xernel has no users yet, authority comes from holding the session caps.
#[no_mangle]
pub unsafe extern "C" fn open(path: *const c_char, fl: c_int, _mode: ...) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }.and_then(|p| {
        // SAFETY: single-threaded.
        let slot = unsafe { (*FDS.get()).iter().skip(FIRST_FILE_FD).position(Option::is_none) }
            .map(|i| i + FIRST_FILE_FD)
            .ok_or(errno::EMFILE)?;
        let fl = fl as u64;
        let sfd = call(vfs::OP_OPEN, Request { flags: fl, ..Request::default() }, p, &[])?;
        set_desc(slot as c_int, Some(Desc { sfd, off: 0, flags: fl }));
        Ok(slot as u64)
    });
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn creat(path: *const c_char, mode: u32) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { open(path, (flags::O_CREAT | flags::O_WRONLY | flags::O_TRUNC) as c_int, mode) }
}

#[no_mangle]
pub extern "C" fn close(fd: c_int) -> c_int {
    if let Ok((h, _)) = socket_of(fd) {
        {
            let _guard = FsGuard::new();
            set_desc(fd, None);
        }
        return crate::net::close_handle(h);
    }
    let _guard = FsGuard::new();
    if (0..FIRST_FILE_FD as c_int).contains(&fd) {
        return 0; // the console stays; closing it is a no-op
    }
    let r = desc(fd).and_then(|d| {
        set_desc(fd, None);
        call(vfs::OP_CLOSE, Request { fd: d.sfd, ..Request::default() }, &[], &[])
    });
    ret(r)
}

// ----------------------------------------------------------- reading/writing

fn pread_desc(d: Desc, buf: *mut u8, n: usize, off: u64) -> Result<u64, c_int> {
    let mut done = 0usize;
    while done < n {
        let want = (n - done).min(vfs::DATA_MAX);
        let req = Request { fd: d.sfd, offset: off + done as u64, len: want as u64, ..Request::default() };
        let got = call(vfs::OP_PREAD, req, &[], &[])? as usize;
        // SAFETY: C contract — `buf` holds `n` bytes; got <= want.
        unsafe { core::ptr::copy_nonoverlapping(data_area(), buf.add(done), got.min(want)) };
        done += got.min(want);
        if got < want {
            break; // end of file
        }
    }
    Ok(done as u64)
}

fn pwrite_desc(d: Desc, buf: *const u8, n: usize, off: u64) -> Result<u64, c_int> {
    let mut done = 0usize;
    while done < n {
        let want = (n - done).min(vfs::DATA_MAX);
        // SAFETY: C contract — `buf` holds `n` bytes.
        let chunk = unsafe { core::slice::from_raw_parts(buf.add(done), want) };
        let req = Request { fd: d.sfd, offset: off + done as u64, len: want as u64, ..Request::default() };
        let put = call(vfs::OP_PWRITE, req, &[], chunk)? as usize;
        done += put;
        if put < want {
            break;
        }
    }
    Ok(done as u64)
}

fn file_size(d: Desc) -> Result<u64, c_int> {
    call(vfs::OP_FSTAT, Request { fd: d.sfd, ..Request::default() }, &[], &[])?;
    Ok(read_back::<Stat>().size)
}

/// `read()` for a file descriptor (called from `unistd::read`).
pub(crate) fn read(fd: c_int, buf: *mut c_void, n: size_t) -> ssize_t {
    if is_socket(fd) {
        // SAFETY: forwarded C contract.
        return unsafe { crate::net::recv(fd, buf, n, 0) };
    }
    let _guard = FsGuard::new();
    let r = desc(fd).and_then(|mut d| {
        let got = pread_desc(d, buf.cast(), n, d.off)?;
        d.off += got;
        set_desc(fd, Some(d));
        Ok(got)
    });
    ret(r)
}

/// `write()` for a file descriptor (called from `unistd::write`).
pub(crate) fn write(fd: c_int, buf: *const c_void, n: size_t) -> ssize_t {
    if is_socket(fd) {
        // SAFETY: forwarded C contract.
        return unsafe { crate::net::send(fd, buf, n, 0) };
    }
    let _guard = FsGuard::new();
    let r = desc(fd).and_then(|mut d| {
        let put = pwrite_desc(d, buf.cast(), n, d.off)?;
        // With O_APPEND the server wrote at the end; the offset follows it.
        d.off = if d.flags & flags::O_APPEND != 0 { file_size(d)? } else { d.off + put };
        set_desc(fd, Some(d));
        Ok(put)
    });
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn pread(fd: c_int, buf: *mut c_void, n: size_t, off: i64) -> ssize_t {
    let _guard = FsGuard::new();
    let r = desc(fd).and_then(|d| {
        let off = u64::try_from(off).map_err(|_| errno::EINVAL)?;
        pread_desc(d, buf.cast(), n, off)
    });
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn pwrite(fd: c_int, buf: *const c_void, n: size_t, off: i64) -> ssize_t {
    let _guard = FsGuard::new();
    let r = desc(fd).and_then(|d| {
        let off = u64::try_from(off).map_err(|_| errno::EINVAL)?;
        pwrite_desc(d, buf.cast(), n, off)
    });
    ret(r)
}

pub const SEEK_SET: c_int = 0;
pub const SEEK_CUR: c_int = 1;
pub const SEEK_END: c_int = 2;

#[no_mangle]
pub extern "C" fn lseek(fd: c_int, off: i64, whence: c_int) -> i64 {
    let _guard = FsGuard::new();
    if (0..FIRST_FILE_FD as c_int).contains(&fd) {
        errno::set(errno::ESPIPE);
        return -1;
    }
    let r = desc(fd).and_then(|mut d| {
        let base = match whence {
            SEEK_SET => 0,
            SEEK_CUR => d.off as i64,
            SEEK_END => file_size(d)? as i64,
            _ => return Err(errno::EINVAL),
        };
        let new = base.checked_add(off).filter(|&v| v >= 0).ok_or(errno::EINVAL)?;
        d.off = new as u64;
        set_desc(fd, Some(d));
        Ok(new as u64)
    });
    ret(r)
}

#[no_mangle]
pub extern "C" fn ftruncate(fd: c_int, len: i64) -> c_int {
    let _guard = FsGuard::new();
    let r = desc(fd).and_then(|d| {
        let len = u64::try_from(len).map_err(|_| errno::EINVAL)?;
        call(vfs::OP_TRUNCATE, Request { fd: d.sfd, len, ..Request::default() }, &[], &[])
    });
    ret(r)
}

#[no_mangle]
pub extern "C" fn fsync(fd: c_int) -> c_int {
    // Every write reaches the server before write() returns.
    ret(desc(fd).map(|_| 0))
}

// ------------------------------------------------------------------ metadata

/// `struct stat` with the x86_64 Linux/glibc layout, so ported code that
/// pokes at fields (or at `sizeof(struct stat)`) works unchanged.
#[repr(C)]
pub struct stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_nlink: u64,
    pub st_mode: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub __pad0: u32,
    pub st_rdev: u64,
    pub st_size: i64,
    pub st_blksize: i64,
    pub st_blocks: i64,
    pub st_atim: crate::time::timespec,
    pub st_mtim: crate::time::timespec,
    pub st_ctim: crate::time::timespec,
    pub __unused: [i64; 3],
}

pub const S_IFMT: u32 = 0o170_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFCHR: u32 = 0o020_000;
pub const S_IFREG: u32 = 0o100_000;

unsafe fn fill(out: *mut stat, ino: u64, mode: u32, nlink: u64, size: u64) -> Result<u64, c_int> {
    if out.is_null() {
        return Err(errno::EFAULT);
    }
    // SAFETY: C contract — `out` is writable; zero first (times, ids, pads).
    unsafe {
        core::ptr::write_bytes(out, 0, 1);
        (*out).st_ino = ino;
        (*out).st_mode = mode;
        (*out).st_nlink = nlink;
        (*out).st_size = size as i64;
        (*out).st_blksize = 4096;
        (*out).st_blocks = size.div_ceil(512) as i64;
    }
    Ok(0)
}

unsafe fn fill_from(out: *mut stat, s: Stat) -> Result<u64, c_int> {
    let mode = if s.kind == vfs::KIND_DIR { S_IFDIR | 0o755 } else { S_IFREG | 0o644 };
    // SAFETY: forwarded.
    unsafe { fill(out, s.ino, mode, s.nlink, s.size) }
}

#[no_mangle]
pub unsafe extern "C" fn stat(path: *const c_char, out: *mut stat) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }.and_then(|p| {
        call(vfs::OP_STAT, Request::default(), p, &[])?;
        // SAFETY: forwarded.
        unsafe { fill_from(out, read_back()) }
    });
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn fstat(fd: c_int, out: *mut stat) -> c_int {
    let _guard = FsGuard::new();
    if (0..FIRST_FILE_FD as c_int).contains(&fd) {
        // SAFETY: forwarded C contract.
        return ret(unsafe { fill(out, 0, S_IFCHR | 0o620, 1, 0) });
    }
    let r = desc(fd).and_then(|d| {
        call(vfs::OP_FSTAT, Request { fd: d.sfd, ..Request::default() }, &[], &[])?;
        // SAFETY: forwarded.
        unsafe { fill_from(out, read_back()) }
    });
    ret(r)
}

/// No symbolic links exist, so `lstat` is `stat`.
#[no_mangle]
pub unsafe extern "C" fn lstat(path: *const c_char, out: *mut stat) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { stat(path, out) }
}

/// Existence check only: there are no permission bits to test yet.
#[no_mangle]
pub unsafe extern "C" fn access(path: *const c_char, _mode: c_int) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }.and_then(|p| call(vfs::OP_STAT, Request::default(), p, &[]).map(|_| 0));
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn mkdir(path: *const c_char, _mode: u32) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }.and_then(|p| call(vfs::OP_MKDIR, Request::default(), p, &[]));
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }.and_then(|p| call(vfs::OP_UNLINK, Request::default(), p, &[]));
    ret(r)
}

#[no_mangle]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    let _guard = FsGuard::new();
    // SAFETY: forwarded C contract.
    let r = unsafe { path_of(path) }
        .and_then(|p| call(vfs::OP_UNLINK, Request { flags: vfs::UNLINK_DIR, ..Request::default() }, p, &[]));
    ret(r)
}

/// ISO C `remove`: a file like `unlink`, an empty directory like `rmdir`.
#[no_mangle]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe {
        if unlink(path) == 0 {
            return 0;
        }
        if *crate::errno::__errno_location() == errno::EISDIR {
            return rmdir(path);
        }
    }
    -1
}

/// There is no per-process working directory yet: it is always "/", and
/// relative paths resolve from there.
#[no_mangle]
pub unsafe extern "C" fn getcwd(buf: *mut c_char, size: size_t) -> *mut c_char {
    if buf.is_null() || size < 2 {
        errno::set(if buf.is_null() { errno::EINVAL } else { errno::ERANGE });
        return core::ptr::null_mut();
    }
    // SAFETY: C contract — `buf` holds `size >= 2` bytes.
    unsafe {
        *buf = b'/' as c_char;
        *buf.add(1) = 0;
    }
    buf
}

// ------------------------------------------------------------------ dirent.h

/// `struct dirent` with the x86_64 Linux/glibc layout.
#[repr(C)]
pub struct dirent {
    pub d_ino: u64,
    pub d_off: i64,
    pub d_reclen: u16,
    pub d_type: u8,
    pub d_name: [c_char; 256],
}

pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;

/// Opaque to C.
#[repr(C)]
pub struct DIR {
    fd: c_int,
    index: u64,
    ent: dirent,
}

#[no_mangle]
pub unsafe extern "C" fn opendir(path: *const c_char) -> *mut DIR {
    // SAFETY: forwarded C contract.
    let fd = unsafe { open(path, (flags::O_RDONLY | flags::O_DIRECTORY) as c_int) };
    if fd < 0 {
        return core::ptr::null_mut();
    }
    let d = crate::malloc::malloc(core::mem::size_of::<DIR>()).cast::<DIR>();
    if d.is_null() {
        close(fd);
        return d;
    }
    // SAFETY: freshly allocated, properly sized.
    unsafe {
        core::ptr::write_bytes(d, 0, 1);
        (*d).fd = fd;
    }
    d
}

#[no_mangle]
pub unsafe extern "C" fn readdir(dir: *mut DIR) -> *mut dirent {
    let _guard = FsGuard::new();
    if dir.is_null() {
        errno::set(errno::EBADF);
        return core::ptr::null_mut();
    }
    // SAFETY: C contract — `dir` came from opendir.
    let dir = unsafe { &mut *dir };
    let r = desc(dir.fd).and_then(|d| {
        call(vfs::OP_READDIR, Request { fd: d.sfd, offset: dir.index, ..Request::default() }, &[], &[])
    });
    match r {
        Ok(0) => core::ptr::null_mut(), // end: errno untouched, as POSIX asks
        Ok(_) => {
            let e: DirEntry = read_back();
            let n = (e.name_len as usize).min(255);
            // SAFETY: the name follows the header in the frame.
            let name = unsafe { core::slice::from_raw_parts(data_area().add(core::mem::size_of::<DirEntry>()), n) };
            dir.index += 1;
            dir.ent.d_ino = e.ino;
            dir.ent.d_off = dir.index as i64;
            dir.ent.d_reclen = core::mem::size_of::<dirent>() as u16;
            dir.ent.d_type = if e.kind == vfs::KIND_DIR { DT_DIR } else { DT_REG };
            for (dst, &b) in dir.ent.d_name.iter_mut().zip(name) {
                *dst = b as c_char;
            }
            dir.ent.d_name[n] = 0;
            &raw mut dir.ent
        }
        Err(e) => {
            errno::set(e);
            core::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn rewinddir(dir: *mut DIR) {
    if !dir.is_null() {
        // SAFETY: C contract — `dir` came from opendir.
        unsafe { (*dir).index = 0 };
    }
}

#[no_mangle]
pub unsafe extern "C" fn closedir(dir: *mut DIR) -> c_int {
    if dir.is_null() {
        errno::set(errno::EBADF);
        return -1;
    }
    // SAFETY: C contract — `dir` came from opendir.
    unsafe {
        let r = close((*dir).fd);
        crate::malloc::free(dir.cast());
        r
    }
}

/// `long` view for stdio's ftell (fits: files are capped far below 2^63).
pub(crate) fn tell(fd: c_int) -> c_long {
    lseek(fd, 0, SEEK_CUR)
}
