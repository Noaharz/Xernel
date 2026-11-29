//! `malloc` / `free` / `calloc` / `realloc`: the C face of `xstd::heap`
//! (first-fit, coalescing, 16-byte aligned, grown via `SBRK`). xlibc adds the
//! C contract on top: `errno = ENOMEM`, and abort on a bad `free`.

use crate::errno;
use crate::types::{c_void, size_t};
use xstd::heap;

#[no_mangle]
pub extern "C" fn malloc(n: size_t) -> *mut c_void {
    let p = heap::alloc(n);
    if p.is_null() {
        errno::set(errno::ENOMEM);
    }
    p.cast()
}

fn bad_pointer(who: &[u8]) -> ! {
    let _ = xstd::io::write(xstd::io::STDERR, who);
    let _ = xstd::io::write(
        xstd::io::STDERR,
        b": Zeiger ist keine lebende Allokation (doppelt freigegeben?)\n",
    );
    xstd::process::exit(crate::stdlib::ABORT_STATUS)
}

#[no_mangle]
pub unsafe extern "C" fn free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: C contract; misuse is detected and aborts.
    if unsafe { heap::free(p.cast()) }.is_err() {
        bad_pointer(b"free()");
    }
}

#[no_mangle]
pub extern "C" fn calloc(count: size_t, size: size_t) -> *mut c_void {
    let Some(total) = count.checked_mul(size) else {
        errno::set(errno::ENOMEM);
        return core::ptr::null_mut();
    };
    let p = malloc(total);
    if !p.is_null() {
        // Recycled blocks hold old data; only fresh SBRK pages are zero.
        // SAFETY: malloc returned at least `total` writable bytes.
        unsafe { core::ptr::write_bytes(p.cast::<u8>(), 0, total) };
    }
    p
}

#[no_mangle]
pub unsafe extern "C" fn realloc(p: *mut c_void, n: size_t) -> *mut c_void {
    if p.is_null() {
        return malloc(n);
    }
    // SAFETY: C contract; misuse is detected and aborts.
    let Some(old) = (unsafe { heap::usable_size(p.cast()) }) else {
        bad_pointer(b"realloc()");
    };
    if n <= old {
        return p;
    }
    let q = malloc(n);
    if q.is_null() {
        return q; // the old block stays valid, as ISO C requires
    }
    // SAFETY: both blocks are live and at least `old` bytes long.
    unsafe {
        core::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), old);
        free(p);
    }
    q
}
