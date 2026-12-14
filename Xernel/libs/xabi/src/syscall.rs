//! Raw syscall stubs.
//!
//! There is exactly one syscall in Xernel: `invoke(cap, method, args…)`.
//! Architecture-specific assembly stubs go here.

use crate::cap::CapPtr;

/// Method selector inside an invocation. Each capability type defines its own
/// method namespace.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Method(pub u32);

/// Raw, untyped invocation. Type-safe wrappers live in `xstd`.
///
/// # Safety
/// Caller must ensure that `cap` is a valid capability pointer in its own
/// CNode and that `method`/`args` form a legal invocation for the capability's
/// type. Misuse is contained by the kernel — it will return `InvalidCap` /
/// `BadOp` rather than crash — but the caller can still cause logical havoc.
#[inline]
pub unsafe fn invoke(_cap: CapPtr, _method: Method, _args: &[u64]) -> i64 {
    // Phase 2 — replace with arch-specific syscall instruction.
    -1
}

/// The real `syscall` instruction for today's numbered ABI (`rax` = number from
/// [`crate::nr`], arguments in `rdi, rsi, rdx, r10, r8, r9`, result in `rax`).
///
/// These are the only place outside the kernel where the trap itself is
/// written; `xstd` and `xlibc` build on them instead of each carrying its own
/// inline assembly.
#[cfg(all(target_arch = "x86_64", not(feature = "kcall")))]
pub mod raw {
    use core::arch::asm;

    /// Issue a syscall with up to six arguments (unused ones may be 0).
    ///
    /// # Safety
    /// Pointer arguments must satisfy the contract of syscall `nr` in
    /// `docs/book/src/syscalls.md`. The kernel validates every user pointer
    /// against the page tables, so a bad pointer yields `nr::ERR` rather than
    /// memory corruption — but a *valid* pointer to the wrong buffer is still
    /// the caller's bug.
    #[inline]
    pub unsafe fn syscall6(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64) -> u64 {
        let ret: u64;
        // SAFETY: Xernel syscall ABI; `syscall` clobbers rcx (return RIP) and
        // r11 (RFLAGS). The kernel switches to its own stack, so ours is not
        // touched beyond what the caller's pointers grant.
        unsafe {
            asm!("syscall",
                 inlateout("rax") nr => ret,
                 in("rdi") a1, in("rsi") a2, in("rdx") a3,
                 in("r10") a4, in("r8") a5, in("r9") a6,
                 lateout("rcx") _, lateout("r11") _,
                 options(nostack));
        }
        ret
    }

    /// Three-argument form — enough for almost every Xernel syscall.
    ///
    /// # Safety
    /// See [`syscall6`].
    #[inline]
    pub unsafe fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
        // SAFETY: forwarded contract.
        unsafe { syscall6(nr, a1, a2, a3, 0, 0, 0) }
    }
}

/// AArch64: `svc #0`, number in `x8`, arguments in `x0..x5`, result in `x0`.
#[cfg(all(target_arch = "aarch64", not(feature = "kcall")))]
pub mod raw {
    use core::arch::asm;

    /// Issue a syscall with up to six arguments (unused ones may be 0).
    ///
    /// # Safety
    /// See the x86_64 variant: pointer arguments must satisfy the contract
    /// of syscall `nr`.
    #[inline]
    pub unsafe fn syscall6(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64) -> u64 {
        let ret: u64;
        // SAFETY: Xernel syscall ABI on AArch64; the kernel preserves every
        // register except x0.
        unsafe {
            asm!("svc #0",
                 in("x8") nr,
                 inlateout("x0") a1 => ret, in("x1") a2, in("x2") a3,
                 in("x3") a4, in("x4") a5, in("x5") a6,
                 options(nostack));
        }
        ret
    }

    /// Three-argument form.
    ///
    /// # Safety
    /// See [`syscall6`].
    #[inline]
    pub unsafe fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
        // SAFETY: forwarded contract.
        unsafe { syscall6(nr, a1, a2, a3, 0, 0, 0) }
    }
}

/// Kernel modules (since 0.56): code built INTO the kernel (`xtask` position
/// `kern`) uses the same `xstd` as a process, but a "syscall" is a direct
/// call into the kernel's dispatcher — no trap, no change of privilege. The
/// kernel defines `__xernel_kcall` (`kernel/src/kmod.rs`).
#[cfg(feature = "kcall")]
pub mod raw {
    extern "Rust" {
        fn __xernel_kcall(nr: u64, args: [u64; 6]) -> u64;
    }

    /// Call the kernel's syscall dispatcher directly.
    ///
    /// # Safety
    /// Same contract as the trapping variant; the kernel trusts a module's
    /// pointers (it is part of the kernel), so a wrong one is a kernel bug.
    #[inline]
    pub unsafe fn syscall6(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64) -> u64 {
        // SAFETY: defined by the kernel this module is linked into.
        unsafe { __xernel_kcall(nr, [a1, a2, a3, a4, a5, a6]) }
    }

    /// Three-argument form.
    ///
    /// # Safety
    /// See [`syscall6`].
    #[inline]
    pub unsafe fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
        // SAFETY: forwarded contract.
        unsafe { syscall6(nr, a1, a2, a3, 0, 0, 0) }
    }
}
