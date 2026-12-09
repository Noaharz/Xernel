//! `stdlib.h`: process termination, environment, number conversion, sorting.
//! The heap functions live in [`crate::malloc`].

use crate::errno;
use crate::types::{c_char, c_int, c_long, c_longlong, c_ulong, c_ulonglong, c_void, size_t};
use crate::Global;

/// Exit status of `abort()` and of an internal xlibc failure: 128 + SIGABRT,
/// the convention shells use for "killed by abort".
pub const ABORT_STATUS: u64 = 134;

/// ISO C guarantees at least 32 `atexit` registrations.
const ATEXIT_MAX: usize = 32;

struct AtExit {
    fns: [Option<extern "C" fn()>; ATEXIT_MAX],
    count: usize,
}

static ATEXIT: Global<AtExit> = Global::new(AtExit { fns: [None; ATEXIT_MAX], count: 0 });

#[no_mangle]
pub extern "C" fn atexit(f: extern "C" fn()) -> c_int {
    // SAFETY: single-threaded process.
    let a = unsafe { &mut *ATEXIT.get() };
    if a.count == ATEXIT_MAX {
        return -1;
    }
    a.fns[a.count] = Some(f);
    a.count += 1;
    0
}

/// Run `atexit` handlers (last registered first), then terminate.
///
/// Only the low 8 bits of `status` reach the parent, as in POSIX. That also
/// keeps every regular exit below the kernel's `EXIT_FAULT` (256), so a parent's
/// `WAIT_PID` can always tell "crashed" from "exited".
#[no_mangle]
pub extern "C" fn exit(status: c_int) -> ! {
    loop {
        // SAFETY: single-threaded; the borrow ends before the handler runs, so
        // a handler may itself call atexit() without aliasing.
        let next = unsafe {
            let a = &mut *ATEXIT.get();
            if a.count == 0 {
                None
            } else {
                a.count -= 1;
                a.fns[a.count]
            }
        };
        match next {
            Some(f) => f(),
            None => break,
        }
    }
    // stdio is unbuffered, so there is nothing left to flush.
    _Exit(status)
}

/// Terminate immediately: no `atexit` handlers.
#[no_mangle]
pub extern "C" fn _Exit(status: c_int) -> ! {
    // Our sockets at the network server end with us.
    crate::net::close_all_at_exit();
    xstd::process::exit(u64::from(status as u8))
}

#[no_mangle]
pub extern "C" fn abort() -> ! {
    let _ = xstd::io::write(xstd::io::STDERR, b"abort()\n");
    xstd::process::exit(ABORT_STATUS)
}

/// Look `name` up in the environment block the parent passed via `SPAWN_ENV`.
/// The returned pointer aims straight into that block (it is NUL-terminated
/// there), so it stays valid for the life of the process.
#[no_mangle]
pub unsafe extern "C" fn getenv(name: *const c_char) -> *mut c_char {
    // SAFETY: C contract — `name` is NUL-terminated.
    let key = unsafe { core::slice::from_raw_parts(name.cast::<u8>(), crate::types::cstr_len(name)) };
    if key.is_empty() || key.contains(&b'=') {
        return core::ptr::null_mut();
    }
    xstd::env::get(key).map_or(core::ptr::null_mut(), |v| v.as_ptr().cast::<c_char>().cast_mut())
}

#[no_mangle]
pub extern "C" fn abs(x: c_int) -> c_int {
    x.wrapping_abs()
}

#[no_mangle]
pub extern "C" fn labs(x: c_long) -> c_long {
    x.wrapping_abs()
}

#[no_mangle]
pub extern "C" fn llabs(x: c_longlong) -> c_longlong {
    x.wrapping_abs()
}

/// Shared core of the `strto*` family: parses an optional sign, base prefix
/// and digits, returning (negative, magnitude, overflowed, end pointer).
unsafe fn parse(s: *const c_char, base: c_int) -> Option<(bool, u64, bool, *const c_char)> {
    if base != 0 && !(2..=36).contains(&base) {
        return None;
    }
    // SAFETY: C contract — `s` is NUL-terminated; every read stops there.
    unsafe {
        let at = |p: *const c_char| *p as u8;
        let mut p = s;
        while crate::ctype::isspace(c_int::from(at(p))) != 0 {
            p = p.add(1);
        }
        let mut neg = false;
        if at(p) == b'+' || at(p) == b'-' {
            neg = at(p) == b'-';
            p = p.add(1);
        }
        let mut base = base as u32;
        let hex_prefix = at(p) == b'0' && (at(p.add(1)) | 0x20) == b'x' && at(p.add(2)).is_ascii_hexdigit();
        if (base == 0 || base == 16) && hex_prefix {
            p = p.add(2);
            base = 16;
        } else if base == 0 {
            base = if at(p) == b'0' { 8 } else { 10 };
        }
        let digits_start = p;
        let mut val: u64 = 0;
        let mut over = false;
        while let Some(d) = (at(p) as char).to_digit(base) {
            match val.checked_mul(u64::from(base)).and_then(|v| v.checked_add(u64::from(d))) {
                Some(v) => val = v,
                None => over = true,
            }
            p = p.add(1);
        }
        // No digits at all: ISO C says *endptr = s (the original string).
        let end = if p == digits_start { s } else { p };
        Some((neg, val, over, end))
    }
}

unsafe fn store_end(endptr: *mut *mut c_char, end: *const c_char) {
    if !endptr.is_null() {
        // SAFETY: C contract — a non-null endptr is writable.
        unsafe { *endptr = end.cast_mut() };
    }
}

unsafe fn strto_signed(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> i64 {
    // SAFETY: forwarded C contract.
    unsafe {
        let Some((neg, mag, over, end)) = parse(s, base) else {
            errno::set(errno::EINVAL);
            store_end(endptr, s);
            return 0;
        };
        store_end(endptr, end);
        let limit = if neg { i64::MIN.unsigned_abs() } else { i64::MAX as u64 };
        if over || mag > limit {
            errno::set(errno::ERANGE);
            return if neg { i64::MIN } else { i64::MAX };
        }
        if neg {
            (mag as i64).wrapping_neg()
        } else {
            mag as i64
        }
    }
}

unsafe fn strto_unsigned(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> u64 {
    // SAFETY: forwarded C contract.
    unsafe {
        let Some((neg, mag, over, end)) = parse(s, base) else {
            errno::set(errno::EINVAL);
            store_end(endptr, s);
            return 0;
        };
        store_end(endptr, end);
        if over {
            errno::set(errno::ERANGE);
            return u64::MAX;
        }
        // ISO C: a leading '-' negates in the unsigned type.
        if neg {
            mag.wrapping_neg()
        } else {
            mag
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn strtol(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> c_long {
    // SAFETY: forwarded C contract.
    unsafe { strto_signed(s, endptr, base) }
}

#[no_mangle]
pub unsafe extern "C" fn strtoll(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> c_longlong {
    // SAFETY: forwarded C contract.
    unsafe { strto_signed(s, endptr, base) }
}

#[no_mangle]
pub unsafe extern "C" fn strtoul(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> c_ulong {
    // SAFETY: forwarded C contract.
    unsafe { strto_unsigned(s, endptr, base) }
}

#[no_mangle]
pub unsafe extern "C" fn strtoull(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> c_ulonglong {
    // SAFETY: forwarded C contract.
    unsafe { strto_unsigned(s, endptr, base) }
}

#[no_mangle]
pub unsafe extern "C" fn atol(s: *const c_char) -> c_long {
    // SAFETY: forwarded C contract.
    unsafe { strto_signed(s, core::ptr::null_mut(), 10) }
}

#[no_mangle]
pub unsafe extern "C" fn atoi(s: *const c_char) -> c_int {
    // SAFETY: forwarded C contract. Out-of-range is undefined in C; truncate.
    unsafe { strto_signed(s, core::ptr::null_mut(), 10) as c_int }
}

type Compare = unsafe extern "C" fn(*const c_void, *const c_void) -> c_int;

unsafe fn swap(a: *mut u8, b: *mut u8, size: usize) {
    for i in 0..size {
        // SAFETY: both elements are `size` bytes inside the caller's array.
        unsafe { core::ptr::swap(a.add(i), b.add(i)) };
    }
}

unsafe fn sift_down(base: *mut u8, mut root: usize, n: usize, size: usize, cmp: Compare) {
    loop {
        let mut child = 2 * root + 1;
        if child >= n {
            return;
        }
        // SAFETY: indices < n stay inside the array.
        unsafe {
            if child + 1 < n && cmp(base.add(child * size).cast(), base.add((child + 1) * size).cast()) < 0 {
                child += 1;
            }
            if cmp(base.add(root * size).cast(), base.add(child * size).cast()) >= 0 {
                return;
            }
            swap(base.add(root * size), base.add(child * size), size);
        }
        root = child;
    }
}

/// Heapsort: O(n log n) worst case, in place, no allocation. Not stable —
/// ISO C does not ask `qsort` to be.
#[no_mangle]
pub unsafe extern "C" fn qsort(base: *mut c_void, n: size_t, size: size_t, cmp: Compare) {
    if n < 2 || size == 0 {
        return;
    }
    let b = base.cast::<u8>();
    // SAFETY: C contract — `base` holds `n` elements of `size` bytes.
    unsafe {
        for i in (0..n / 2).rev() {
            sift_down(b, i, n, size, cmp);
        }
        for end in (1..n).rev() {
            swap(b, b.add(end * size), size);
            sift_down(b, 0, end, size, cmp);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn bsearch(
    key: *const c_void,
    base: *const c_void,
    n: size_t,
    size: size_t,
    cmp: Compare,
) -> *mut c_void {
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: C contract — sorted array of `n` elements.
        let elem = unsafe { base.cast::<u8>().add(mid * size) };
        match unsafe { cmp(key, elem.cast()) } {
            0 => return elem.cast_mut().cast(),
            c if c < 0 => hi = mid,
            _ => lo = mid + 1,
        }
    }
    core::ptr::null_mut()
}
