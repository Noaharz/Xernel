//! Capability type definitions shared between kernel and userspace.

/// Index into a CNode. Opaque from userspace; the kernel interprets the bits.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CapPtr(pub u64);

impl CapPtr {
    pub const NULL: Self = Self(0);
}

/// Tag describing what kind of object a capability refers to. The numeric
/// values are part of the ABI — never reorder, only append.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CapType {
    Null = 0,
    Untyped = 1,
    CNode = 2,
    Frame = 3,
    PageTable = 4,
    Thread = 5,
    VSpace = 6,
    Endpoint = 7,
    Notification = 8,
    IrqHandler = 9,
    IoPort = 10,
    IoMem = 11,
    /// Authority over one process: kill it, read its log, wait for its exit,
    /// and grant capabilities into its CSpace. Handed to the parent by `SPAWN`.
    Process = 12,
    /// One-shot right to answer a `CALL` (handed out by `RECV_MSG`, consumed
    /// by `REPLY`).
    Reply = 13,
    /// Right to set the wall clock (`REALTIME_SET`, since 0.45). The root
    /// starts with it in [`ROOT_CLOCK_SLOT`]; reading the clock needs nothing.
    Clock = 14,
    /// A process's sign of life (since 0.50): names one process and grants
    /// nothing but the question "has it ended?" (`TOKEN_STATUS`). Anyone can
    /// make one of themselves (`TOKEN_NEW`, no budget) and hand it to a
    /// server, which then notices when its client dies — by crash or `KILL`
    /// too, not only by an orderly goodbye.
    Token = 15,
}

/// Where the root (pid 0) finds its `Clock` capability.
pub const ROOT_CLOCK_SLOT: u64 = 63;
