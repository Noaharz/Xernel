//! Exception vectors, system calls, entering EL0, and context switching.
//!
//! Every exception saves the full general-purpose state into a [`TrapFrame`]
//! on the current kernel stack (`SP_EL1`) and calls [`trap`] with the vector
//! number. Coming from EL0, `SP_EL1` is the running process's own kernel
//! stack: it was left there by the `eret` that last entered user mode, so —
//! unlike x86 — no per-CPU stack pointer has to be patched on every switch.
//!
//! System calls: `svc #0`, number in `x8`, arguments in `x0..x5`, result in
//! `x0` (the Linux/AArch64 convention, so toolchains feel at home).
//!
//! The kernel itself is built soft-float and never touches FP/SIMD registers;
//! user code may. Their state is saved by [`switch`] — the one place where
//! another process's code can start running on this CPU.

use core::arch::{global_asm, naked_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use super::gic;

#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub elr: u64,
    pub spsr: u64,
}

const FRAME: usize = core::mem::size_of::<TrapFrame>();
const _: () = assert!(FRAME == 272 && FRAME % 16 == 0);

global_asm!(
    r#"
.macro VEC id
    .balign 0x80
    sub sp, sp, #272
    stp x0, x1, [sp, #0]
    mov x0, #\id
    b xernel_trap_common
.endm

    .section .text.vectors, "ax"
    .balign 0x800
    .global xernel_vectors
xernel_vectors:
    VEC 0
    VEC 1
    VEC 2
    VEC 3
    VEC 4
    VEC 5
    VEC 6
    VEC 7
    VEC 8
    VEC 9
    VEC 10
    VEC 11
    VEC 12
    VEC 13
    VEC 14
    VEC 15

xernel_trap_common:
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    mrs x2, sp_el0
    stp x30, x2, [sp, #240]
    mrs x2, elr_el1
    mrs x3, spsr_el1
    stp x2, x3, [sp, #256]
    mov x1, x0
    mov x0, sp
    bl {trap}
    .global xernel_trap_return
xernel_trap_return:
    ldp x2, x3, [sp, #256]
    msr elr_el1, x2
    msr spsr_el1, x3
    ldp x30, x2, [sp, #240]
    msr sp_el0, x2
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    add sp, sp, #272
    eret
"#,
    trap = sym trap,
);

extern "C" {
    static xernel_vectors: u8;
}

/// Kernel stack top of the process about to enter user mode for the first
/// time (set by the scheduler on every switch, read by [`enter_user`]).
/// One per CPU (since 0.48).
static KSTACK_TOP: [AtomicU64; crate::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];

pub fn init() {
    // SAFETY: installing our vector table (2 KiB aligned by the section) and
    // allowing FP/SIMD at EL0 and EL1 (CPACR_EL1.FPEN = 0b11) — user code
    // may use it; the kernel saves it in `switch`.
    unsafe {
        let v = core::ptr::addr_of!(xernel_vectors) as u64;
        core::arch::asm!("msr vbar_el1, {}", "isb", in(reg) v, options(nostack));
        let mut cpacr: u64;
        core::arch::asm!("mrs {}, cpacr_el1", out(reg) cpacr, options(nomem, nostack));
        cpacr |= 3 << 20;
        core::arch::asm!("msr cpacr_el1, {}", "isb", in(reg) cpacr, options(nostack));
    }
}

pub fn set_kernel_stack(top: u64) {
    KSTACK_TOP[super::cpu_id()].store(top & !0xf, Ordering::Relaxed);
}

fn esr() -> u64 {
    let v: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, esr_el1", out(reg) v, options(nomem, nostack)) };
    v
}

fn far() -> u64 {
    let v: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, far_el1", out(reg) v, options(nomem, nostack)) };
    v
}

/// Architecture-neutral fault kind for an exception class (`xabi::nr::fault`).
fn kind_of(ec: u64) -> u64 {
    use xabi::nr::fault;
    match ec {
        0x20 | 0x21 | 0x24 | 0x25 => fault::PAGE_FAULT,
        0x22 | 0x26 => fault::PROTECTION,
        0x00 | 0x0e => fault::INVALID_OPCODE,
        0x2c => fault::ARITHMETIC,
        _ => fault::OTHER,
    }
}

fn irq(from_user: bool) {
    let id = gic::ack();
    if id >= 1020 {
        return; // spurious
    }
    if id == gic::TIMER_INTID {
        gic::on_timer();
        gic::eoi(id);
        if from_user {
            // Preempt: the full user context is in this frame, on this
            // process's own kernel stack — exactly like a blocking syscall.
            crate::process::preempt();
        }
        return;
    }
    let line = id.wrapping_sub(gic::PCI_INTID_BASE) as usize;
    if line < gic::PCI_LINES {
        // A PCI line (0.53): masked until its drivers acknowledge.
        crate::irq::hardware(line);
        gic::eoi(id);
        if from_user {
            crate::process::preempt();
        }
        return;
    }
    // The wake SGI only ends a `wfi`; the idle loop then looks for work.
    gic::eoi(id);
}

extern "C" fn trap(frame: &mut TrapFrame, vector: u64) {
    match vector {
        // EL0, AArch64: synchronous (svc or a fault), then IRQ.
        8 => {
            let esr = esr();
            let ec = esr >> 26;
            crate::smp::bkl_lock();
            if ec == 0x15 {
                let x = &frame.x;
                frame.x[0] = crate::syscall::dispatch(x[8], [x[0], x[1], x[2], x[3], x[4], x[5]]);
                crate::process::leave_kernel();
                return;
            }
            let addr = far();
            crate::println!(
                "[xernel] user fault: EC {:#x} ISS {:#x} at pc={:#x} addr={:#x}",
                ec,
                esr & 0x1ff_ffff,
                frame.elr,
                addr
            );
            let f = crate::process::Fault { kind: kind_of(ec), addr, ip: frame.elr, code: esr, vector: ec };
            crate::process::fault_exit("Arm exception", f);
        }
        9 => irq(true),
        // Current EL (kernel) with SP_EL1: IRQ while idling.
        5 => irq(false),
        _ => {
            let esr = esr();
            panic!(
                "CPU exception: vector {} EC {:#x} ESR {:#x} FAR {:#x} ELR {:#x}",
                vector,
                esr >> 26,
                esr,
                far(),
                frame.elr
            );
        }
    }
}

/// Enter EL0 at `entry` with stack `user_sp` and `arg` in `x0`. The kernel
/// stack is reset to the process's top: nothing of this kernel path is
/// needed again.
///
/// # Safety
/// `entry` and `user_sp` must be valid user mappings in the active space.
pub unsafe fn enter_user_arg(entry: u64, user_sp: u64, arg: u64) -> ! {
    let ktop = KSTACK_TOP[super::cpu_id()].load(Ordering::Relaxed);
    // SAFETY: per the contract; SPSR = EL0t with all interrupts unmasked.
    unsafe {
        core::arch::asm!(
            "mov sp, {ktop}",
            "msr sp_el0, {usp}",
            "msr elr_el1, {entry}",
            "msr spsr_el1, xzr",
            "mov x1, xzr", "mov x2, xzr", "mov x3, xzr", "mov x4, xzr", "mov x5, xzr",
            "mov x6, xzr", "mov x7, xzr", "mov x8, xzr", "mov x9, xzr", "mov x10, xzr",
            "mov x11, xzr", "mov x12, xzr", "mov x13, xzr", "mov x14, xzr", "mov x15, xzr",
            "mov x16, xzr", "mov x17, xzr", "mov x18, xzr", "mov x19, xzr", "mov x20, xzr",
            "mov x21, xzr", "mov x22, xzr", "mov x23, xzr", "mov x24, xzr", "mov x25, xzr",
            "mov x26, xzr", "mov x27, xzr", "mov x28, xzr", "mov x29, xzr", "mov x30, xzr",
            "eret",
            ktop = in(reg) ktop,
            usp = in(reg) user_sp,
            entry = in(reg) entry,
            in("x0") arg,
            options(noreturn),
        )
    }
}

/// Save the current kernel context (callee-saved registers, and all FP/SIMD
/// state of the user code that runs on top of it) to `*save_sp`; resume the
/// context saved in `next_sp`.
///
/// # Safety
/// `next_sp` must come from [`init_stack`] or an earlier `switch`.
#[unsafe(naked)]
pub unsafe extern "C" fn switch(save_sp: *mut u64, next_sp: u64) {
    naked_asm!(
        ".arch_extension fp",
        ".arch_extension simd",
        "sub sp, sp, #624",
        "stp x19, x20, [sp, #0]",
        "stp x21, x22, [sp, #16]",
        "stp x23, x24, [sp, #32]",
        "stp x25, x26, [sp, #48]",
        "stp x27, x28, [sp, #64]",
        "stp x29, x30, [sp, #80]",
        "add x9, sp, #96",
        "stp q0, q1, [x9, #0]",
        "stp q2, q3, [x9, #32]",
        "stp q4, q5, [x9, #64]",
        "stp q6, q7, [x9, #96]",
        "stp q8, q9, [x9, #128]",
        "stp q10, q11, [x9, #160]",
        "stp q12, q13, [x9, #192]",
        "stp q14, q15, [x9, #224]",
        "stp q16, q17, [x9, #256]",
        "stp q18, q19, [x9, #288]",
        "stp q20, q21, [x9, #320]",
        "stp q22, q23, [x9, #352]",
        "stp q24, q25, [x9, #384]",
        "stp q26, q27, [x9, #416]",
        "stp q28, q29, [x9, #448]",
        "stp q30, q31, [x9, #480]",
        "mrs x10, fpcr",
        "mrs x11, fpsr",
        "add x12, x9, #512",
        "stp x10, x11, [x12]",
        "mov x9, sp",
        "str x9, [x0]",
        "mov sp, x1",
        "add x9, sp, #96",
        "ldp q0, q1, [x9, #0]",
        "ldp q2, q3, [x9, #32]",
        "ldp q4, q5, [x9, #64]",
        "ldp q6, q7, [x9, #96]",
        "ldp q8, q9, [x9, #128]",
        "ldp q10, q11, [x9, #160]",
        "ldp q12, q13, [x9, #192]",
        "ldp q14, q15, [x9, #224]",
        "ldp q16, q17, [x9, #256]",
        "ldp q18, q19, [x9, #288]",
        "ldp q20, q21, [x9, #320]",
        "ldp q22, q23, [x9, #352]",
        "ldp q24, q25, [x9, #384]",
        "ldp q26, q27, [x9, #416]",
        "ldp q28, q29, [x9, #448]",
        "ldp q30, q31, [x9, #480]",
        "add x12, x9, #512",
        "ldp x10, x11, [x12]",
        "msr fpcr, x10",
        "msr fpsr, x11",
        "ldp x19, x20, [sp, #0]",
        "ldp x21, x22, [sp, #16]",
        "ldp x23, x24, [sp, #32]",
        "ldp x25, x26, [sp, #48]",
        "ldp x27, x28, [sp, #64]",
        "ldp x29, x30, [sp, #80]",
        "add sp, sp, #624",
        "ret",
    )
}

/// Lay out a fresh kernel stack so the first [`switch`] into it begins at
/// `entry` (all saved registers and FP state zero).
pub fn init_stack(stack: &mut [u64], entry: extern "C" fn() -> !) -> u64 {
    let end = stack.as_mut_ptr_range().end as u64 & !0xf;
    let sp = end - 624;
    let words = 624 / 8;
    let base = (sp - stack.as_ptr() as u64) / 8;
    for i in 0..words {
        stack[(base + i) as usize] = 0;
    }
    // x30 (the link register `ret` jumps to) sits at offset 88.
    stack[(base + 11) as usize] = entry as usize as u64;
    sp
}
