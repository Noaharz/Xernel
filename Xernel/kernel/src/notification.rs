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
/// Hard cap on notifications alive at once, so a buggy creator cannot grow
/// kernel memory without bound (creation is also charged against `Untyped`).
pub const MAX_NOTIFICATIONS: usize = 256;

/// One notification slot. Like endpoints (0.40): a notification made by
/// `NOTIFICATION_NEW` lives as long as its creator; then its slot is freed
/// and reused under a new generation, so old caps (handle = index | gen << 32)
/// can never reach the new occupant. Seeded ones have no owner.
#[derive(Default, Clone, Copy)]
struct Slot {
    word: u64,
    owner: Option<u64>,
    gen: u32,
    live: bool,
}

static NOTIFICATIONS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Vec<Slot>) -> R) -> R {
    let mut t = NOTIFICATIONS.lock();
    while t.len() < NUM_SEEDED {
        t.push(Slot { live: true, ..Slot::default() });
    }
    f(&mut t)
}

fn handle(idx: usize, gen: u32) -> u64 {
    idx as u64 | (u64::from(gen) << 32)
}

fn slot(t: &mut [Slot], h: u64) -> Option<&mut Slot> {
    let e = t.get_mut((h & 0xffff_ffff) as usize)?;
    (e.live && u64::from(e.gen) == h >> 32).then_some(e)
}

/// Create a fresh notification (no bits set) owned by `owner`; its handle.
pub fn create(owner: u64) -> Option<u64> {
    with(|t| {
        let fresh = Slot { owner: Some(owner), live: true, ..Slot::default() };
        if let Some(i) = (NUM_SEEDED..t.len()).find(|&i| !t[i].live) {
            let gen = t[i].gen;
            t[i] = Slot { gen, ..fresh };
            return Some(handle(i, gen));
        }
        if t.len() >= MAX_NOTIFICATIONS {
            return None;
        }
        t.push(fresh);
        Some(handle(t.len() - 1, 0))
    })
}

/// OR `bits` into notification `h`'s signal word. Returns false if `h` is
/// invalid. Never blocks and never loses bits — multiple signals accumulate
/// until a waiter takes them.
pub fn signal(h: u64, bits: u64) -> bool {
    with(|t| match slot(t, h) {
        Some(e) => {
            e.word |= bits;
            true
        }
        None => false,
    })
}

/// Atomically take notification `h`'s signal word: `Ok(Some(bits))` if
/// non-zero (and reset it), `Ok(None)` if nothing is set, `Err(())` if the
/// notification is gone. The blocking loop lives in the syscall handler.
pub fn poll_take(h: u64) -> Result<Option<u64>, ()> {
    with(|t| {
        let e = slot(t, h).ok_or(())?;
        Ok((e.word != 0).then(|| core::mem::take(&mut e.word)))
    })
}

/// How many notifications are alive (for the boot test's leak check).
pub fn live_count() -> usize {
    with(|t| t.iter().filter(|e| e.live).count())
}

/// Kernel memory one notification costs against `Untyped`.
pub const COST: u64 = 64;

/// Process `pid` ended: its notifications die, their slots are freed. Returns
/// the handles, so the caller wakes their waiters (who then see them gone),
/// and their total cost (refunded to the payer's budget chain).
pub fn owner_died(pid: u64) -> (Vec<u64>, u64) {
    with(|t| {
        let mut v = Vec::new();
        for (i, e) in t.iter_mut().enumerate() {
            if e.live && e.owner == Some(pid) {
                v.push(handle(i, e.gen));
                *e = Slot { gen: e.gen.wrapping_add(1), ..Slot::default() };
            }
        }
        let cost = v.len() as u64 * COST;
        (v, cost)
    })
}
