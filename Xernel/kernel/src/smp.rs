//! Secondary CPUs — stage 1 (since 0.47): bring-up.
//!
//! Limine parks every CPU but the bootstrap one and hands each a "goto"
//! slot. [`start`] writes an entry point into those slots; each secondary
//! CPU then runs kernel code, reports in through [`arrived`] and parks with
//! interrupts off. Nothing is scheduled on it yet: the kernel's invariants
//! (one CPU, syscalls with interrupts disabled) still hold. What this stage
//! proves is the part every later one needs — that the other cores reach
//! Xernel's code on both architectures — and it gives the count of cores
//! that did.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch;

/// CPUs running Xernel code: the bootstrap CPU plus every secondary that
/// reported in.
static ONLINE: AtomicU64 = AtomicU64::new(1);

/// How many CPUs have reached Xernel's code.
pub fn online() -> u64 {
    ONLINE.load(Ordering::Acquire)
}

/// Called once by each secondary CPU from its entry point, before parking.
pub fn arrived() {
    ONLINE.fetch_add(1, Ordering::AcqRel);
}

/// Start the secondary CPUs and wait (at most about a second) until they
/// have reported in. Call once, after the clock is calibrated.
pub fn start() {
    let started = arch::start_secondary_cpus();
    let want = 1 + started;
    let t0 = arch::clock_ns();
    let mut spins = 0u64;
    while online() < want {
        core::hint::spin_loop();
        spins += 1;
        let timed_out = if arch::tick_ns() != 0 { arch::clock_ns() - t0 > 1_000_000_000 } else { spins > 500_000_000 };
        if timed_out {
            break;
        }
    }
    crate::println!("[xernel] smp: {}/{} CPUs laufen Xernel-Code (Zweitkerne geparkt)", online(), arch::cpu_count());
}
