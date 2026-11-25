//! `errno`. POSIX fixes the names, not the numbers; these are the values
//! `include/errno.h` publishes, and the only ones xlibc ever sets.
//!
//! The kernel returns `u64::MAX` without a reason, so xlibc sets a precise
//! errno only where *it* knows the reason (bad fd, bad base, overflow, out of
//! memory) and `EIO` when the kernel itself refused.

use crate::types::c_int;
use crate::Global;

pub const EPERM: c_int = 1;
pub const ENOENT: c_int = 2;
pub const EIO: c_int = 5;
pub const EBADF: c_int = 9;
pub const ENOMEM: c_int = 12;
pub const EFAULT: c_int = 14;
pub const EINVAL: c_int = 22;
pub const ERANGE: c_int = 34;
pub const ENOSYS: c_int = 38;

static ERRNO: Global<c_int> = Global::new(0);

/// The C `errno` lvalue: `include/errno.h` defines `errno` as
/// `(*__errno_location())`.
#[no_mangle]
pub extern "C" fn __errno_location() -> *mut c_int {
    ERRNO.get()
}

pub(crate) fn set(e: c_int) {
    // SAFETY: single-threaded process; the cell is always valid.
    unsafe { *ERRNO.get() = e };
}

pub(crate) fn message(e: c_int) -> &'static [u8] {
    match e {
        0 => b"Success\0",
        EPERM => b"Operation not permitted\0",
        ENOENT => b"No such file or directory\0",
        EIO => b"I/O error\0",
        EBADF => b"Bad file descriptor\0",
        ENOMEM => b"Out of memory\0",
        EFAULT => b"Bad address\0",
        EINVAL => b"Invalid argument\0",
        ERANGE => b"Result out of range\0",
        ENOSYS => b"Function not implemented\0",
        _ => b"Unknown error\0",
    }
}
