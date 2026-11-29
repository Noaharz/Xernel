//! Endpoint objects — the rendezvous points for inter-process IPC.
//!
//! An Endpoint is a kernel object two user processes meet on: one SENDs a
//! message word (and, from stage 2, a capability), another RECVs it. A process
//! names an endpoint by an `Endpoint` capability whose `object` is the endpoint
//! id — there is no ambient way to reach an endpoint.
//!
//! Each endpoint is a FIFO of `(word, cap)`. Receivers really block (0.23);
//! the loop lives in the syscall handler. Since 0.32 endpoints can be created
//! at runtime (`ENDPOINT_NEW`), charged against the creator's `Untyped`.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use spin::Mutex;

use crate::cap::CapEntry;

/// Endpoints that exist from boot (slots 3/4 of every process name 0 and 1).
pub const NUM_SEEDED: usize = 4;
/// Hard cap on endpoints, so a buggy creator cannot grow kernel memory without
/// bound (creation is also charged against `Untyped`).
pub const MAX_ENDPOINTS: usize = 256;

/// One queued message: `(word, granted cap, sender's badge)`.
type Queue = VecDeque<(u64, Option<CapEntry>, u64)>;

static ENDPOINTS: Mutex<Vec<Queue>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Vec<Queue>) -> R) -> R {
    let mut t = ENDPOINTS.lock();
    while t.len() < NUM_SEEDED {
        t.push(VecDeque::new());
    }
    f(&mut t)
}

/// Create a fresh endpoint and return its id, or `None` at the limit.
pub fn create() -> Option<usize> {
    with(|t| {
        if t.len() >= MAX_ENDPOINTS {
            return None;
        }
        t.push(VecDeque::new());
        Some(t.len() - 1)
    })
}

/// Enqueue `(word, cap)` on endpoint `id`, stamped with the badge of the cap
/// the sender used (0 = unbadged, e.g. the kernel's own fault reports).
/// Returns false if `id` is invalid.
pub fn send(id: usize, word: u64, cap: Option<CapEntry>, badge: u64) -> bool {
    with(|t| match t.get_mut(id) {
        Some(q) => {
            q.push_back((word, cap, badge));
            true
        }
        None => false,
    })
}

/// Try to dequeue one message from endpoint `id`. Returns `None` if the queue is
/// empty or `id` is invalid. Blocking lives in the syscall handler.
pub fn try_recv(id: usize) -> Option<(u64, Option<CapEntry>, u64)> {
    with(|t| t.get_mut(id)?.pop_front())
}
