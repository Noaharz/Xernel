//! The process heap: first-fit, address-ordered free list with coalescing,
//! 16-byte alignment, grown via `SBRK`. One implementation for every user
//! program — `xlibc`'s `malloc` and Rust's `GlobalAlloc` ([`Heap`]) both sit on
//! these functions.
//!
//! An allocated block's header holds [`USED`] instead of a free-list link, so
//! freeing something that is not a live allocation is detected (heuristic).
//! Memory is never returned to the kernel. Thread-safe since 0.36: every
//! operation holds [`LOCK`] (a futex mutex — uncontended it costs one atomic).

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

struct Cell(UnsafeCell<usize>);
// SAFETY: only touched while holding LOCK.
unsafe impl Sync for Cell {}

static LOCK: crate::sync::RawMutex = crate::sync::RawMutex::new();

/// Run `f` with the heap lock held.
fn locked<R>(f: impl FnOnce() -> R) -> R {
    LOCK.lock();
    let r = f();
    LOCK.unlock();
    r
}

/// Address of the first free block (0 = empty list).
static FREE: Cell = Cell(UnsafeCell::new(0));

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
    let Ok(old) = crate::mem::sbrk(delta) else {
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
        let head = FREE.0.get();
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
        let head = FREE.0.get();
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


/// Payload alignment every allocation has.
pub const ALIGN_BYTES: usize = ALIGN;

/// Allocate `n` bytes (16-byte aligned). Null when out of memory.
pub fn alloc(n: usize) -> *mut u8 {
    let Some(size) = round_up(n.max(1)) else {
        return core::ptr::null_mut();
    };
    // SAFETY: allocator state is only touched under the heap lock.
    locked(|| unsafe {
        let mut h = take_fit(size);
        if h.is_null() {
            if !grow(size) {
                return core::ptr::null_mut();
            }
            h = take_fit(size);
            if h.is_null() {
                return core::ptr::null_mut();
            }
        }
        h.cast::<u8>().add(HDR)
    })
}

/// Header of a live allocation, or `None` if `p` is not one.
unsafe fn header_of(p: *mut u8) -> Option<*mut Header> {
    let h = (p as usize).wrapping_sub(HDR) as *mut Header;
    // SAFETY: if `p` came from alloc, `h` is its header; otherwise the magic
    // check is a best-effort guard.
    if p.is_null() || p as usize % ALIGN != 0 || unsafe { (*h).next } != USED {
        return None;
    }
    Some(h)
}

/// Usable size of a live allocation.
///
/// # Safety
/// `p` must be null or come from [`alloc`] and not be freed.
pub unsafe fn usable_size(p: *mut u8) -> Option<usize> {
    // SAFETY: forwarded; under the heap lock.
    locked(|| unsafe { header_of(p).map(|h| (*h).size) })
}

/// Free a live allocation. `Err(())` if `p` is not one (double free, foreign
/// pointer) — the caller decides how loudly to fail.
///
/// # Safety
/// `p` must come from [`alloc`] (the check catches common misuse, not all).
pub unsafe fn free(p: *mut u8) -> Result<(), ()> {
    // SAFETY: forwarded; under the heap lock.
    locked(|| unsafe {
        let h = header_of(p).ok_or(())?;
        insert_free(h);
        Ok(())
    })
}

/// Rust's global allocator on the same heap. Alignments above 16 are refused
/// (null) rather than silently misaligned.
pub struct Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > ALIGN {
            return core::ptr::null_mut();
        }
        alloc(layout.size())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: `ptr` came from `alloc` (GlobalAlloc contract).
        if unsafe { free(ptr) }.is_err() {
            crate::process::exit(134);
        }
    }
}
