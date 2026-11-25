//! `string.h`. `memcpy`, `memmove`, `memset` and `memcmp` are **not** defined
//! here: `compiler_builtins` (built with its `mem` feature) already exports
//! them into `libxlibc.a`, and two definitions would collide at link time.

use crate::errno;
use crate::malloc::malloc;
use crate::types::{c_char, c_int, c_void, cstr_len, size_t};

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const c_char) -> size_t {
    // SAFETY: C contract — `s` is NUL-terminated.
    unsafe { cstr_len(s) }
}

#[no_mangle]
pub unsafe extern "C" fn strnlen(s: *const c_char, max: size_t) -> size_t {
    let mut n = 0;
    // SAFETY: reads stop at `max` or the terminator, whichever comes first.
    while n < max && unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strcmp(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: both NUL-terminated; usize::MAX bounds nothing extra.
    unsafe { strncmp(a, b, usize::MAX) }
}

#[no_mangle]
pub unsafe extern "C" fn strncmp(a: *const c_char, b: *const c_char, n: size_t) -> c_int {
    let mut i = 0;
    while i < n {
        // SAFETY: stops at the first terminator of either string.
        let (x, y) = unsafe { (*a.add(i) as u8, *b.add(i) as u8) };
        if x != y || x == 0 {
            return c_int::from(x) - c_int::from(y);
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strcpy(dst: *mut c_char, src: *const c_char) -> *mut c_char {
    let mut i = 0;
    loop {
        // SAFETY: C contract — `dst` has room for `src` and its terminator.
        let c = unsafe { *src.add(i) };
        unsafe { *dst.add(i) = c };
        if c == 0 {
            return dst;
        }
        i += 1;
    }
}

/// ISO C `strncpy`: copies at most `n` bytes and pads with NUL; does **not**
/// terminate `dst` if `src` is `n` bytes or longer.
#[no_mangle]
pub unsafe extern "C" fn strncpy(dst: *mut c_char, src: *const c_char, n: size_t) -> *mut c_char {
    let mut i = 0;
    // SAFETY: `dst` has room for `n` bytes; reads of `src` stop at its NUL.
    unsafe {
        while i < n && *src.add(i) != 0 {
            *dst.add(i) = *src.add(i);
            i += 1;
        }
        while i < n {
            *dst.add(i) = 0;
            i += 1;
        }
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strcat(dst: *mut c_char, src: *const c_char) -> *mut c_char {
    // SAFETY: C contract — `dst` holds a string and has room for `src`.
    unsafe { strcpy(dst.add(cstr_len(dst)), src) };
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strncat(dst: *mut c_char, src: *const c_char, n: size_t) -> *mut c_char {
    // SAFETY: C contract — room for strlen(dst) + min(n, strlen(src)) + 1.
    unsafe {
        let end = dst.add(cstr_len(dst));
        let mut i = 0;
        while i < n && *src.add(i) != 0 {
            *end.add(i) = *src.add(i);
            i += 1;
        }
        *end.add(i) = 0;
    }
    dst
}

/// `strchr(s, 0)` returns a pointer to the terminator, as ISO C requires.
#[no_mangle]
pub unsafe extern "C" fn strchr(s: *const c_char, c: c_int) -> *mut c_char {
    let want = c as u8;
    let mut p = s;
    loop {
        // SAFETY: walks to and including the terminator.
        let cur = unsafe { *p } as u8;
        if cur == want {
            return p.cast_mut();
        }
        if cur == 0 {
            return core::ptr::null_mut();
        }
        p = unsafe { p.add(1) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn strrchr(s: *const c_char, c: c_int) -> *mut c_char {
    let want = c as u8;
    let mut last = core::ptr::null_mut();
    let mut p = s;
    loop {
        // SAFETY: walks to and including the terminator.
        let cur = unsafe { *p } as u8;
        if cur == want {
            last = p.cast_mut();
        }
        if cur == 0 {
            return last;
        }
        p = unsafe { p.add(1) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn strstr(hay: *const c_char, needle: *const c_char) -> *mut c_char {
    // SAFETY: both NUL-terminated; every read stays inside them.
    unsafe {
        let n = cstr_len(needle);
        if n == 0 {
            return hay.cast_mut();
        }
        let mut p = hay;
        while *p != 0 {
            if strncmp(p, needle, n) == 0 {
                return p.cast_mut();
            }
            p = p.add(1);
        }
    }
    core::ptr::null_mut()
}

unsafe fn span(s: *const c_char, set: *const c_char, accept: bool) -> size_t {
    let mut n = 0;
    // SAFETY: both NUL-terminated.
    unsafe {
        while *s.add(n) != 0 {
            let in_set = !strchr(set, c_int::from(*s.add(n) as u8)).is_null();
            if in_set != accept {
                break;
            }
            n += 1;
        }
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strspn(s: *const c_char, accept: *const c_char) -> size_t {
    // SAFETY: forwarded C contract.
    unsafe { span(s, accept, true) }
}

#[no_mangle]
pub unsafe extern "C" fn strcspn(s: *const c_char, reject: *const c_char) -> size_t {
    // SAFETY: forwarded C contract.
    unsafe { span(s, reject, false) }
}

#[no_mangle]
pub unsafe extern "C" fn memchr(s: *const c_void, c: c_int, n: size_t) -> *mut c_void {
    let p = s.cast::<u8>();
    for i in 0..n {
        // SAFETY: C contract — `s` is readable for `n` bytes.
        if unsafe { *p.add(i) } == c as u8 {
            return unsafe { p.add(i) }.cast_mut().cast();
        }
    }
    core::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn strndup(s: *const c_char, n: size_t) -> *mut c_char {
    // SAFETY: `s` is NUL-terminated or readable for `n` bytes.
    unsafe {
        let len = strnlen(s, n);
        let out = malloc(len + 1).cast::<c_char>();
        if out.is_null() {
            return out; // errno = ENOMEM set by malloc
        }
        core::ptr::copy_nonoverlapping(s, out, len);
        *out.add(len) = 0;
        out
    }
}

#[no_mangle]
pub unsafe extern "C" fn strdup(s: *const c_char) -> *mut c_char {
    // SAFETY: forwarded C contract.
    unsafe { strndup(s, usize::MAX) }
}

#[no_mangle]
pub extern "C" fn strerror(e: c_int) -> *mut c_char {
    errno::message(e).as_ptr().cast::<c_char>().cast_mut()
}
