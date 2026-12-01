//! Notification objects — the asynchronous readiness primitive.
//!
//! A Notification is a kernel object carrying a single word of *signal bits*. A
//! process `signal`s it (the bits are OR-ed in, never lost) and another `wait`s
//! on it: wait blocks until the word is non-zero, then returns it and clears it.
//! This is the seL4-style async primitive — and exactly the shape of an
//! `epoll`/`kqueue` readiness signal: one `wait` can cover many sources, because
//! each source sets its own bit. A process names a notification by a
//! `Notification` capability whose `object` is the notification id; there is no
//! ambient way to reach one.
//!
//! Waiters really block (0.23). Since 0.37 notifications can be created at
//! runtime (`NOTIFICATION_NEW`), an endpoint can be bound to one (`EP_BIND`:
//! every message arriving there signals chosen bits), and `WAIT_TIMEOUT` waits
//! with a time limit — together the `poll` over many endpoints.

use spin::Mutex;

use alloc::vec::Vec;

/// Notifications that exist from boot (slot 5 of every process names 0).
pub const NUM_SEEDED: usize = 4;
/// Hard cap, so a buggy creator cannot grow kernel memory without bound
/// (creation is also charged against `Untyped`).
pub const MAX_NOTIFICATIONS: usize = 256;

static NOTIFICATIONS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Vec<u64>) -> R) -> R {
    let mut t = NOTIFICATIONS.lock();
    while t.len() < NUM_SEEDED {
        t.push(0);
    }
    f(&mut t)
}

/// Create a fresh notification (no bits set) and return its id.
pub fn create() -> Option<usize> {
    with(|t| {
        if t.len() >= MAX_NOTIFICATIONS {
            return None;
        }
        t.push(0);
        Some(t.len() - 1)
    })
}

/// OR `bits` into notification `id`'s signal word. Returns false if `id` is
/// invalid. Never blocks and never loses bits — multiple signals accumulate
/// until a waiter takes them.
pub fn signal(id: usize, bits: u64) -> bool {
    with(|t| match t.get_mut(id) {
        Some(w) => {
            *w |= bits;
            true
        }
        None => false,
    })
}

/// Atomically take notification `id`'s signal word: if non-zero, return it and
/// reset it to zero; otherwise return `None`. Returns `None` for an invalid id.
/// The blocking loop lives in the syscall handler.
pub fn poll_take(id: usize) -> Option<u64> {
    with(|t| {
        let w = t.get_mut(id)?;
        if *w == 0 {
            None
        } else {
            Some(core::mem::take(w))
        }
    })
}
