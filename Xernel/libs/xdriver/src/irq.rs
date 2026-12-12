//! Waiting for a device: on its interrupt line, or by polling (0.53).
//!
//! [`Waiter::attach`] binds the device's PCI interrupt to a notification of
//! its own (`IRQ_ATTACH`). [`Waiter::wait`] then sleeps until the device
//! interrupts (or the time is up), reads the device's interrupt status —
//! which lowers the line — and acknowledges it (`IRQ_ACK`), so the kernel
//! unmasks it again. The caller then looks at its queues: an interrupt only
//! says "something happened", never what.
//!
//! Without an interrupt (a platform the kernel cannot route, or no budget
//! for the notification) the same `Waiter` polls: it yields the CPU. A
//! driver writes its loop once and works either way.

use xstd::{hw, notify, process};

/// Where the device keeps its interrupt status (read to clear, which also
/// lowers the line).
#[derive(Clone, Copy)]
pub enum Status {
    /// Modern virtio: the ISR byte in the register window.
    Mmio(u64),
    /// Legacy virtio: the ISR port (base + 0x13).
    Port(u16),
}

/// The notification bit the interrupt signals. A caller may bind other
/// sources (an endpoint, via `ipc::bind`) to the same notification with
/// other bits and wait for all of them in one [`Waiter::wait`].
pub const IRQ_BIT: u64 = 1;

pub struct Waiter {
    irq: Option<(u64, u64)>,
    status: Status,
    /// The hardware line, if attached.
    pub line: Option<u32>,
    /// Interrupts taken so far.
    pub interrupts: u64,
    /// Waits that ended without an interrupt (timeouts, or polling rounds).
    pub idle: u64,
}

impl Waiter {
    /// Wait on the interrupt of PCI device `dev` (bus 0): creates a
    /// notification in `notif_slot` and attaches the line, its handler cap
    /// in `handler_slot`. Falls back to polling if either fails.
    pub fn attach(dev: u64, status: Status, notif_slot: u64, handler_slot: u64) -> Self {
        let line = notify::create(notif_slot)
            .ok()
            .and_then(|()| hw::irq_attach(0, dev, 0, notif_slot, IRQ_BIT, handler_slot).ok());
        Self { irq: line.map(|_| (notif_slot, handler_slot)), status, line, interrupts: 0, idle: 0 }
    }

    /// A waiter that only polls.
    pub fn polling(status: Status) -> Self {
        Self { irq: None, status, line: None, interrupts: 0, idle: 0 }
    }

    /// The notification the interrupt signals, if attached.
    pub fn notification(&self) -> Option<u64> {
        self.irq.map(|(n, _)| n)
    }

    /// Read (and so clear) the device's interrupt status.
    fn take_status(&self) -> u8 {
        match self.status {
            // SAFETY: the ISR byte lies in the caller's mapped register window.
            Status::Mmio(a) => unsafe { (a as *const u8).read_volatile() },
            Status::Port(p) => hw::port_in(p, 1).map_or(0, |v| v as u8),
        }
    }

    /// Wait until the device may have something for us, at most
    /// `timeout_ns`. With an interrupt: sleep on it, then clear the
    /// device's status and acknowledge the line. Without: yield once.
    /// Returns the notification bits taken (0 on timeout or when polling).
    pub fn wait(&mut self, timeout_ns: u64) -> u64 {
        let Some((notif, handler)) = self.irq else {
            self.idle += 1;
            process::yield_now();
            return 0;
        };
        let bits = notify::wait_timeout(notif, Some(timeout_ns.max(1))).unwrap_or(0);
        if bits & IRQ_BIT == 0 {
            self.idle += 1;
            return bits;
        }
        self.interrupts += 1;
        let _ = self.take_status();
        let _ = hw::irq_ack(handler);
        bits
    }
}
