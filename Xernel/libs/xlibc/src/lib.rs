#![no_std]
// `printf` and friends need C variadics; Xernel builds on a pinned nightly.
#![feature(c_variadic)]
// This crate *implements* strlen, strcmp, … — LLVM must not "optimise" a loop
// in here back into a call to the very function it is compiling.
#![no_builtins]

//! Xernel POSIX compatibility layer.
//!
//! Implements a *subset* of POSIX/ISO C on top of the native Xernel API
//! (`xstd`) so that C programs — and later ports of `coreutils`, shells,
//! editors — can be built for Xernel.
//!
//! **Explicitly not Linux:** there is no `glibc` heritage and no Linux-syscall
//! emulation. Every function here is written against Xernel's own syscalls.
//!
//! Built as a static library. A C program is compiled freestanding against
//! `include/` and linked with `libxlibc.a`; the `_start` in [`crt0`] sets up
//! `argc/argv/envp` and calls `main`.
//!
//! What exists today (see `docs/book/src/xlibc.md` for the full list):
//! `string.h`, `ctype.h`, `stdlib.h` (heap, conversions, `qsort`, `getenv`,
//! `atexit`), `stdio.h` (console streams + the integer/string `printf` family),
//! `unistd.h` (`read`/`write`/`sbrk`/`getpid`/`_exit`), `errno.h`.
//!
//! Single-threaded by design: Xernel processes have exactly one thread, so the
//! heap and `errno` are plain per-process globals.

mod crt0;
pub mod ctype;
pub mod errno;
#[allow(non_camel_case_types)] // C names: stat, dirent, DIR
pub mod fs;
pub mod malloc;
#[allow(non_camel_case_types)] // C names: sockaddr_in, socklen_t
pub mod net;
#[allow(non_camel_case_types)] // C names: pthread_t, pthread_mutex_t, …
pub mod pthread;
pub mod stdio;
pub mod stdlib;
pub mod string;
#[allow(non_camel_case_types)] // C names
pub mod time;
#[allow(non_camel_case_types)] // C spells them this way; the names are the ABI
pub mod types;
pub mod unistd;
#[allow(non_camel_case_types)] // C names: xernel_slot_t, xernel_fault
pub mod xernel;

/// A bug inside xlibc itself (e.g. an out-of-bounds index). C code cannot
/// panic; there is nothing to unwind into, so report and terminate.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let _ = xstd::io::write(xstd::io::STDERR, b"xlibc: interner Fehler (panic)\n");
    xstd::process::exit(stdlib::ABORT_STATUS)
}

/// Process-global state cell. Sound only because a Xernel process has a single
/// thread — the same assumption every `static` in this crate makes.
#[repr(transparent)]
pub struct Global<T>(core::cell::UnsafeCell<T>);

// SAFETY: one thread per process (see crate docs); no concurrent access exists.
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub(crate) const fn new(v: T) -> Self {
        Self(core::cell::UnsafeCell::new(v))
    }

    pub(crate) const fn get(&self) -> *mut T {
        self.0.get()
    }
}
