//! Frame objects — shared memory that outlives no one who still uses it.
//!
//! `FRAME_ALLOC` makes a *frame object*: a physically contiguous run of pages,
//! named by `Frame` capabilities (`object` = physical base, `badge` = pages)
//! and mapped into address spaces (`FRAME_ALLOC` itself, `MAP_FRAME`). Caps are
//! copied freely (SEND copies), so no single holder may decide when the memory
//! goes back to the pool.
//!
//! Since 0.40 the rule is: a frame object lives while something references it
//! — a `Frame` cap in any CNode, a cap riding in a queued message or an
//! undelivered reply, or a mapping in an address space that still exists.
//! Whenever a reference may have disappeared (a cap deleted or dropped, a
//! process died, an address space torn down) the kernel *sweeps* the objects
//! concerned (`process::sweep_frames`): it looks for any remaining reference
//! and frees the pages if there is none. A sweep over everything is cheap at
//! Xernel's scale and, unlike a counter, cannot be forgotten on one of the
//! many paths a cap travels.
//!
//! This module is the registry: which physical bases are frame objects, and
//! how many pages each has. Memory of other kinds (a process's private pages,
//! DMA buffers) is not here.

use alloc::collections::BTreeMap;

use spin::Mutex;

use crate::mm::frame;

/// Physical base address -> (number of pages, the process that paid).
static OBJECTS: Mutex<BTreeMap<u64, (u64, u64)>> = Mutex::new(BTreeMap::new());

/// Record a fresh frame object, paid for by process `payer`.
pub fn register(phys: u64, pages: u64, payer: u64) {
    OBJECTS.lock().insert(phys, (pages, payer));
}

/// Is `phys` the base of a live frame object?
pub fn is_object(phys: u64) -> bool {
    OBJECTS.lock().contains_key(&phys)
}

/// The record of process `from` is being forgotten: objects it paid for are
/// now accounted to `to` (where its budget came from), so a later free still
/// refunds someone.
pub fn repoint(from: u64, to: u64) {
    for (_, payer) in OBJECTS.lock().values_mut() {
        if *payer == from {
            *payer = to;
        }
    }
}

/// Number of live frame objects (for the boot test's leak check).
pub fn count() -> usize {
    OBJECTS.lock().len()
}

/// Free frame object `phys` — the caller has established that nothing
/// references it any more. Returns `(pages, payer)` so the caller can refund
/// the payer's budget.
pub fn release(phys: u64) -> Option<(u64, u64)> {
    let (pages, payer) = OBJECTS.lock().remove(&phys)?;
    for i in 0..pages {
        frame::free(phys + i * frame::FRAME_SIZE);
    }
    Some((pages, payer))
}
