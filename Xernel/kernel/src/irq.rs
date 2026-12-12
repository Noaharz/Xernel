//! Device interrupts for user-space drivers (0.53).
//!
//! A driver attaches the interrupt line of a PCI device it owns to one of
//! its notifications (`IRQ_ATTACH`, gated like `PCI_COMMAND`). When the line
//! fires, the hardware handler masks it and marks it pending — nothing else,
//! it may run on any CPU without the kernel lock. Whoever next holds the
//! lock (the preemption the handler starts from user mode, or the idle loop)
//! calls [`deliver`]: every handler on the line gets its bits signalled.
//!
//! PCI INTx lines are level-triggered and may be shared, so the line stays
//! masked until **every** handler on it has acknowledged (`IRQ_ACK`) — by
//! then each driver has told its device to lower the line (for virtio:
//! read the ISR register). A driver that never acknowledges silences the
//! line for the others on it; when it ends, its handlers go and the line
//! comes back (seL4 does it the same way, without sharing).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use spin::Mutex;

use crate::arch;

/// At most this many attached handlers in the system.
const MAX_HANDLERS: usize = 32;

#[derive(Clone, Copy)]
struct Handler {
    line: usize,
    notification: u64,
    bits: u64,
    owner: u64,
    /// Signalled, not yet acknowledged: the line stays masked.
    unacked: bool,
    live: bool,
    gen: u32,
}

static HANDLERS: Mutex<Vec<Handler>> = Mutex::new(Vec::new());
/// Lines that fired and are not delivered yet (bit = line).
static PENDING: AtomicU64 = AtomicU64::new(0);
/// Interrupts taken per line, for SYSINFO-style statistics.
static FIRED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn handle(i: usize, gen: u32) -> u64 {
    i as u64 | (u64::from(gen) << 32)
}

fn find(t: &mut [Handler], h: u64) -> Option<&mut Handler> {
    let e = t.get_mut((h & 0xFFFF_FFFF) as usize)?;
    (e.live && u64::from(e.gen) == h >> 32).then_some(e)
}

/// Line `line` raised an interrupt (called from the arch handler, any CPU,
/// interrupts off, no kernel lock). Masks it and marks it for delivery.
pub fn hardware(line: usize) {
    arch::irq_set_masked(line, true);
    if let Some(c) = FIRED.get(line) {
        c.fetch_add(1, Ordering::Relaxed);
    }
    PENDING.fetch_or(1 << line, Ordering::AcqRel);
}

/// Turn pending lines into notification signals. Call with the kernel
/// lock held (and not holding the scheduler lock).
pub fn deliver() {
    let pending = PENDING.swap(0, Ordering::AcqRel);
    if pending == 0 {
        return;
    }
    let mut targets: Vec<(u64, u64)> = Vec::new();
    {
        let mut t = HANDLERS.lock();
        for line in 0..arch::IRQ_LINES {
            if pending & (1 << line) == 0 {
                continue;
            }
            // A line nobody listens to stays masked (`hardware` masked it).
            for h in t.iter_mut().filter(|h| h.live && h.line == line) {
                h.unacked = true;
                if targets.try_reserve(1).is_ok() {
                    targets.push((h.notification, h.bits));
                }
            }
        }
    }
    for (n, bits) in targets {
        if crate::notification::signal(n, bits) {
            crate::process::wake(crate::process::BlockReason::Notification(n));
        }
    }
}

/// Attach `line` to notification `notification` (signal `bits`) for
/// process `owner`. Returns the handler's handle; the line is unmasked
/// if nothing on it awaits an acknowledgement.
pub fn attach(line: usize, notification: u64, bits: u64, owner: u64) -> Option<u64> {
    if line >= arch::IRQ_LINES || bits == 0 {
        return None;
    }
    let mut t = HANDLERS.lock();
    let fresh = Handler { line, notification, bits, owner, unacked: false, live: true, gen: 0 };
    let h = if let Some(i) = t.iter().position(|h| !h.live) {
        let gen = t[i].gen.wrapping_add(1);
        t[i] = Handler { gen, ..fresh };
        handle(i, gen)
    } else if t.len() < MAX_HANDLERS && t.try_reserve(1).is_ok() {
        t.push(fresh);
        handle(t.len() - 1, 0)
    } else {
        return None;
    };
    if !t.iter().any(|h| h.live && h.line == line && h.unacked) {
        arch::irq_set_masked(line, false);
    }
    Some(h)
}

/// The driver behind handler `h` has served its device: once every handler
/// on the line has, the line is unmasked. False if `h` is gone.
pub fn ack(h: u64) -> bool {
    let mut t = HANDLERS.lock();
    let Some(e) = find(&mut t, h) else {
        return false;
    };
    e.unacked = false;
    let line = e.line;
    if !t.iter().any(|h| h.live && h.line == line && h.unacked) {
        arch::irq_set_masked(line, false);
    }
    true
}

/// Undo an [`attach`] whose cap could not be installed.
pub fn detach(h: u64) {
    let mut t = HANDLERS.lock();
    if let Some(e) = find(&mut t, h) {
        e.live = false;
        let line = e.line;
        if !t.iter().any(|h| h.live && h.line == line) {
            arch::irq_set_masked(line, true);
        }
    }
}

/// Process group `owner` ended: its handlers go. A line left without
/// handlers stays masked; one whose remaining handlers have all
/// acknowledged is unmasked (the dead one may have held it).
pub fn owner_died(owner: u64) {
    let mut t = HANDLERS.lock();
    let mut lines = 0u64;
    for h in t.iter_mut().filter(|h| h.live && h.owner == owner) {
        h.live = false;
        lines |= 1 << h.line;
    }
    for line in 0..arch::IRQ_LINES {
        if lines & (1 << line) == 0 {
            continue;
        }
        let users = t.iter().filter(|h| h.live && h.line == line);
        let (n, waiting) = users.fold((0, false), |(n, w), h| (n + 1, w || h.unacked));
        arch::irq_set_masked(line, n == 0 || waiting);
    }
}

/// Interrupts taken on `line` since boot.
pub fn fired(line: usize) -> u64 {
    FIRED.get(line).map_or(0, |c| c.load(Ordering::Relaxed))
}

/// Handlers attached right now (for the leak check).
pub fn live_count() -> usize {
    HANDLERS.lock().iter().filter(|h| h.live).count()
}
