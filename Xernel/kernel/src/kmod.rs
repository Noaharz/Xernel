//! Kernel modules (since 0.56).
//!
//! Xernel is built from modules, and the build configuration (`xtask`,
//! `config/`) gives each one a position: `aus` (not there), `prozess` (its
//! own isolated process — the default) or `kern` (built into the kernel).
//! This file is the kernel's side of `kern`.
//!
//! A kernel module is the SAME code as its process form — written against
//! `xstd` — linked into the kernel image. It runs as a kernel thread: it has
//! a pid, its own capability space and a scheduler entry like any process,
//! so clients reach it through the same caps and the same protocol and
//! cannot tell where it runs. What changes:
//!
//! - Its "syscalls" are direct calls into [`crate::syscall::dispatch`]
//!   (`xabi` feature `kcall`): no trap, no change of privilege.
//! - It runs in kernel mode under the big kernel lock with interrupts off,
//!   like every other kernel code path, and is never preempted: it gives the
//!   CPU up when it blocks (`RECV`, `WAIT`, …) or yields.
//! - The kernel trusts its pointers. A bug in it is a kernel bug: it can
//!   read and write all kernel memory, and a fault or panic in it stops the
//!   whole system. That is the price of the position `kern`, and why it is
//!   never the default.
//!
//! Modules stand in for a boot image: `IMAGE_FIND("names.elf")` finds the
//! built-in one, and `SPAWN` of it starts the kernel thread. Userland needs
//! no change to use either position.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch;

/// A module built into this kernel.
pub struct Builtin {
    /// The module's name in the build configuration.
    pub name: &'static str,
    /// The boot image it stands in for (what `IMAGE_FIND` matches).
    pub image: &'static str,
    /// Its main function (the server loop).
    pub entry: fn() -> !,
}

/// Every module compiled into this kernel (cargo features `mod-<name>`,
/// chosen by `xtask` from the module configuration).
pub static BUILTINS: &[Builtin] = &[
    #[cfg(feature = "mod-names")]
    Builtin { name: "names", image: "names.elf", entry: names::serve },
];

/// Per CPU: does this CPU run a kernel module right now? Set whenever a
/// thread is made current; [`crate::syscall`] trusts a module's pointers.
static ACTIVE: [AtomicBool; crate::smp::MAX_CPUS] = [const { AtomicBool::new(false) }; crate::smp::MAX_CPUS];

pub fn set_active(on: bool) {
    ACTIVE[arch::cpu_id()].store(on, Ordering::Relaxed);
}

/// Is the current thread of this CPU a kernel module?
pub fn active() -> bool {
    ACTIVE[arch::cpu_id()].load(Ordering::Relaxed)
}

/// A module's syscall: straight into the dispatcher. The module already
/// holds the big kernel lock (it never leaves the kernel), so there is
/// nothing to take or give back — only a module killed meanwhile must not
/// return into its code.
#[no_mangle]
pub extern "Rust" fn __xernel_kcall(nr: u64, args: [u64; 6]) -> u64 {
    let r = crate::syscall::dispatch(nr, args);
    crate::process::retire_if_done();
    r
}

/// What an image index names.
pub enum Image {
    /// A boot module (an ELF the boot loader loaded).
    Elf(&'static [u8]),
    /// A module built into the kernel.
    Builtin(&'static Builtin),
}

/// Images: the boot modules in their stable order, then the kernel modules.
pub fn image_count() -> usize {
    arch::module_count() + BUILTINS.len()
}

pub fn image(i: usize) -> Option<Image> {
    let boot = arch::module_count();
    if i < boot {
        arch::module_by_index(i).map(Image::Elf)
    } else {
        BUILTINS.get(i - boot).map(Image::Builtin)
    }
}

pub fn image_name(i: usize) -> Option<&'static str> {
    let boot = arch::module_count();
    if i < boot {
        arch::module_name(i)
    } else {
        BUILTINS.get(i - boot).map(|b| b.image)
    }
}

/// The names of the built-in modules, comma-separated, into `out`; the
/// length (`SYSINFO_STR(3)`).
pub fn list(out: &mut [u8]) -> usize {
    let mut n = 0;
    for (i, b) in BUILTINS.iter().enumerate() {
        let sep: &[u8] = if i == 0 { b"" } else { b"," };
        for part in [sep, b.name.as_bytes()] {
            let k = part.len().min(out.len() - n);
            out[n..n + k].copy_from_slice(&part[..k]);
            n += k;
        }
    }
    n
}
