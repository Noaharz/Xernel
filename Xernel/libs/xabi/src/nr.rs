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

/// Keys for `SYSINFO(which)`.
pub mod info {
    pub const RAM_TOTAL: u64 = 0;
    pub const RAM_USED: u64 = 1;
    pub const PAGE_SIZE: u64 = 2;
    /// CPUs present (Xernel schedules on one of them today).
    pub const CPU_COUNT: u64 = 3;
    /// Length of one `GET_TICKS` tick in ns.
    pub const TICK_NS: u64 = 4;
    /// Resolution of `CLOCK_NS` in ns.
    pub const CLOCK_RES_NS: u64 = 5;
}

/// Keys for `SYSINFO_STR(which, buf, len)`.
pub mod info_str {
    pub const VERSION: u64 = 0;
    pub const CPU_NAME: u64 = 1;
}

/// Every syscall reports failure as this value in `rax`. The kernel gives no
/// reason code yet — callers learn *that* a call failed, not *why*.
pub const ERR: u64 = u64::MAX;
