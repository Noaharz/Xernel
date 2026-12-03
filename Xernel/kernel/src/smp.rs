//! Several CPUs (since 0.47).
//!
//! Stage 1 (0.47) started the secondary CPUs and parked them. Stage 2 (0.48)
//! lets every CPU run processes. The kernel stays simple by keeping its old
//! invariant — "kernel code runs on one CPU at a time, with interrupts off" —
//! through one **big kernel lock** ([`bkl_lock`]): a CPU takes it when it
//! enters the kernel from user mode (system call, preemption tick, user
//! fault) and gives it back right before it returns to user mode or while it
//! idles. So user code runs truly in parallel; kernel code is serialised.
//! Everything below the lock (scheduler, endpoints, heap) needs no change.
//!
//! An idle CPU halts until an interrupt. When another CPU makes a process
//! runnable it [`kick`]s the idle ones with an inter-processor interrupt, so
//! a wake-up costs microseconds, not a timer tick.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch;

/// CPUs Xernel drives at most; further ones stay parked in the firmware.
pub const MAX_CPUS: usize = 8;

/// CPUs running Xernel code: the bootstrap CPU plus every secondary that
/// reported in.
static ONLINE: AtomicU64 = AtomicU64::new(1);

/// The big kernel lock.
static BKL: AtomicBool = AtomicBool::new(false);

/// Per CPU: halted in the idle loop, waiting for an interrupt.
static IDLE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// How many CPUs have reached Xernel's code.
pub fn online() -> u64 {
    ONLINE.load(Ordering::Acquire)
}

/// Called once by each secondary CPU from its entry point.
pub fn arrived() {
    ONLINE.fetch_add(1, Ordering::AcqRel);
}

/// Take the big kernel lock (spinning; interrupts are off in the kernel).
pub fn bkl_lock() {
    while BKL.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        while BKL.load(Ordering::Relaxed) {
            core::hint::spin_loop();
        }
    }
}

/// Give the big kernel lock back.
pub fn bkl_unlock() {
    BKL.store(false, Ordering::Release);
}

/// Let time pass on this CPU with the kernel lock released: other CPUs may
/// enter the kernel meanwhile. Returns after the next interrupt (a tick or a
/// [`kick`]) with the lock held again.
pub fn idle_unlocked() {
    let me = arch::cpu_id();
    IDLE[me].store(true, Ordering::Release);
    bkl_unlock();
    // An interrupt that arrives between here and the halt stays pending and
    // ends the halt at once — no wake-up is lost.
    arch::idle_once();
    bkl_lock();
    IDLE[me].store(false, Ordering::Release);
}

/// Something became runnable: wake every idle CPU so it looks.
pub fn kick() {
    let me = arch::cpu_id();
    let n = (online() as usize).min(MAX_CPUS);
    for (cpu, idle) in IDLE.iter().enumerate().take(n) {
        if cpu != me && idle.load(Ordering::Acquire) {
            arch::send_wake_ipi(cpu);
        }
    }
}

/// Start the secondary CPUs and wait (at most about a second) until they
/// have reported in. Call once, after the clock is calibrated, with the big
/// kernel lock held (released while waiting: the secondaries take it for
/// their own set-up).
pub fn start() {
    // The secondaries take the lock for their set-up: let them while we wait.
    bkl_unlock();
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
    bkl_lock();
    crate::println!("[xernel] smp: {}/{} CPUs laufen Xernel-Code", online(), arch::cpu_count());
}

/// Entry of a secondary CPU once its architecture set-up is done (called
/// with the big kernel lock held): run processes for good.
pub fn secondary_main() -> ! {
    crate::process::cpu_loop()
}
