//! `unistd.h` — the POSIX primitives that map onto today's Xernel syscalls.
//!
//! File descriptors are not a kernel concept on Xernel. 0 (keyboard), 1 and 2
//! (serial console) are built in; 3 and up are files opened through the file
//! service (`crate::fs`). Anything else is `EBADF`.

use crate::errno;
use crate::types::{c_int, c_void, intptr_t, pid_t, size_t, ssize_t};

#[no_mangle]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: size_t) -> ssize_t {
    if crate::fs::is_file(fd) {
        return crate::fs::write(fd, buf, n);
    }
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
    if crate::fs::is_file(fd) {
        return crate::fs::read(fd, buf, n);
    }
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

/// Index of the CPU the caller runs on right now (a snapshot: the thread may
/// move at any moment).
#[no_mangle]
pub extern "C" fn sched_getcpu() -> c_int {
    match xstd::sysinfo::get(xabi::nr::info::CURRENT_CPU) {
        Ok(c) => c as c_int,
        Err(_) => {
            errno::set(errno::ENOSYS);
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn isatty(fd: c_int) -> c_int {
    if (0..=2).contains(&fd) {
        1
    } else {
        errno::set(if crate::fs::is_file(fd) { errno::EINVAL } else { errno::EBADF });
        0
    }
}
