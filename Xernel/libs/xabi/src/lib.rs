#![no_std]

//! Xernel ABI.
//!
//! This crate is the single source of truth for the binary contract between
//! kernel and userspace. It is **explicitly not** Linux-shaped: every
//! interaction with the kernel is a capability invocation.
//!
//! Both the kernel and user-space libraries (`xstd`, `xlibc`, drivers, …)
//! depend on this crate. Nothing here may pull in `std` or platform-specific
//! crates.

pub mod cap;
pub mod errno;
pub mod nr;
pub mod syscall;

/// `sp % 16` at the first instruction of a program or thread entry: what the
/// architecture's calling convention leaves after a call. x86_64: the `call`
/// pushed a return address (8); AArch64: `bl` keeps `sp` 16-aligned (0). The
/// kernel sets up main stacks with it and checks `THREAD_CREATE` against it.
#[cfg(target_arch = "x86_64")]
pub const ENTRY_SP_MOD16: u64 = 8;
#[cfg(not(target_arch = "x86_64"))]
pub const ENTRY_SP_MOD16: u64 = 0;

/// IPC message layout shared by `CALL`, `RECV_MSG` and `REPLY`.
pub mod ipc {
    /// Inline payload bytes per message.
    pub const MSG_DATA: usize = 104;

    /// One message as user space sees it (128 bytes). `badge` is filled in by
    /// the kernel on receive (the sender's cap badge) and ignored on send.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Msg {
        pub word: u64,
        pub badge: u64,
        pub len: u64,
        pub data: [u8; MSG_DATA],
    }

    impl Msg {
        pub const fn new(word: u64) -> Self {
            Self { word, badge: 0, len: 0, data: [0; MSG_DATA] }
        }

        /// Message with `bytes` as payload (truncated to MSG_DATA).
        pub fn with_data(word: u64, bytes: &[u8]) -> Self {
            let mut m = Self::new(word);
            let n = bytes.len().min(MSG_DATA);
            m.data[..n].copy_from_slice(&bytes[..n]);
            m.len = n as u64;
            m
        }

        pub fn payload(&self) -> &[u8] {
            &self.data[..(self.len as usize).min(MSG_DATA)]
        }
    }

    /// Size of [`Msg`] in bytes.
    pub const MSG_BYTES: usize = core::mem::size_of::<Msg>();
}
