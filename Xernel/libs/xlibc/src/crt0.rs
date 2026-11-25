//! Program entry for C: the kernel jumps to `_start` (ELF entry), which builds
//! `argc/argv/envp`, calls `main` and passes its result to `exit`.
//!
//! Xernel has no argument vector yet — `SPAWN` transports only an environment
//! block. So every program sees `argc == 1` and `argv[0] == ""` (POSIX allows an
//! empty program name). `envp` and `environ` point at real `KEY=VALUE` strings
//! from that block.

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

/// Build the `envp` array on the heap. The strings themselves stay where the
/// kernel put them (already NUL-terminated); only the pointer array is new.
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

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let envp = build_envp();
    // SAFETY: single-threaded; nothing reads `environ` before this point.
    unsafe { *environ.get() = envp };
    // SAFETY: `main` is the C program's entry, with the standard signature.
    let status = unsafe { main(1, ARGV.get().cast(), envp) };
    crate::stdlib::exit(status)
}
