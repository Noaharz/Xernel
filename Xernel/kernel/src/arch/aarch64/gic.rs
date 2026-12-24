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
/// One redistributor frame pair per CPU (RD_base + SGI_base).
const GICR_STRIDE: u64 = 0x2_0000;

/// INTID of the EL1 virtual timer (a private peripheral interrupt).
pub const TIMER_INTID: u32 = 27;
/// Software-generated interrupt that wakes an idle CPU (SMP, 0.48).
pub const WAKE_SGI: u32 = 0;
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

/// The virtual timer is enabled, unmasked and its deadline has passed
/// (CNTV_CTL_EL0: ENABLE, IMASK clear, ISTATUS).
pub fn timer_expired() -> bool {
    let ctl: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack)) };
    ctl & 0b111 == 0b101
}

fn arm_timer(deadline: u64) {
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
    init_pci_lines();
    init_cpu();
    let first = counter() + interval();
    NEXT.store(first, Ordering::Relaxed);
    arm_timer(first);
}

/// GIC and timer of a secondary CPU (SMP, 0.48): its own redistributor,
/// the same tick rate.
pub fn init_secondary() {
    init_cpu();
    arm_timer(counter() + interval());
}

/// This CPU's redistributor: the frame whose `GICR_TYPER` affinity is this
/// CPU's `MPIDR` affinity.
fn redistributor() -> u64 {
    let mpidr: u64;
    // SAFETY: reading an identification register.
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    let aff = (mpidr & 0xff_ffff) | ((mpidr >> 8) & 0xff00_0000);
    let mut rd = GICR;
    for _ in 0..crate::smp::MAX_CPUS * 4 {
        let typer = u64::from(r32(rd + 8)) | (u64::from(r32(rd + 12)) << 32);
        if typer >> 32 == aff {
            return rd;
        }
        if typer & (1 << 4) != 0 {
            break; // last frame
        }
        rd += GICR_STRIDE;
    }
    GICR
}

fn init_cpu() {
    let rd = redistributor();
    let sgi = rd + 0x1_0000;
    // Wake this CPU's redistributor.
    w32(rd + 0x14, r32(rd + 0x14) & !(1 << 1));
    while r32(rd + 0x14) & (1 << 2) != 0 {
        core::hint::spin_loop();
    }
    // SGIs/PPIs: group 1, priority 0x80, enable the timer PPI and the wake SGI.
    w32(sgi + 0x80, 0xffff_ffff);
    for id in [TIMER_INTID, WAKE_SGI] {
        let prio_reg = sgi + 0x400 + u64::from(id & !3);
        let shift = (id & 3) * 8;
        w32(prio_reg, (r32(prio_reg) & !(0xff << shift)) | (0x80 << shift));
    }
    w32(sgi + 0x100, (1 << TIMER_INTID) | (1 << WAKE_SGI));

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

    // EL0 may read the virtual counter and its frequency (CNTVCT_EL0,
    // CNTFRQ_EL0) — as on Linux: a clock without a system call, which
    // language runtimes use for spin delays (Go's procyield). Only reading:
    // the physical counter and every timer register stay EL1-only.
    // SAFETY: CNTKCTL_EL1.EL0VCTEN (bit 1).
    unsafe {
        core::arch::asm!("mrs {t}, cntkctl_el1", "orr {t}, {t}, #2", "msr cntkctl_el1, {t}", "isb",
            t = out(reg) _, options(nostack));
    }
}

/// Send the wake SGI to the CPU with affinity `mpidr`.
pub fn send_wake_sgi(mpidr: u64) {
    let aff0 = mpidr & 0xf;
    let aff1 = (mpidr >> 8) & 0xff;
    let aff2 = (mpidr >> 16) & 0xff;
    let aff3 = (mpidr >> 32) & 0xff;
    let v = (1 << aff0) | (aff1 << 16) | (u64::from(WAKE_SGI) << 24) | (aff2 << 32) | (aff3 << 48);
    // SAFETY: ICC_SGI1R_EL1: generate a group-1 SGI for the target.
    unsafe { core::arch::asm!("dsb ishst", "msr S3_0_C12_C11_5, {}", "isb", in(reg) v, options(nostack)) };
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

/// First INTID of the PCI INTx lines on QEMU `virt` (SPI 3–6): device
/// `slot`, pin `p` (1–4) raises SPI `3 + (slot + p - 1) % 4`, level-triggered
/// (the board's fixed interrupt map; a device-tree parse would read it).
pub const PCI_INTID_BASE: u32 = 35;
pub const PCI_LINES: usize = 4;

/// Set up the SPIs of the PCI lines: group 1, priority 0x80, level,
/// routed to the CPU with affinity 0, disabled.
pub fn init_pci_lines() {
    for line in 0..PCI_LINES as u32 {
        let id = PCI_INTID_BASE + line;
        let (n, bit) = (u64::from(id / 32), id % 32);
        w32(GICD + 0x180 + 4 * n, 1 << bit); // ICENABLER: off
        w32(GICD + 0x80 + 4 * n, r32(GICD + 0x80 + 4 * n) | (1 << bit)); // group 1
        let prio = GICD + 0x400 + u64::from(id & !3);
        let shift = (id & 3) * 8;
        w32(prio, (r32(prio) & !(0xff << shift)) | (0x80 << shift));
        let cfg = GICD + 0xC00 + 4 * u64::from(id / 16);
        w32(cfg, r32(cfg) & !(2 << ((id % 16) * 2))); // level
        // IROUTER: affinity 0.0.0.0 (64 bit, two halves).
        w32(GICD + 0x6000 + 8 * u64::from(id), 0);
        w32(GICD + 0x6004 + 8 * u64::from(id), 0);
    }
}

/// Enable or disable a PCI line's SPI.
pub fn set_pci_masked(line: usize, masked: bool) {
    if line < PCI_LINES {
        let id = PCI_INTID_BASE + line as u32;
        let reg = if masked { 0x180 } else { 0x100 };
        w32(GICD + reg + 4 * u64::from(id / 32), 1 << (id % 32));
    }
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
    if super::cpu_id() != 0 {
        // Only the bootstrap CPU counts ticks; the others just keep their
        // preemption timer running.
        arm_timer(now + step);
        return;
    }
    let mut next = NEXT.load(Ordering::Relaxed);
    let mut n = 0;
    while next <= now {
        next += step;
        n += 1;
    }
    // n == 0: nothing was due — an interrupt that came after `idle_once`
    // had already handled its tick (under hvf the timer interrupt can come
    // late, or after all). Until 0.57 this still counted one tick, and the
    // tick clock ran ahead of the counter.
    TICKS.fetch_add(n, Ordering::Relaxed);
    NEXT.store(next, Ordering::Relaxed);
    arm_timer(next);
}
