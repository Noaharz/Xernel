//! `malloc` / `free` / `calloc` / `realloc` over `SBRK`.
//!
//! A first-fit allocator with an **address-ordered free list** and boundary
//! coalescing on `free`. Every block carries a 16-byte header; payloads are
//! 16-byte aligned (what C's `max_align_t` asks for on x86_64).
//!
//! An allocated block's header holds [`USED`] instead of a free-list link, so
//! `free` of a pointer that is not a live allocation (double free, a stack
//! address, an interior pointer) is caught and aborts instead of silently
//! corrupting the heap. That check is cheap and heuristic, not a guarantee.
//!
//! Memory is never returned to the kernel (Xernel has no shrinking `SBRK`
//! path that unmaps yet); freed blocks are reused.

use crate::errno;
use crate::types::{c_void, size_t};
use crate::Global;

const ALIGN: usize = 16;
const HDR: usize = core::mem::size_of::<Header>();
/// Grow the heap in at least this many bytes, so small mallocs do not each
/// cost a syscall.
const GROW_MIN: usize = 64 * 1024;
/// Marks an allocated block. Non-canonical on x86_64, so it can never be a
/// real free-list link.
const USED: usize = 0xA110_C8ED_A110_C8ED;

#[repr(C, align(16))]
struct Header {
    /// Payload bytes following the header (multiple of `ALIGN`).
    size: usize,
    /// Next free block by address, or [`USED`] while allocated.
    next: usize,
}

static FREE: Global<usize> = Global::new(0);

const fn round_up(n: usize) -> Option<usize> {
    match n.checked_add(ALIGN - 1) {
        Some(v) => Some(v & !(ALIGN - 1)),
        None => None,
    }
}

/// Take fresh memory from the kernel and put it on the free list.
unsafe fn grow(min_payload: usize) -> bool {
    let Some(want) = min_payload.checked_add(HDR + ALIGN) else {
        return false;
    };
    let want = want.max(GROW_MIN);
    let Ok(delta) = i64::try_from(want) else {
        return false;
    };
    let Ok(old) = xstd::mem::sbrk(delta) else {
        return false;
    };
    // Someone may have called sbrk() with an odd amount; realign.
    let start = (old as usize + ALIGN - 1) & !(ALIGN - 1);
    let end = old as usize + want;
    let h = start as *mut Header;
    // SAFETY: [start, end) was just handed to us by SBRK and is mapped.
    unsafe {
        (*h).size = (end - start - HDR) & !(ALIGN - 1);
        (*h).next = USED;
        insert_free(h);
    }
    true
}

/// Insert `h` into the address-ordered free list, merging with its physical
/// neighbours where they touch.
unsafe fn insert_free(h: *mut Header) {
    // SAFETY: all list nodes and `h` are valid headers inside our heap.
    unsafe {
        let head = FREE.get();
        let mut prev: *mut Header = core::ptr::null_mut();
        let mut cur = *head as *mut Header;
        while !cur.is_null() && (cur as usize) < (h as usize) {
            prev = cur;
            cur = (*cur).next as *mut Header;
        }
        (*h).next = cur as usize;
        if prev.is_null() {
            *head = h as usize;
        } else {
            (*prev).next = h as usize;
        }
        // Merge with the following block.
        if !cur.is_null() && h as usize + HDR + (*h).size == cur as usize {
            (*h).size += HDR + (*cur).size;
            (*h).next = (*cur).next;
        }
        // Merge into the preceding block.
        if !prev.is_null() && prev as usize + HDR + (*prev).size == h as usize {
            (*prev).size += HDR + (*h).size;
            (*prev).next = (*h).next;
        }
    }
}

unsafe fn take_fit(size: usize) -> *mut Header {
    // SAFETY: walks only valid free-list nodes.
    unsafe {
        let head = FREE.get();
        let mut prev: *mut Header = core::ptr::null_mut();
        let mut cur = *head as *mut Header;
        while !cur.is_null() {
            if (*cur).size >= size {
                let rest = (*cur).size - size;
                let next = if rest >= HDR + ALIGN {
                    // Split: the tail stays free.
                    let tail = (cur as usize + HDR + size) as *mut Header;
                    (*tail).size = rest - HDR;
                    (*tail).next = (*cur).next;
                    (*cur).size = size;
                    tail as usize
                } else {
                    (*cur).next
                };
                if prev.is_null() {
                    *head = next;
                } else {
                    (*prev).next = next;
                }
                (*cur).next = USED;
                return cur;
            }
            prev = cur;
            cur = (*cur).next as *mut Header;
        }
        core::ptr::null_mut()
    }
}

#[no_mangle]
pub extern "C" fn malloc(n: size_t) -> *mut c_void {
    let Some(size) = round_up(n.max(1)) else {
        errno::set(errno::ENOMEM);
        return core::ptr::null_mut();
    };
    // SAFETY: allocator state is process-global and single-threaded.
    unsafe {
        let mut h = take_fit(size);
        if h.is_null() {
            if !grow(size) {
                errno::set(errno::ENOMEM);
                return core::ptr::null_mut();
            }
            h = take_fit(size);
            if h.is_null() {
                errno::set(errno::ENOMEM);
                return core::ptr::null_mut();
            }
        }
        h.cast::<u8>().add(HDR).cast()
    }
}

/// Header of a live allocation, or abort if `p` is not one.
unsafe fn header_of(p: *mut c_void, who: &[u8]) -> *mut Header {
    let h = (p as usize).wrapping_sub(HDR) as *mut Header;
    // SAFETY: if `p` came from malloc, `h` is its header. If it did not, the
    // read may still land on mapped memory; the magic makes misuse visible.
    if p as usize % ALIGN != 0 || unsafe { (*h).next } != USED {
        let _ = xstd::io::write(xstd::io::STDERR, who);
        let _ = xstd::io::write(
            xstd::io::STDERR,
            b": Zeiger ist keine lebende Allokation (doppelt freigegeben?)\n",
        );
        xstd::process::exit(crate::stdlib::ABORT_STATUS);
    }
    h
}

#[no_mangle]
pub unsafe extern "C" fn free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: header_of aborts on anything that is not a live block.
    unsafe { insert_free(header_of(p, b"free()")) };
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
    // SAFETY: header_of aborts on anything that is not a live block.
    let old = unsafe { (*header_of(p, b"realloc()")).size };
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
