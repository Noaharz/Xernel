//! Syscall numbers — the `rax` value of every Xernel syscall.
//!
//! Part of the ABI: a number, once assigned, never changes meaning. Append
//! only. The kernel asserts at compile time that its own dispatch constants
//! match these (see `kernel/src/syscall.rs`), so this module cannot silently
//! drift from what the kernel actually implements. The prose contract for each
//! call lives in `docs/book/src/syscalls.md`.

pub const WRITE: u64 = 1;
pub const EXIT: u64 = 2;
pub const DEBUG: u64 = 3;
pub const GET_TICKS: u64 = 4;
pub const SYSINFO: u64 = 5;
pub const READ: u64 = 6;
pub const READ_NB: u64 = 7;
pub const SBRK: u64 = 8;
pub const FB_INFO: u64 = 9;
pub const GETPID: u64 = 10;
pub const YIELD: u64 = 11;
pub const PCI_READ: u64 = 12;
pub const IOMAP: u64 = 13;
pub const DMA_ALLOC: u64 = 14;
pub const PORT_IN: u64 = 15;
pub const PORT_OUT: u64 = 16;
pub const CAP_IDENTIFY: u64 = 17;
pub const SEND: u64 = 18;
pub const RECV: u64 = 19;
pub const SPAWN: u64 = 20;
pub const SIGNAL: u64 = 21;
pub const WAIT: u64 = 22;
pub const FRAME_ALLOC: u64 = 23;
pub const MAP_FRAME: u64 = 24;
pub const SPAWN_ENV: u64 = 25;
pub const GET_STATUS: u64 = 26;
pub const GETENVP: u64 = 27;
pub const LOG_READ: u64 = 28;
pub const KILL: u64 = 29;
pub const WAIT_PID: u64 = 30;
pub const CAP_GRANT: u64 = 31;
pub const CLOCK_NS: u64 = 32;
pub const SYSINFO_STR: u64 = 33;
pub const ENDPOINT_NEW: u64 = 34;
pub const FAULT_SET: u64 = 35;
pub const FAULT_INFO: u64 = 36;
pub const RESUME: u64 = 37;
pub const CAP_MINT: u64 = 38;
pub const RECV_BADGED: u64 = 39;
pub const CAP_MOVE: u64 = 40;
pub const CAP_DELETE: u64 = 41;
pub const CALL: u64 = 42;
pub const RECV_MSG: u64 = 43;
pub const REPLY: u64 = 44;
pub const UNTYPED_SPLIT: u64 = 45;
pub const IMAGE_FIND: u64 = 46;
pub const THREAD_CREATE: u64 = 47;
pub const THREAD_EXIT: u64 = 48;
pub const THREAD_JOIN: u64 = 49;
pub const SET_TLS: u64 = 50;
pub const WAIT_ON: u64 = 51;
pub const WAKE: u64 = 52;
pub const GETTID: u64 = 53;
pub const NOTIFICATION_NEW: u64 = 54;
pub const WAIT_TIMEOUT: u64 = 55;
pub const RECV_TIMEOUT: u64 = 56;
pub const EP_BIND: u64 = 57;
pub const CALL_TIMEOUT: u64 = 58;
pub const EP_STATUS: u64 = 59;
pub const IOPORT_DERIVE: u64 = 60;
pub const REALTIME: u64 = 61;
pub const REALTIME_SET: u64 = 62;
pub const SEND_TIMEOUT: u64 = 63;
pub const TOKEN_NEW: u64 = 64;
pub const TOKEN_STATUS: u64 = 65;
pub const IOMEM_DERIVE: u64 = 66;
pub const FRAME_PHYS: u64 = 67;
pub const PCI_COMMAND: u64 = 68;
pub const IRQ_ATTACH: u64 = 69;
pub const IRQ_ACK: u64 = 70;

/// OR into the `module` argument of `SPAWN`/`SPAWN_ENV`: create the child
/// suspended. It does not run until `RESUME` — so a parent can grant caps and
/// set a fault handler with no race against the child's first instruction.
pub const SPAWN_SUSPENDED: u64 = 1 << 63;

/// `proc_slot` value meaning "the calling process itself". Accepted only where
/// acting on yourself needs no authority: `FAULT_SET` (route MY faults).
pub const SELF: u64 = u64::MAX - 1;

/// The fault channel. When a process with a fault endpoint takes a fatal CPU
/// exception, the kernel kills it and sends ONE message to that endpoint:
/// word = `TAG | kind << 40 | pid`, carrying a `Process` capability for the
/// dead process. `FAULT_INFO` on that capability returns the details.
pub mod fault {
    /// Upper 16 bits of every fault message word.
    pub const TAG: u64 = 0xFA17 << 48;
    pub const TAG_MASK: u64 = 0xFFFF << 48;
    pub const PID_MASK: u64 = (1 << 40) - 1;

    /// Architecture-neutral fault kinds (`(word >> 40) & 0xFF`, `info[0]`).
    pub const PAGE_FAULT: u64 = 1;
    pub const PROTECTION: u64 = 2;
    pub const INVALID_OPCODE: u64 = 3;
    pub const ARITHMETIC: u64 = 4;
    pub const OTHER: u64 = 5;

    /// `FAULT_INFO` writes this many u64:
    /// `[kind, addr, ip, error_code, arch_vector]` — `addr` is the faulting
    /// data address for `PAGE_FAULT` (else 0), `ip` the instruction pointer.
    pub const INFO_WORDS: usize = 5;
}

/// Keys for `SYSINFO(which)`.
pub mod info {
    pub const RAM_TOTAL: u64 = 0;
    pub const RAM_USED: u64 = 1;
    pub const PAGE_SIZE: u64 = 2;
    /// CPUs present.
    pub const CPU_COUNT: u64 = 3;
    /// Length of one `GET_TICKS` tick in ns.
    pub const TICK_NS: u64 = 4;
    /// Resolution of `CLOCK_NS` in ns.
    pub const CLOCK_RES_NS: u64 = 5;
    /// Kernel objects alive right now (since 0.40) — what a leak check
    /// compares before and after: endpoints, notifications, frame objects
    /// (`FRAME_ALLOC`), and threads that have not ended.
    pub const LIVE_ENDPOINTS: u64 = 6;
    pub const LIVE_NOTIFICATIONS: u64 = 7;
    pub const FRAME_OBJECTS: u64 = 8;
    pub const LIVE_PROCESSES: u64 = 9;
    /// Bytes of kernel heap in use.
    pub const KERNEL_HEAP_USED: u64 = 10;
    /// Bytes the kernel heap spans (grows on demand since 0.43).
    pub const KERNEL_HEAP_SIZE: u64 = 11;
    /// CPUs that reached Xernel's code (since 0.47) — and run processes
    /// (since 0.48).
    pub const CPUS_ONLINE: u64 = 12;
    /// Index of the CPU the caller runs on right now (since 0.48; 0 is the
    /// bootstrap CPU). Only a snapshot: the thread may move at any moment.
    pub const CURRENT_CPU: u64 = 13;
    /// Interrupt handlers attached by drivers right now (since 0.53).
    pub const IRQ_HANDLERS: u64 = 14;
    /// Device interrupts taken since boot, all lines (since 0.53).
    pub const IRQS_TAKEN: u64 = 15;
}

/// Keys for `SYSINFO_STR(which, buf, len)`.
pub mod info_str {
    pub const VERSION: u64 = 0;
    pub const CPU_NAME: u64 = 1;
    /// The kernel command line from the boot loader (since 0.50.1), e.g.
    /// `net_drop=7`. Empty if none. Read-only, for any process.
    pub const CMDLINE: u64 = 2;
    /// The modules built into this kernel (since 0.56), comma-separated
    /// (`names`), or empty: which services run as part of the kernel
    /// instead of as their own process.
    pub const KERNEL_MODULES: u64 = 3;
}

/// Every syscall reports failure as this value in `rax`. The kernel gives no
/// reason code yet — callers learn *that* a call failed, not *why*.
pub const ERR: u64 = u64::MAX;
