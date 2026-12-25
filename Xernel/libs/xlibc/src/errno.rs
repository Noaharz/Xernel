//! `errno`. POSIX fixes the names, not the numbers. The numbers live once, in
//! `xstd::vfs::err` — servers return them negated, xlibc publishes them in
//! `include/errno.h` — so a server's error and the C program's `errno` can
//! never disagree.
//!
//! The kernel returns `u64::MAX` without a reason, so xlibc sets a precise
//! errno only where *it* or a server knows the reason, and `EIO` when the
//! kernel itself refused.

use crate::types::c_int;
use crate::Global;
use xstd::vfs::err;

macro_rules! errnos {
    ($($name:ident = $msg:literal),* $(,)?) => {
        $(pub const $name: c_int = err::$name as c_int;)*

        pub(crate) fn message(e: c_int) -> &'static [u8] {
            match e {
                0 => b"Success\0",
                $($name => concat!($msg, "\0").as_bytes(),)*
                _ => b"Unknown error\0",
            }
        }
    };
}

errnos! {
    EPERM = "Operation not permitted",
    ENOENT = "No such file or directory",
    EIO = "I/O error",
    EBADF = "Bad file descriptor",
    EAGAIN = "Resource temporarily unavailable",
    ENOMEM = "Out of memory",
    EACCES = "Permission denied",
    EFAULT = "Bad address",
    EBUSY = "Device or resource busy",
    EEXIST = "File exists",
    ENOTDIR = "Not a directory",
    EISDIR = "Is a directory",
    EINVAL = "Invalid argument",
    EMFILE = "Too many open files",
    EFBIG = "File too large",
    ENOSPC = "No space left on device",
    ESPIPE = "Illegal seek",
    EPIPE = "Broken pipe",
    ERANGE = "Result out of range",
    ENAMETOOLONG = "File name too long",
    ENOSYS = "Function not implemented",
    ENOTEMPTY = "Directory not empty",
    EDEADLK = "Resource deadlock avoided",
    ETIMEDOUT = "Connection timed out",
    ENOTSOCK = "Socket operation on non-socket",
    EDESTADDRREQ = "Destination address required",
    EMSGSIZE = "Message too long",
    ENOPROTOOPT = "Protocol not available",
    EPROTONOSUPPORT = "Protocol not supported",
    EOPNOTSUPP = "Operation not supported",
    EAFNOSUPPORT = "Address family not supported by protocol",
    EADDRINUSE = "Address already in use",
    EADDRNOTAVAIL = "Cannot assign requested address",
    ENETUNREACH = "Network is unreachable",
    ECONNRESET = "Connection reset by peer",
    EISCONN = "Transport endpoint is already connected",
    ENOTCONN = "Transport endpoint is not connected",
    ECONNREFUSED = "Connection refused",
    EHOSTUNREACH = "No route to host",
}

static ERRNO: Global<c_int> = Global::new(0);

/// The process-wide errno used until the first thread exists.
pub(crate) fn global_errno() -> *mut c_int {
    ERRNO.get()
}

/// The C `errno` lvalue: `include/errno.h` defines `errno` as
/// `(*__errno_location())`. Per thread once threads exist (it lives in the
/// thread control block), one global before that.
#[no_mangle]
pub extern "C" fn __errno_location() -> *mut c_int {
    match crate::pthread::tcb() {
        // SAFETY: the TCB of the calling thread lives as long as the thread.
        Some(t) => unsafe { &raw mut (*t).errno },
        None => ERRNO.get(),
    }
}

pub(crate) fn set(e: c_int) {
    // SAFETY: the location is valid for the calling thread.
    unsafe { *__errno_location() = e };
}
