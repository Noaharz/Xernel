#![no_std]

//! Xernel user-space standard crate.
//!
//! Safe, typed wrappers over the raw syscall stubs in `xabi`. This is the
//! **native** Xernel API; `xlibc` builds the POSIX/C surface on top of it, so
//! there is exactly one place where a syscall number meets its arguments.
//!
//! Every fallible call returns `Result<T, Error>`. The kernel reports failure
//! only as `u64::MAX` with no reason code, so [`Error`] is honest about that:
//! it says *that* the kernel refused, not *why*. When the ABI grows reason
//! codes, `Error` grows with it.

use xabi::nr;
use xabi::syscall::raw::syscall3;

/// The kernel refused a call (`rax == u64::MAX`). No reason is available yet.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Error;

pub type Result<T> = core::result::Result<T, Error>;

#[inline]
const fn check(ret: u64) -> Result<u64> {
    if ret == nr::ERR {
        Err(Error)
    } else {
        Ok(ret)
    }
}

/// Console I/O. Today fd 1 and 2 both go to the serial console; input comes
/// from the keyboard regardless of fd.
pub mod io {
    use super::{check, nr, syscall3, Result};

    pub const STDOUT: u64 = 1;
    pub const STDERR: u64 = 2;

    /// Write `buf` to console fd `fd`; returns the number of bytes written.
    pub fn write(fd: u64, buf: &[u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, readable slice.
        let r = unsafe { syscall3(nr::WRITE, fd, buf.as_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }

    /// Read keyboard input; blocks until at least one byte is available.
    pub fn read(buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::READ, 0, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }

    /// Like [`read`] but never blocks; `Ok(0)` means nothing was pending.
    pub fn read_nb(buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::READ_NB, 0, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }
}

/// The current process.
pub mod process {
    use super::{nr, syscall3};

    /// Terminate the calling process with `code`. Never returns.
    pub fn exit(code: u64) -> ! {
        // SAFETY: EXIT takes no pointers.
        unsafe { syscall3(nr::EXIT, code, 0, 0) };
        // The kernel never schedules an exited process again.
        loop {
            core::hint::spin_loop();
        }
    }

    pub fn getpid() -> u64 {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::GETPID, 0, 0, 0) }
    }

    /// Give the CPU to the next ready process.
    pub fn yield_now() {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::YIELD, 0, 0, 0) };
    }

    /// Timer ticks since boot (coarse; the LAPIC is not calibrated to Hz yet).
    pub fn ticks() -> u64 {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::GET_TICKS, 0, 0, 0) }
    }
}

/// Heap growth.
pub mod mem {
    use super::{check, nr, syscall3, Result};

    /// Move the program break by `delta` bytes and return the **old** break
    /// (Unix `sbrk` semantics). `sbrk(0)` queries the current break.
    pub fn sbrk(delta: i64) -> Result<u64> {
        // SAFETY: SBRK takes no pointers; the kernel maps new pages lazily.
        check(unsafe { syscall3(nr::SBRK, delta as u64, 0, 0) })
    }
}

/// The environment block a parent passed with `SPAWN_ENV`: a sequence of
/// NUL-terminated `KEY=VALUE` strings, ended by an empty string.
pub mod env {
    use super::{nr, syscall3};

    /// The raw block, or an empty slice if the process got no environment.
    pub fn block() -> &'static [u8] {
        let mut out = [0u64; 2];
        // SAFETY: `out` is a writable 2×u64 buffer, exactly what GETENVP fills.
        let r = unsafe { syscall3(nr::GETENVP, out.as_mut_ptr() as u64, 0, 0) };
        if r != 0 || out[0] == 0 || out[1] == 0 {
            return &[];
        }
        // SAFETY: the kernel copied the block into our heap at `out[0]` and moved
        // the break past it, so it stays mapped and untouched for our lifetime.
        unsafe { core::slice::from_raw_parts(out[0] as *const u8, out[1] as usize) }
    }

    /// Iterate over the `KEY=VALUE` entries (without their NUL).
    pub fn vars() -> impl Iterator<Item = &'static [u8]> {
        block().split(|&b| b == 0).take_while(|s| !s.is_empty())
    }

    /// Value of `key`, if set.
    pub fn get(key: &[u8]) -> Option<&'static [u8]> {
        vars().find_map(|kv| {
            let rest = kv.strip_prefix(key)?;
            rest.strip_prefix(b"=")
        })
    }
}

/// Time.
pub mod time {
    use super::{check, nr, syscall3, Result};

    /// Monotonic nanoseconds since boot (calibrated; never decreases).
    pub fn monotonic_ns() -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CLOCK_NS, 0, 0, 0) })
    }

    /// Granularity of [`monotonic_ns`] in nanoseconds.
    pub fn resolution_ns() -> Result<u64> {
        super::sysinfo::get(nr::info::CLOCK_RES_NS)
    }
}

/// Facts about the machine and the kernel.
pub mod sysinfo {
    use super::{check, nr, syscall3, Result};

    /// Numeric fact; keys in `xabi::nr::info`.
    pub fn get(key: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SYSINFO, key, 0, 0) })
    }

    /// Text fact (keys in `xabi::nr::info_str`) copied into `buf`; returns the
    /// full length, which may exceed `buf.len()` (then the copy is truncated).
    pub fn get_str(key: u64, buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::SYSINFO_STR, key, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }
}
