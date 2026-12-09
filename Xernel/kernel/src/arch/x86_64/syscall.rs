//! x86_64 `syscall`/`sysret` fast-system-call support.
//!
//! User code enters the kernel with the `syscall` instruction:
//!   - syscall number in `rax`
//!   - arguments in `rdi, rsi, rdx, r10, r8, r9` (note: `r10`, not `rcx`,
//!     because `syscall` clobbers `rcx` with the return address)
//!   - return value in `rax`
//!
//! `syscall` itself saves the user RIP in `rcx` and RFLAGS in `r11`, masks
//! RFLAGS with `SFMASK`, and loads CS/SS from `STAR`. It does **not** switch
//! stacks — [`syscall_entry`] does that by hand via `swapgs` and a per-CPU
//! scratch area reachable through `gs`.

use core::arch::naked_asm;

use x86_64::registers::model_specific::{
    Efer, EferFlags, GsBase, KernelGsBase, LStar, SFMask, Star,
};
use x86_64::registers::rflags::RFlags;
use x86_64::VirtAddr;

use super::gdt;

/// Per-CPU scratch reachable via `gs` inside the syscall entry stub. Field
/// order is part of the ABI with the assembly below: `kernel_rsp` at offset 0,
/// `user_rsp` at offset 8. Do not reorder.
#[repr(C)]
struct PerCpu {
    kernel_rsp: u64,
    user_rsp: u64,
}

/// One per CPU (since 0.48); `KERNEL_GS_BASE` of each CPU points at its own.
static mut PERCPU: [PerCpu; crate::smp::MAX_CPUS] =
    [const { PerCpu { kernel_rsp: 0, user_rsp: 0 } }; crate::smp::MAX_CPUS];

/// This CPU's scratch area.
fn percpu() -> u64 {
    // SAFETY: only the address is taken.
    unsafe { core::ptr::addr_of!(PERCPU[super::cpu_id()]) as u64 }
}

const SYSCALL_STACK_SIZE: usize = 4096 * 5;
static mut SYSCALL_STACK: [u8; SYSCALL_STACK_SIZE] = [0; SYSCALL_STACK_SIZE];

/// Register frame the entry stub builds on the kernel stack. The field order
/// matches the `push`/`pop` sequence in [`syscall_entry`]; `&mut SyscallFrame`
/// is handed to [`dispatch`].
#[repr(C)]
pub struct SyscallFrame {
    pub r9: u64,
    pub r8: u64,
    pub r10: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rax: u64, // syscall number on entry, return value on exit
    pub rcx: u64, // user RIP (consumed by sysretq)
    pub r11: u64, // user RFLAGS (consumed by sysretq)
}

/// The syscall MSRs of this CPU; the bootstrap CPU also points its scratch
/// at the boot syscall stack (secondaries enter user mode only after the
/// scheduler set a process's kernel stack).
pub fn init() {
    init_msrs();
    // SAFETY: single-CPU bring-up; nothing reads PERCPU[0] yet.
    unsafe {
        let top = core::ptr::addr_of!(SYSCALL_STACK).cast::<u8>() as u64 + SYSCALL_STACK_SIZE as u64;
        PERCPU[0].kernel_rsp = top & !0xf;
    }
}

pub fn init_msrs() {
    // Enable the SYSCALL/SYSRET instructions.
    // SAFETY: setting SCE on a long-mode CPU is the documented way to turn on
    // syscall; we set the related MSRs immediately below.
    unsafe { Efer::update(|f| *f |= EferFlags::SYSTEM_CALL_EXTENSIONS) };

    let sel = gdt::selectors();
    // STAR encodes the segment selectors syscall/sysret load. Layout (see the
    // crate docs): SYSCALL CS = `syscall` field, SS = +8; SYSRET CS =
    // `sysret` + 16, SS = `sysret` + 8. Our GDT order makes this work out to:
    //   syscall = kernel_code, sysret = user_code - 16.
    let syscall_base = sel.kernel_code.0;
    let sysret_base = sel.user_code.0 - 16;
    // sysret derives SS from `sysret_base + 8`; that must be the user data
    // selector. If this trips, the GDT order in `gdt.rs` was changed.
    debug_assert_eq!(sysret_base + 8, sel.user_data.0, "GDT user seg order");
    // SAFETY: the selectors come straight from our loaded GDT and satisfy the
    // adjacency syscall/sysret require.
    unsafe { Star::write_raw(sysret_base, syscall_base) };

    // Entry point and the RFLAGS bits cleared on entry (mask interrupts and the
    // direction/trap flags while we transition).
    LStar::write(VirtAddr::new(syscall_entry as *const () as u64));
    SFMask::write(RFlags::INTERRUPT_FLAG | RFlags::DIRECTION_FLAG | RFlags::TRAP_FLAG);

    KernelGsBase::write(VirtAddr::new(percpu()));
}

/// Set the kernel stack the syscall entry switches to (per-process). `top` is
/// the top-of-stack address; it is 16-byte aligned for ABI correctness.
pub fn set_kernel_stack(top: u64) {
    // SAFETY: each CPU writes only its own PERCPU entry, read by its own entry
    // stub (with interrupts masked during scheduling), so there is no race.
    unsafe {
        PERCPU[super::cpu_id()].kernel_rsp = top & !0xf;
    }
}

/// Enter ring 3 at `entry` with `user_stack_top` as the user stack pointer.
/// Never returns to the caller.
///
/// # Safety
/// `entry` and `user_stack_top` must be valid, user-accessible mappings, and
/// the syscall MSRs must already be initialised via [`init`].
pub unsafe fn enter_user(entry: u64, user_stack_top: u64) -> ! {
    // Force the GS base into the canonical "running user" state: GS.base = 0
    // (user) and KERNEL_GS_BASE = &PERCPU (so the first `swapgs` on syscall
    // entry lands on the per-CPU scratch). This is reset on EVERY entry because
    // a syscall that never returns (e.g. `exit`, which switches to another
    // process) skips its closing `swapgs` and would otherwise leave GS.base
    // unbalanced — the next process's first `swapgs` would then give GS.base 0
    // and `mov gs:[8], rsp` would fault at address 0x8.
    // SAFETY: writing the GS-base MSRs is safe; we set both to known values.
    unsafe {
        GsBase::write(VirtAddr::new(0));
        KernelGsBase::write(VirtAddr::new(percpu()));
    }
    unsafe {
        core::arch::asm!(
            "mov rsp, {stack}",
            "sysretq",
            stack = in(reg) user_stack_top,
            in("rcx") entry,        // sysretq loads RIP from rcx
            in("r11") 0x202u64,     // sysretq loads RFLAGS from r11
            options(noreturn),
        )
    }
}

/// Like [`enter_user`], with `arg` in `rdi` — the first argument of a thread's
/// entry function (System V ABI).
///
/// # Safety
/// Same contract as [`enter_user`].
pub unsafe fn enter_user_arg(entry: u64, user_stack_top: u64, arg: u64) -> ! {
    // Same GS discipline as `enter_user` (see there).
    GsBase::write(VirtAddr::new(0));
    KernelGsBase::write(VirtAddr::new(percpu()));
    // SAFETY: drop to ring 3 at a user-mapped entry with a user stack.
    unsafe {
        core::arch::asm!(
            "mov rsp, {stack}",
            "sysretq",
            stack = in(reg) user_stack_top,
            in("rcx") entry,
            in("r11") 0x202u64,
            in("rdi") arg,
            options(noreturn),
        )
    }
}

/// Force the GS-base pair into the canonical **"inside the kernel"** state:
/// `GS.base = &PERCPU`, `KERNEL_GS_BASE = 0` — exactly what the entry stub's
/// closing `swapgs` expects to undo.
///
/// A CPU exception does *not* `swapgs`, so a handler entered from ring 3 runs
/// with the pair still in the "running user" state. That is harmless while the
/// handler only reads and panics, but a handler that kills the process and
/// switches to another one leaves the imbalance behind: the successor resumes
/// inside the syscall it was parked in and runs that syscall's closing
/// `swapgs`, which now moves the per-CPU pointer the wrong way. The next
/// `syscall` then swaps in `GS.base = 0` and `mov gs:[8], rsp` faults at
/// address 0x8 — in ring 0, taking the whole kernel down. This is the same
/// imbalance [`enter_user`] documents, reached from the other side.
pub fn gs_force_kernel() {
    // Both writes get known values; `enter_user` sets the mirror image of this.
    GsBase::write(VirtAddr::new(percpu()));
    KernelGsBase::write(VirtAddr::new(0));
}

/// CPUs that already reported a corrected GS state at a context switch.
static GS_REPORTED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// [`gs_force_kernel`] before resuming a context parked in the kernel; says
/// once per CPU when the state was wrong (the case that crashed 0.49 with
/// 4 CPUs: a secondary CPU still in the "user" state from its start).
pub fn gs_force_kernel_at_switch() {
    let want = percpu();
    if GsBase::read().as_u64() != want {
        let bit = 1u32 << super::cpu_id();
        if GS_REPORTED.fetch_or(bit, core::sync::atomic::Ordering::Relaxed) & bit == 0 {
            crate::println!("[smp] CPU {}: GS-Zustand vor dem Wechsel korrigiert", super::cpu_id());
        }
    }
    gs_force_kernel();
}

/// Assembly entry point installed in LSTAR. Switches to the kernel stack, saves
/// the user register frame, calls [`dispatch`], restores, and `sysretq`s back.
#[unsafe(naked)]
unsafe extern "C" fn syscall_entry() {
    naked_asm!(
        "swapgs",                 // GS.base -> per-CPU scratch
        "mov gs:[8], rsp",        // transiently stash user rsp in PERCPU
        "mov rsp, gs:[0]",        // rsp = PERCPU.kernel_rsp (this process's)
        // Persist the user rsp on THIS process's kernel stack, not in the shared
        // PERCPU field: a process can block in-kernel (e.g. a blocking recv)
        // while another process runs its own syscalls and overwrites gs:[8]. A
        // per-invocation copy on the kernel stack survives those context
        // switches; the global field is only a transient scratch above.
        "push qword ptr gs:[8]",  // user rsp (restored at exit via [rsp])
        "push r11",               // user RFLAGS
        "push rcx",               // user RIP
        "push rax",               // syscall nr (return value slot)
        "push rdi",
        "push rsi",
        "push rdx",
        "push r10",
        "push r8",
        "push r9",                // 10 pushes total -> rsp stays 16-aligned
        "mov rdi, rsp",           // &SyscallFrame (r9..r11; user rsp sits above)
        "call {dispatch}",
        "pop r9",
        "pop r8",
        "pop r10",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop rax",                // return value
        "pop rcx",                // user RIP
        "pop r11",                // user RFLAGS
        "mov rsp, [rsp]",         // restore user rsp from the kernel-stack copy
        "swapgs",
        "sysretq",
        dispatch = sym dispatch,
    )
}

extern "C" fn dispatch(frame: &mut SyscallFrame) {
    crate::smp::bkl_lock();
    let ret = crate::syscall::dispatch(
        frame.rax,
        [frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9],
    );
    frame.rax = ret;
    crate::process::leave_kernel();
}
