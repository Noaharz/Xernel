//! Program entry for C: the kernel jumps to `_start` (ELF entry), which builds
//! `argc/argv/envp`, calls `main` and passes its result to `exit`.
//!
//! Since 0.44 the startup block carries an argument section after the
//! environment (`xstd::env::args`); `argv` points at those strings. A parent
//! that sends none (old callers, `xernel_spawn`) gives `argc == 1` and
//! `argv[0] == ""` (POSIX allows an empty program name). `envp` and `environ`
//! point at the real `KEY=VALUE` strings.
//!
//! The strings are NUL-terminated where the kernel put them, so only the
//! pointer arrays are new.

use crate::malloc::malloc;
use crate::types::{c_char, c_int};
use crate::Global;

extern "C" {
    fn main(argc: c_int, argv: *mut *mut c_char, envp: *mut *mut c_char) -> c_int;
}

/// POSIX `environ`. Null-terminated array of `KEY=VALUE` strings.
#[no_mangle]
pub static environ: Global<*mut *mut c_char> = Global::new(core::ptr::null_mut());

static ARGV: Global<[*mut c_char; 2]> = Global::new([c"".as_ptr().cast_mut(), core::ptr::null_mut()]);
static EMPTY_ENV: Global<[*mut c_char; 1]> = Global::new([core::ptr::null_mut()]);

/// Build the `envp` array on the heap.
fn build_envp() -> *mut *mut c_char {
    let count = xstd::env::vars().count();
    if count == 0 {
        return EMPTY_ENV.get().cast();
    }
    let arr = malloc((count + 1) * core::mem::size_of::<*mut c_char>()).cast::<*mut c_char>();
    if arr.is_null() {
        return EMPTY_ENV.get().cast();
    }
    for (i, kv) in xstd::env::vars().enumerate() {
        // SAFETY: `arr` holds count + 1 slots; i < count.
        unsafe { *arr.add(i) = kv.as_ptr().cast::<c_char>().cast_mut() };
    }
    // SAFETY: the last slot.
    unsafe { *arr.add(count) = core::ptr::null_mut() };
    arr
}

/// Build `argv` on the heap from the argument section; `(argc, argv)`.
fn build_argv() -> (c_int, *mut *mut c_char) {
    let fallback = (1, ARGV.get().cast());
    let Some(args) = xstd::env::args() else {
        return fallback;
    };
    let count = args.count();
    if count == 0 {
        return fallback;
    }
    let arr = malloc((count + 1) * core::mem::size_of::<*mut c_char>()).cast::<*mut c_char>();
    if arr.is_null() {
        return fallback;
    }
    for (i, a) in xstd::env::args().into_iter().flatten().enumerate() {
        // SAFETY: `arr` holds count + 1 slots; i < count. Each argument is
        // followed by its NUL in the block.
        unsafe { *arr.add(i) = a.as_ptr().cast::<c_char>().cast_mut() };
    }
    // SAFETY: the last slot.
    unsafe { *arr.add(count) = core::ptr::null_mut() };
    (count as c_int, arr)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let envp = build_envp();
    // SAFETY: single-threaded; nothing reads `environ` before this point.
    unsafe { *environ.get() = envp };
    let (argc, argv) = build_argv();
    // SAFETY: `main` is the C program's entry, with the standard signature.
    let status = unsafe { main(argc, argv, envp) };
    crate::stdlib::exit(status)
}
