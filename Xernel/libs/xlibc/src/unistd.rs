//! `unistd.h` — the POSIX primitives that map onto today's Xernel syscalls.
//!
//! File descriptors are not a kernel concept on Xernel. Until a file service
//! hands out real descriptors, xlibc knows exactly three: 0 (keyboard), 1 and
//! 2 (serial console). Anything else is `EBADF` — decided here, honestly,
//! rather than passed to a kernel that would refuse it without a reason.

use crate::errno;
use crate::types::{c_int, c_void, intptr_t, pid_t, size_t, ssize_t};

#[no_mangle]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: size_t) -> ssize_t {
    if fd != 1 && fd != 2 {
        errno::set(errno::EBADF);
        return -1;
    }
    if n == 0 {
        return 0;
    }
    if buf.is_null() {
        errno::set(errno::EFAULT);
        return -1;
    }
    // SAFETY: C contract — `buf` is readable for `n` bytes. The kernel checks
    // the range against our page tables anyway.
    let bytes = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), n) };
    match xstd::io::write(fd as u64, bytes) {
        Ok(w) => w as ssize_t,
        Err(_) => {
            errno::set(errno::EIO);
            -1
        }
    }
}

/// Blocks until at least one key is available (keyboard input only).
#[no_mangle]
pub unsafe extern "C" fn read(fd: c_int, buf: *mut c_void, n: size_t) -> ssize_t {
    if fd != 0 {
        errno::set(errno::EBADF);
        return -1;
    }
    if n == 0 {
        return 0;
    }
    if buf.is_null() {
        errno::set(errno::EFAULT);
        return -1;
    }
    // SAFETY: C contract — `buf` is writable for `n` bytes.
    let bytes = unsafe { core::slice::from_raw_parts_mut(buf.cast::<u8>(), n) };
    match xstd::io::read(bytes) {
        Ok(r) => r as ssize_t,
        Err(_) => {
            errno::set(errno::EIO);
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn _exit(status: c_int) -> ! {
    crate::stdlib::_Exit(status)
}

#[no_mangle]
pub extern "C" fn getpid() -> pid_t {
    xstd::process::getpid() as pid_t
}

/// Returns the old break, or `(void *)-1` with `errno = ENOMEM`.
#[no_mangle]
pub extern "C" fn sbrk(delta: intptr_t) -> *mut c_void {
    match xstd::mem::sbrk(delta as i64) {
        Ok(old) => old as *mut c_void,
        Err(_) => {
            errno::set(errno::ENOMEM);
            usize::MAX as *mut c_void
        }
    }
}

#[no_mangle]
pub extern "C" fn sched_yield() -> c_int {
    xstd::process::yield_now();
    0
}

#[no_mangle]
pub extern "C" fn isatty(fd: c_int) -> c_int {
    if (0..=2).contains(&fd) {
        1
    } else {
        errno::set(errno::EBADF);
        0
    }
}
