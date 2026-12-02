//! GICv3 interrupt controller and the Arm generic timer.
//!
//! The generic timer needs no calibration: `CNTFRQ_EL0` states its frequency,
//! `CNTVCT_EL0` counts monotonically — `clock_ns` is a multiplication. The
//! virtual timer (PPI 27) fires every [`TICK_NS`] and drives preemption.
//!
//! GICv3 on QEMU `virt` (`gic-version=3`): distributor at 0x0800_0000,
//! redistributors from 0x080A_0000 (128 KiB each). The CPU interface is
//! reached through system registers (`ICC_*`, written by encoding so no
//! assembler extension is needed).

use core::sync::atomic::{AtomicU64, Ordering};

use super::mmu;

const GICD: u64 = 0x0800_0000;
const GICR: u64 = 0x080A_0000;
const GICR_SGI: u64 = GICR + 0x1_0000;

/// INTID of the EL1 virtual timer (a private peripheral interrupt).
pub const TIMER_INTID: u32 = 27;
/// Length of one scheduler tick.
pub const TICK_NS: u64 = 10_000_000;

static TICKS: AtomicU64 = AtomicU64::new(0);
static FREQ: AtomicU64 = AtomicU64::new(0);
/// Counter value of the next tick. Ticks are scheduled on an absolute grid
/// (`CVAL`), not relative to when the last one was handled — otherwise every
/// interrupt latency would add up and the tick count would drift from time.
static NEXT: AtomicU64 = AtomicU64::new(0);

fn w32(phys: u64, v: u32) {
    // SAFETY: GIC registers inside the device window (mapped by mmu::init).
    unsafe { (mmu::device_va(phys) as *mut u32).write_volatile(v) }
}

fn r32(phys: u64) -> u32 {
    // SAFETY: see `w32`.
    unsafe { (mmu::device_va(phys) as *const u32).read_volatile() }
}

pub fn freq() -> u64 {
    FREQ.load(Ordering::Relaxed)
}

pub fn counter() -> u64 {
    let v: u64;
    // SAFETY: reading the virtual counter (isb orders it after prior code).
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack)) };
    v
}

fn interval() -> u64 {
    freq() * TICK_NS / 1_000_000_000
}

fn arm_timer(deadline: u64) {
    NEXT.store(deadline, Ordering::Relaxed);
    // SAFETY: programming the EL1 virtual timer: absolute deadline + enable,
    // unmasked.
    unsafe {
        core::arch::asm!("msr cntv_cval_el0, {}", "msr cntv_ctl_el0, {}", "isb",
            in(reg) deadline, in(reg) 1u64, options(nostack));
    }
}

pub fn init() {
    let f: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    FREQ.store(f, Ordering::Relaxed);

    // Distributor: affinity routing on, group 1 enabled.
    w32(GICD, (1 << 4) | (1 << 1) | 1);
    // Wake this CPU's redistributor.
    w32(GICR + 0x14, r32(GICR + 0x14) & !(1 << 1));
    while r32(GICR + 0x14) & (1 << 2) != 0 {
        core::hint::spin_loop();
    }
    // SGIs/PPIs: group 1, priority 0x80, enable the timer PPI.
    w32(GICR_SGI + 0x80, 0xffff_ffff);
    let prio_reg = GICR_SGI + 0x400 + u64::from(TIMER_INTID & !3);
    let shift = (TIMER_INTID & 3) * 8;
    w32(prio_reg, (r32(prio_reg) & !(0xff << shift)) | (0x80 << shift));
    w32(GICR_SGI + 0x100, 1 << TIMER_INTID);

    // CPU interface: system-register access, accept every priority, group 1.
    // SAFETY: ICC_SRE_EL1, ICC_PMR_EL1, ICC_BPR1_EL1, ICC_IGRPEN1_EL1.
    unsafe {
        core::arch::asm!(
            "mrs {t}, S3_0_C12_C12_5", "orr {t}, {t}, #1", "msr S3_0_C12_C12_5, {t}", "isb",
            "msr S3_0_C4_C6_0, {pmr}",
            "msr S3_0_C12_C12_3, xzr",
            "msr S3_0_C12_C12_7, {one}", "isb",
            t = out(reg) _, pmr = in(reg) 0xffu64, one = in(reg) 1u64, options(nostack));
    }
    arm_timer(counter() + interval());
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn clock_ns() -> u64 {
    let f = freq();
    if f == 0 {
        return 0;
    }
    (u128::from(counter()) * 1_000_000_000 / u128::from(f)) as u64
}

pub fn resolution_ns() -> u64 {
    let f = freq();
    if f == 0 { 0 } else { 1_000_000_000u64.div_ceil(f) }
}

pub fn tick_ns() -> u64 {
    if freq() == 0 { 0 } else { TICK_NS }
}

/// Acknowledge the pending interrupt. Returns its INTID (>= 1020: spurious).
pub fn ack() -> u32 {
    let v: u64;
    // SAFETY: ICC_IAR1_EL1.
    unsafe { core::arch::asm!("mrs {}, S3_0_C12_C12_0", out(reg) v, options(nomem, nostack)) };
    v as u32
}

pub fn eoi(intid: u32) {
    // SAFETY: ICC_EOIR1_EL1.
    unsafe { core::arch::asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) u64::from(intid), options(nostack)) };
}

/// Timer interrupt: count, re-arm on the grid. A tick is one interval of
/// time: if the CPU could not take the interrupt for several intervals, the
/// missed ones are counted too (as the x86 PIT/LAPIC would have fired them).
pub fn on_timer() {
    let step = interval();
    let now = counter();
    let mut next = NEXT.load(Ordering::Relaxed);
    let mut n = 0;
    while next <= now {
        next += step;
        n += 1;
    }
    TICKS.fetch_add(n.max(1), Ordering::Relaxed);
    arm_timer(next);
}
