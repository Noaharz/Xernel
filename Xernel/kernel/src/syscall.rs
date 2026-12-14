//! Syscall dispatch — the kernel side of the user/kernel boundary.
//!
//! The architecture layer (`arch::*::syscall`) handles the `syscall`
//! instruction, stack switch and register frame, then calls [`dispatch`] with
//! the syscall number and six argument registers. The eventual model is "every
//! syscall is a capability invocation" (`invoke(cap, method, args)`); this fixed
//! set is the bring-up ABI that lets a real first program run.
//!
//! Calling convention (matches the entry stub): number in `rax`, arguments in
//! `rdi, rsi, rdx, r10, r8, r9`, return value in `rax`.

use alloc::string::String;

use spin::Mutex;

use crate::cap::CapEntry;

use crate::{arch, mm::frame, println};

/// Next free virtual address for device-MMIO mappings (`SYS_IOMAP`). Each
/// process maps into its OWN address space at the returned address, so a single
/// monotonically increasing allocator across processes is fine (the same VA in
/// different address spaces does not collide).
static NEXT_MMIO_VA: Mutex<u64> = Mutex::new(0x5000_0000);
const MMIO_REGION_END: u64 = 0x6000_0000;
const PAGE: u64 = 4096;

/// Write `len` bytes from user address `ptr` to a console fd (1=stdout,
/// 2=stderr; both go to the serial console). Args: fd, ptr, len. Returns the
/// number of bytes written, or `u64::MAX` on a bad buffer.
pub const SYS_WRITE: u64 = 1;
/// Terminate the current program with the exit code in argument 0.
pub const SYS_EXIT: u64 = 2;
/// Print argument 0 as a hex value (register-level debugging aid).
pub const SYS_DEBUG: u64 = 3;
/// Return the number of timer ticks since boot (a coarse uptime/clock).
pub const SYS_GET_TICKS: u64 = 4;
/// Query a system property. Arg 0 selects: 0 = total RAM bytes, 1 = used RAM
/// bytes, 2 = frame size. Returns the value, or `u64::MAX` for unknown keys.
pub const SYS_SYSINFO: u64 = 5;
/// Read keyboard input into a user buffer, blocking until at least one byte is
/// available. Args: fd, ptr, len. Returns the number of bytes read, or
/// `u64::MAX` on a bad buffer.
pub const SYS_READ: u64 = 6;
/// Like [`SYS_READ`] but never blocks: returns immediately with the bytes that
/// were already buffered (possibly 0). Args: fd, ptr, len.
pub const SYS_READ_NB: u64 = 7;
/// Adjust the program break by a signed `delta` (Unix `sbrk`). Arg 0 is the
/// delta in bytes (reinterpreted as i64). Returns the PREVIOUS break address,
/// or `u64::MAX` on failure. `delta == 0` queries the current break.
pub const SYS_SBRK: u64 = 8;
/// Query the framebuffer and map it into user space. Arg 0 is a pointer to a
/// `[u64; 5]` the kernel fills with `[addr, width, height, pitch, bpp]`.
/// Returns 0 on success, `u64::MAX` if there is no framebuffer or a bad buffer.
pub const SYS_FB_INFO: u64 = 9;
/// Return the current process's PID.
pub const SYS_GETPID: u64 = 10;
/// Voluntarily yield the CPU to another ready process. Returns 0.
pub const SYS_YIELD: u64 = 11;
/// Read a 32-bit PCI config dword. Args: bus, dev, func, offset. Returns the
/// dword. Lets a user-space driver discover PCI devices (privileged port I/O is
/// done by the kernel on its behalf).
pub const SYS_PCI_READ: u64 = 12;
/// Map device MMIO into the calling process. Args: phys, len. Returns the user
/// virtual address the region is mapped at (uncached), or `u64::MAX` on failure.
/// Lets a user-space driver reach a device's memory-mapped registers (e.g. a
/// PCI BAR).
pub const SYS_IOMAP: u64 = 13;
/// Allocate a physically-contiguous, zeroed DMA buffer and map it into the
/// caller. Args: len, out_ptr (pointer to a `[u64; 2]` the kernel fills with
/// `[user_vaddr, phys_addr]`). Returns 0 on success, `u64::MAX` on failure (or
/// if the allocation exceeds the caller's `Untyped` budget). The phys address is
/// what a device is told to DMA to/from.
pub const SYS_DMA_ALLOC: u64 = 14;
/// Read an I/O port. Args: port, size (1/2/4). Returns the value. For
/// user-space drivers of legacy (I/O-BAR) devices.
pub const SYS_PORT_IN: u64 = 15;
/// Write an I/O port. Args: port, size (1/2/4), value. Returns 0.
pub const SYS_PORT_OUT: u64 = 16;
/// Identify the capability in one of the caller's own CNode slots. Args: slot,
/// out_ptr (pointer to a `[u64; 3]` the kernel fills with `[type, a, b]`, a
/// normalized view — see `CapEntry::describe`). Returns 0 on success, `u64::MAX`
/// if the slot is empty or out of range. Lets a process enumerate the authority
/// it holds.
pub const SYS_CAP_IDENTIFY: u64 = 17;
/// Send a message over an endpoint. Args: ep_slot (CNode slot holding an
/// `Endpoint` cap), word, cap_slot (CNode slot whose capability to grant the
/// receiver, or `u64::MAX` for none). Non-blocking. Returns 0, or `u64::MAX` if
/// the endpoint cap is missing or `cap_slot` names no capability.
pub const SYS_SEND: u64 = 18;
/// Receive a message from an endpoint, blocking until one arrives. Args: ep_slot
/// (CNode slot holding an `Endpoint` cap), out_ptr (pointer to a `u64` for the
/// message word), dst_slot (CNode slot to install a granted capability into, or
/// `u64::MAX` to discard any). Returns 0, or `u64::MAX` on a missing endpoint
/// cap / bad buffer / occupied destination slot.
pub const SYS_RECV: u64 = 19;
/// Spawn a new process. Arg 0 selects the program image (today only the boot
/// init image, index 0, exists); arg 1 is the caller's CNode slot to receive the
/// child's `Process` capability (`u64::MAX` = no handle wanted). The newcomer
/// starts in a fresh address space with a freshly seeded capability space and is
/// scheduled as ready. Returns the new PID, or `u64::MAX` on failure. The kernel
/// boots only the root; every other process is created this way.
pub const SYS_SPAWN: u64 = 20;
/// Signal a notification: OR `bits` (arg 1) into the notification named by the
/// `Notification` cap in `notif_slot` (arg 0). Non-blocking, never loses bits.
/// Returns 0, or `u64::MAX` if the slot holds no notification capability. The
/// async readiness primitive — a service signals readiness, a waiter wakes.
pub const SYS_SIGNAL: u64 = 21;
/// Wait on a notification: block (by yielding) until the notification named by
/// the `Notification` cap in `notif_slot` (arg 0) has non-zero bits, then return
/// those bits and clear them. Returns the bits (always non-zero on success), or
/// 0 if the slot holds no notification capability. One wait can cover many
/// readiness sources (each sets its own bit) — the `epoll`/`kqueue` shape.
pub const SYS_WAIT: u64 = 22;
/// Allocate a physically-contiguous, zeroed run of `pages` (arg 0) 4 KiB frames,
/// map it into the caller (cached, RW, NX), install a `Frame` capability naming
/// it into CNode slot `cap_slot` (arg 1), and write the mapped user virtual
/// address to `out_ptr` (arg 2). Returns 0 on success, or `u64::MAX` on failure
/// (or if the allocation exceeds the caller's `Untyped` budget). The Frame cap
/// can then be GRANTED over an endpoint; whoever receives it and maps it (via
/// `SYS_MAP_FRAME`) shares the very same physical memory — the bulk-data path.
pub const SYS_FRAME_ALLOC: u64 = 23;
/// Map a frame named by the `Frame` capability in CNode slot `cap_slot` (arg 0)
/// into the caller's address space (cached, RW, NX) and write the mapped user
/// virtual address to `out_ptr` (arg 1). Returns 0 on success, `u64::MAX` if the
/// slot holds no Frame cap or mapping fails. This is the receiving half of
/// shared memory: two processes that both map the same delegated Frame cap see
/// the same RAM.
pub const SYS_MAP_FRAME: u64 = 24;
/// Spawn a new process with environment variables. Like `SPAWN`: arg 1 is a
/// pointer to the environment buffer in the caller's address space, arg 2 its
/// length in bytes, arg 3 the slot for the child's `Process` capability. The
/// kernel copies the env data into the child's heap; the child retrieves the
/// pointer via `SYS_GETENVP`. Returns the new PID, or `u64::MAX` on failure.
pub const SYS_SPAWN_ENV: u64 = 25;
/// Query the state of the process named by the `Process` capability in slot
/// `args[0]`. Returns:
///   0 = running (Ready or Blocked),
///   1 = exited (Done),
///   `u64::MAX` = no `Process` capability in that slot.
pub const SYS_GET_STATUS: u64 = 26;
/// Return the environment pointer and length for the current process. Writes
/// `[envp_user, envp_len]` (2 × u64) to `out_ptr` (arg 0). Returns 0 on
/// success, `u64::MAX` if no environment was set or the buffer is bad.
pub const SYS_GETENVP: u64 = 27;
/// Read and drain up to `args[2]` bytes from the log ring buffer of the process
/// named by the `Process` capability in slot `args[0]`, into user pointer
/// `args[1]`. Returns bytes copied, `u64::MAX` without the capability.
pub const SYS_LOG_READ: u64 = 28;
/// Send a signal to the process named by the `Process` capability in slot
/// `args[0]`. `args[1]` = signal (15 = SIGTERM, 9 = SIGKILL). Returns 0 on
/// success, `u64::MAX` on error or without the capability.
pub const SYS_KILL: u64 = 29;
/// Block until the process named by the `Process` capability in slot `args[0]`
/// has exited, then return its exit code. `u64::MAX` without the capability or
/// if the target is the caller itself.
pub const SYS_WAIT_PID: u64 = 30;
/// Copy one of the caller's capabilities into another process's CSpace:
/// `args[0]` = slot holding a `Process` capability for the target, `args[1]` =
/// the caller's slot to copy FROM, `args[2]` = the slot in the target to copy
/// INTO. Returns 0 on success, `u64::MAX` otherwise.
///
/// This is what makes a spawned program useful. `seed_caps` gives a newcomer
/// only the shared endpoint pair; every further authority — a frame, a device
/// range, a handle on a third process — has to be delegated deliberately, and
/// this is the delegation that does not require the child to be running yet.
pub const SYS_CAP_GRANT: u64 = 31;
/// `CLOCK_NS() -> ns` — monotonic nanoseconds since the timer started at boot,
/// measured against a reference clock (x86_64: the 8254 PIT). Never decreases.
/// `u64::MAX` if this machine's clock could not be calibrated.
pub const SYS_CLOCK_NS: u64 = 32;
/// `SYSINFO_STR(which, buf, len) -> full_len` — copy a text fact about the
/// system into `buf` (truncated to `len`, not NUL-terminated) and return its
/// full length. `which`: 0 = kernel version ("Xernel 0.31.0 x86_64"),
/// 1 = CPU name. `u64::MAX` for an unknown key or a bad buffer.
pub const SYS_SYSINFO_STR: u64 = 33;
/// `ENDPOINT_NEW(dst_slot) -> 0` — create a fresh IPC endpoint and put an
/// `Endpoint` cap for it into `dst_slot`. **Gated:** charges `ENDPOINT_COST`
/// bytes against the caller's `Untyped` budget (kernel memory is authority too).
pub const SYS_ENDPOINT_NEW: u64 = 34;
/// `FAULT_SET(proc_slot, ep_slot) -> 0` — route fatal faults of the process
/// named by the `Process` cap in `proc_slot` (or of the caller itself with
/// `xabi::nr::SELF`) to the endpoint in `ep_slot` (`u64::MAX` = stop
/// reporting). **Gated** on both caps (no Process cap needed for SELF).
pub const SYS_FAULT_SET: u64 = 35;
/// `FAULT_INFO(proc_slot, out_ptr) -> 0` — write `[kind, addr, ip, error_code,
/// vector]` (5×u64) about the fault that killed the process in `proc_slot`.
/// `u64::MAX` if it did not die of a fault. **Gated** on the `Process` cap.
pub const SYS_FAULT_INFO: u64 = 36;
/// `RESUME(proc_slot) -> 0` — start a child created with `SPAWN_SUSPENDED`.
/// **Gated** on the `Process` cap.
pub const SYS_RESUME: u64 = 37;
/// `CAP_MINT(src_slot, dst_slot, badge) -> 0` — copy the **unbadged**
/// `Endpoint` cap in `src_slot` into `dst_slot` with a fixed, non-zero badge.
/// Whoever sends through the copy is identified by that badge on the receiving
/// side; the holder cannot change it. A badged cap cannot be re-minted.
pub const SYS_CAP_MINT: u64 = 38;
/// `RECV_BADGED(ep_slot, out_ptr, dst_slot) -> 0` — like `RECV`, but writes
/// `[word, badge]` (2×u64): the badge of the cap the sender used (0 = unbadged).
pub const SYS_RECV_BADGED: u64 = 39;
/// `CAP_MOVE(src_slot, dst_slot) -> 0` — move a capability within the caller's
/// own CSpace (`dst_slot` must be free). Lets a server receive a cap into a
/// scratch slot first and file it once it knows whose it is.
pub const SYS_CAP_MOVE: u64 = 40;
/// `CAP_DELETE(slot) -> 0` — drop the capability in one of the caller's slots.
/// Only this copy goes; copies elsewhere are untouched (no revocation yet).
pub const SYS_CAP_DELETE: u64 = 41;
/// `CALL(ep_slot, msg_ptr, cap_slot, recv_slot) -> 0` — send the message at
/// `msg_ptr` (`xabi::ipc::Msg`: word + up to 104 bytes, + the cap in
/// `cap_slot` unless `u64::MAX`) and block until the receiver `REPLY`s. The
/// reply overwrites the message; a cap in the reply lands in `recv_slot`.
/// A reply word of `u64::MAX` with no payload means "nobody could answer".
pub const SYS_CALL: u64 = 42;
/// `RECV_MSG(ep_slot, msg_ptr, dst_slot, reply_slot) -> 0` — block for one
/// message; write it (with the sender's badge) to `msg_ptr`, put a granted cap
/// into `dst_slot` and — if the sender is waiting in `CALL` — a one-shot
/// `Reply` cap into `reply_slot`. Both slots must be free (or `u64::MAX`).
pub const SYS_RECV_MSG: u64 = 43;
/// `REPLY(reply_slot, msg_ptr, cap_slot) -> 0` — answer the call named by the
/// `Reply` cap in `reply_slot` (the cap is consumed) with the message at
/// `msg_ptr` and optionally the cap in `cap_slot`.
pub const SYS_REPLY: u64 = 44;
/// `UNTYPED_SPLIT(src_slot, dst_slot, bytes) -> 0` — move `bytes` of budget
/// from the `Untyped` cap in `src_slot` into a new `Untyped` cap in `dst_slot`.
/// The only way to pass budget on: `SEND`/`CAP_GRANT` refuse `Untyped`, because
/// a copy would double it.
pub const SYS_UNTYPED_SPLIT: u64 = 45;
/// `IMAGE_FIND(name_ptr, len) -> index` — boot-image index of the module
/// called `name` (e.g. "vfs.elf"), for `SPAWN`. `u64::MAX` if there is none.
pub const SYS_IMAGE_FIND: u64 = 46;
/// `THREAD_CREATE(entry, stack_top, arg) -> tid` — a new thread in the
/// caller's process (shared address space, caps, heap), starting at `entry`
/// with `sp = stack_top` and `arg` in the first argument register. `stack_top
/// % 16` must be `xabi::ENTRY_SP_MOD16` (x86_64: 8, AArch64: 0) —
/// the System V state at a function's first instruction (as after a `call`),
/// the same as for a process entry. At most 16 live threads.
pub const SYS_THREAD_CREATE: u64 = 47;
/// `THREAD_EXIT(code)` — end the calling thread. The main thread may not (it
/// ends the process with `EXIT`, which stops every thread): `u64::MAX`.
pub const SYS_THREAD_EXIT: u64 = 48;
/// `THREAD_JOIN(tid) -> code` — wait for a thread of the own process.
pub const SYS_THREAD_JOIN: u64 = 49;
/// `SET_TLS(base) -> 0` — set the calling thread's thread pointer (FS base).
pub const SYS_SET_TLS: u64 = 50;
/// `WAIT_ON(addr, expected, timeout_ns) -> 0 | 1 | 2` — if the u32 at `addr`
/// still equals `expected`, sleep until `WAKE(addr)` (0) or until `timeout_ns`
/// passed (1; `u64::MAX` = no limit). 2 = the value differed (no sleep).
/// The futex primitive: locks, condition variables, timed waits are built on it.
pub const SYS_WAIT_ON: u64 = 51;
/// `WAKE(addr, n) -> woken` — wake up to `n` threads in `WAIT_ON(addr)` of the
/// caller's address space.
pub const SYS_WAKE: u64 = 52;
/// `GETTID() -> tid` — the calling thread's id (`GETPID` is the process's).
pub const SYS_GETTID: u64 = 53;
/// `NOTIFICATION_NEW(dst_slot) -> 0` — create a notification (no bits set)
/// and put a `Notification` cap for it into `dst_slot`. **Gated:** charges
/// `NOTIFICATION_COST` bytes against the caller's `Untyped`.
pub const SYS_NOTIFICATION_NEW: u64 = 54;
/// `WAIT_TIMEOUT(notif_slot, timeout_ns) -> bits` — like `WAIT`, but gives up
/// after `timeout_ns` (`u64::MAX` = never, 0 = just look): then 0.
/// `u64::MAX` = no notification cap in the slot.
pub const SYS_WAIT_TIMEOUT: u64 = 55;
/// `RECV_TIMEOUT(ep_slot, msg_ptr, dst_slot, reply_slot, timeout_ns) -> 0 | 1`
/// — `RECV_MSG` with a time limit: 0 = a message was received, 1 = none came
/// in `timeout_ns` (`u64::MAX` = never give up, 0 = just look). Nothing is
/// taken from the queue on a timeout.
pub const SYS_RECV_TIMEOUT: u64 = 56;
/// `EP_BIND(ep_slot, notif_slot, bits) -> 0` — from now on every message
/// arriving at the endpoint also signals `bits` on the notification (one
/// `WAIT` then covers many endpoints: `poll`). Already queued messages signal
/// at once. `notif_slot = u64::MAX` unbinds. An endpoint has at most one
/// binding; a new bind replaces the old.
pub const SYS_EP_BIND: u64 = 57;
/// `CALL_TIMEOUT(ep_slot, msg_ptr, cap_slot, recv_slot, timeout_ns) -> 0 | 1
/// | 2` — `CALL` with a time limit (`u64::MAX` = none). 0 = answered, 1 =
/// no answer in time (a request no receiver took yet is withdrawn; one
/// already taken may still be acted on — its late reply is dropped), 2 =
/// nobody will answer: the endpoint is dead, or the receiver died or could
/// not reply (the message then holds word `u64::MAX`). `CALL` = no limit.
pub const SYS_CALL_TIMEOUT: u64 = 58;
/// `EP_STATUS(ep_slot) -> 0 | 1` — 1 if the endpoint is dead: the process
/// that created it (`ENDPOINT_NEW`) has ended. Lets a registry drop stale
/// entries. `u64::MAX` = no endpoint cap in the slot.
pub const SYS_EP_STATUS: u64 = 59;
/// `IOPORT_DERIVE(src_slot, dst_slot, base, count)`: a new `IoPort` cap for a
/// sub-range of the one in `src_slot` — so a parent hands a driver exactly its
/// device's registers, not the whole I/O window. Least privilege for ports.
pub const SYS_IOPORT_DERIVE: u64 = 60;
/// `REALTIME() -> ns` — nanoseconds since 1970-01-01 UTC (the wall clock,
/// since 0.45); `u64::MAX` if unknown. Needs no authority: everyone may read
/// the time. Follows the monotonic clock between settings.
pub const SYS_REALTIME: u64 = 61;
/// `REALTIME_SET(clock_slot, ns) -> 0` — set the wall clock. Gated by a
/// `Clock` capability in `clock_slot` (the root has one in slot 63).
pub const SYS_REALTIME_SET: u64 = 62;
/// `SEND_TIMEOUT(ep_slot, word, cap_slot, timeout_ns) -> 0 | 1` — `SEND`
/// with a limit on how long to wait for room (since 0.46): 1 = the queue
/// stayed full (nothing sent). `0` = just try, `u64::MAX` = forever.
pub const SYS_SEND_TIMEOUT: u64 = 63;

/// `TOKEN_NEW(dst_slot) -> 0` — a `Token` cap naming the caller into
/// `dst_slot` (since 0.50). Free: no kernel object, no budget.
pub const SYS_TOKEN_NEW: u64 = 64;

/// `TOKEN_STATUS(slot) -> 0 | 1` — has the process behind the `Token` cap
/// in `slot` ended (1) or does it live (0)? Pids are never reused, so the
/// answer cannot be about a successor.
pub const SYS_TOKEN_STATUS: u64 = 65;

/// `IOMEM_DERIVE(src_slot, dst_slot, base, len) -> 0` — a new `IoMem` cap
/// for a page-aligned sub-range of the one in `src_slot` (since 0.51): the
/// MMIO counterpart of `IOPORT_DERIVE`. A parent hands a driver exactly its
/// device's register BAR, not the whole PCI memory window.
pub const SYS_IOMEM_DERIVE: u64 = 66;

/// `FRAME_PHYS(frame_slot) -> phys` — the physical address of the memory
/// named by the `Frame` cap in `frame_slot` (since 0.51). Only for processes
/// that hold device authority (an `IoMem` or `IoPort` cap): a driver can then
/// let its device read a frame it shares with clients (zero-copy). Without a
/// device a physical address is of no use, only a leak of the memory layout.
pub const SYS_FRAME_PHYS: u64 = 67;

/// `PCI_COMMAND(bus, dev, func, bits) -> old` — set bits 0..2 of the PCI
/// command register (I/O decoding, memory decoding, bus master) of a device
/// to `bits` (since 0.51). Allowed only if the caller's caps already cover
/// one of the device's BARs: who may drive a device may switch it on and
/// off. All other config space stays read-only to user space — a free
/// config write could move a BAR over RAM. Returns the old command value.
pub const SYS_PCI_COMMAND: u64 = 68;

/// `IRQ_ATTACH(bus, dev, func, notif_slot, bits, dst_slot) -> line` — attach
/// the interrupt line of a PCI device to the `Notification` in `notif_slot`
/// (since 0.53): when it fires, `bits` are signalled. Allowed, like
/// `PCI_COMMAND`, only if the caller's caps cover one of the device's BARs.
/// Installs an `IrqHandler` cap in `dst_slot`; returns the hardware line
/// (GSI on x86, INTID on Arm). The line stays masked after each interrupt
/// until every handler on it has called `IRQ_ACK`.
pub const SYS_IRQ_ATTACH: u64 = 69;

/// `IRQ_ACK(handler_slot) -> 0` — the device behind the `IrqHandler` cap
/// has been served (it lowered its line): unmask the line once all its
/// handlers have acknowledged (since 0.53).
pub const SYS_IRQ_ACK: u64 = 70;

// The numbers above are the ABI. `xabi::nr` is the copy user-space libraries
// (`xstd`, `xlibc`) build against; this block makes the two impossible to let
// drift apart — a mismatch is a compile error, not a wrong syscall at runtime.
const _: () = {
    use xabi::nr;
    assert!(SYS_WRITE == nr::WRITE && SYS_EXIT == nr::EXIT && SYS_DEBUG == nr::DEBUG);
    assert!(SYS_GET_TICKS == nr::GET_TICKS && SYS_SYSINFO == nr::SYSINFO);
    assert!(SYS_READ == nr::READ && SYS_READ_NB == nr::READ_NB && SYS_SBRK == nr::SBRK);
    assert!(SYS_FB_INFO == nr::FB_INFO && SYS_GETPID == nr::GETPID && SYS_YIELD == nr::YIELD);
    assert!(SYS_PCI_READ == nr::PCI_READ && SYS_IOMAP == nr::IOMAP);
    assert!(SYS_DMA_ALLOC == nr::DMA_ALLOC && SYS_PORT_IN == nr::PORT_IN);
    assert!(SYS_PORT_OUT == nr::PORT_OUT && SYS_CAP_IDENTIFY == nr::CAP_IDENTIFY);
    assert!(SYS_SEND == nr::SEND && SYS_RECV == nr::RECV && SYS_SPAWN == nr::SPAWN);
    assert!(SYS_SIGNAL == nr::SIGNAL && SYS_WAIT == nr::WAIT);
    assert!(SYS_FRAME_ALLOC == nr::FRAME_ALLOC && SYS_MAP_FRAME == nr::MAP_FRAME);
    assert!(SYS_SPAWN_ENV == nr::SPAWN_ENV && SYS_GET_STATUS == nr::GET_STATUS);
    assert!(SYS_GETENVP == nr::GETENVP && SYS_LOG_READ == nr::LOG_READ);
    assert!(SYS_KILL == nr::KILL && SYS_WAIT_PID == nr::WAIT_PID);
    assert!(SYS_CAP_GRANT == nr::CAP_GRANT && SYS_CLOCK_NS == nr::CLOCK_NS);
    assert!(SYS_SYSINFO_STR == nr::SYSINFO_STR && SYS_ENDPOINT_NEW == nr::ENDPOINT_NEW);
    assert!(SYS_FAULT_SET == nr::FAULT_SET && SYS_FAULT_INFO == nr::FAULT_INFO);
    assert!(SYS_RESUME == nr::RESUME && SYS_CAP_MINT == nr::CAP_MINT);
    assert!(SYS_RECV_BADGED == nr::RECV_BADGED && SYS_CAP_MOVE == nr::CAP_MOVE);
    assert!(SYS_CAP_DELETE == nr::CAP_DELETE && SYS_CALL == nr::CALL);
    assert!(SYS_RECV_MSG == nr::RECV_MSG && SYS_REPLY == nr::REPLY);
    assert!(SYS_UNTYPED_SPLIT == nr::UNTYPED_SPLIT && SYS_IMAGE_FIND == nr::IMAGE_FIND);
    assert!(SYS_THREAD_CREATE == nr::THREAD_CREATE && SYS_THREAD_EXIT == nr::THREAD_EXIT);
    assert!(SYS_THREAD_JOIN == nr::THREAD_JOIN && SYS_SET_TLS == nr::SET_TLS);
    assert!(SYS_WAIT_ON == nr::WAIT_ON && SYS_WAKE == nr::WAKE && SYS_GETTID == nr::GETTID);
    assert!(SYS_NOTIFICATION_NEW == nr::NOTIFICATION_NEW && SYS_WAIT_TIMEOUT == nr::WAIT_TIMEOUT);
    assert!(SYS_RECV_TIMEOUT == nr::RECV_TIMEOUT && SYS_EP_BIND == nr::EP_BIND);
    assert!(SYS_CALL_TIMEOUT == nr::CALL_TIMEOUT && SYS_EP_STATUS == nr::EP_STATUS);
    assert!(SYS_IOPORT_DERIVE == nr::IOPORT_DERIVE);
    assert!(SYS_REALTIME == nr::REALTIME && SYS_REALTIME_SET == nr::REALTIME_SET);
    assert!(SYS_SEND_TIMEOUT == nr::SEND_TIMEOUT);
    assert!(SYS_TOKEN_NEW == nr::TOKEN_NEW && SYS_TOKEN_STATUS == nr::TOKEN_STATUS);
    assert!(SYS_IOMEM_DERIVE == nr::IOMEM_DERIVE && SYS_FRAME_PHYS == nr::FRAME_PHYS);
    assert!(SYS_PCI_COMMAND == nr::PCI_COMMAND);
    assert!(SYS_IRQ_ATTACH == nr::IRQ_ATTACH && SYS_IRQ_ACK == nr::IRQ_ACK);
};

// The DMA window [0x6000_0000, 0x7000_0000) and the shared-frame window
// [0x7000_0000, 0x8000_0000) are handed out per address space (since 0.40;
// until then one global counter, so every process's mappings used up the
// window for all of them). See `process::current_take_va`.
/// Upper bound on a single shared-frame allocation (8 MiB = 2048 pages since
/// 0.51, enough for a frame buffer; 256 KiB before), so a bogus page count
/// can't exhaust RAM in one call. The Untyped budget bounds the total.
const MAX_SHARED_PAGES: u64 = 2048;

// sysinfo keys.
const INFO_RAM_TOTAL: u64 = 0;
const INFO_RAM_USED: u64 = 1;
const INFO_FRAME_SIZE: u64 = 2;
const INFO_CPU_COUNT: u64 = 3;
const INFO_TICK_NS: u64 = 4;
const INFO_CLOCK_RES_NS: u64 = 5;

// sysinfo_str keys.
const INFO_STR_VERSION: u64 = 0;
const INFO_STR_CPU_NAME: u64 = 1;

/// Kernel version as reported by `SYSINFO_STR(0)`: the development phase from
/// `docs/history/` (release tags bundle phases and are numbered separately).
const KERNEL_VERSION: &str = "0.56.0";

/// Highest user virtual address (exclusive). User pointers must stay in the
/// lower canonical half; this keeps a stray pointer from reaching kernel space.
const USER_ADDR_MAX: u64 = 0x0000_8000_0000_0000;
/// Upper bound on a single write, so a bogus length can't make us read forever.
const MAX_WRITE: u64 = 1 << 20;

/// Dispatch a syscall. `args` are `[rdi, rsi, rdx, r10, r8, r9]`. Returns the
/// value placed in the user's `rax`.
pub fn dispatch(nr: u64, args: [u64; 6]) -> u64 {
    match nr {
        SYS_WRITE => sys_write(args[0], args[1], args[2]),
        SYS_EXIT => crate::process::exit(args[0]),
        SYS_DEBUG => {
            println!("[user] debug: {:#x}", args[0]);
            0
        }
        SYS_GET_TICKS => arch::timer_ticks(),
        SYS_SYSINFO => sysinfo(args[0]),
        SYS_READ => sys_read(args[0], args[1], args[2]),
        SYS_READ_NB => sys_read_nb(args[0], args[1], args[2]),
        SYS_SBRK => crate::process::sbrk(args[0] as i64).unwrap_or(u64::MAX),
        SYS_FB_INFO => sys_fb_info(args[0]),
        SYS_GETPID => crate::process::getpid(),
        SYS_YIELD => {
            crate::process::yield_now();
            0
        }
        SYS_PCI_READ => u64::from(arch::pci_config_read(
            args[0] as u8,
            args[1] as u8,
            args[2] as u8,
            args[3] as u8,
        )),
        SYS_IOMAP => sys_iomap(args[0], args[1]),
        SYS_DMA_ALLOC => sys_dma_alloc(args[0], args[1]),
        SYS_PORT_IN => sys_port_in(args[0] as u16, args[1] as u8),
        SYS_PORT_OUT => sys_port_out(args[0] as u16, args[1] as u8, args[2] as u32),
        SYS_CAP_IDENTIFY => sys_cap_identify(args[0], args[1]),
        SYS_SEND => sys_send(args[0], args[1], args[2], u64::MAX),
        SYS_SEND_TIMEOUT => sys_send(args[0], args[1], args[2], args[3]),
        SYS_TOKEN_NEW => sys_token_new(args[0]),
        SYS_TOKEN_STATUS => sys_token_status(args[0]),
        SYS_IOMEM_DERIVE => sys_iomem_derive(args[0], args[1], args[2], args[3]),
        SYS_FRAME_PHYS => sys_frame_phys(args[0]),
        SYS_PCI_COMMAND => sys_pci_command(args[0], args[1], args[2], args[3]),
        SYS_IRQ_ATTACH => sys_irq_attach(args[0], args[1], args[2], args[3], args[4], args[5]),
        SYS_IRQ_ACK => sys_irq_ack(args[0]),
        SYS_RECV => sys_recv(args[0], args[1], args[2]),
        SYS_SPAWN => crate::process::spawn(args[0], args[1]).unwrap_or(u64::MAX),
        SYS_SIGNAL => sys_signal(args[0], args[1]),
        SYS_WAIT => sys_wait(args[0]),
        SYS_FRAME_ALLOC => sys_frame_alloc(args[0], args[1], args[2]),
        SYS_MAP_FRAME => sys_map_frame(args[0], args[1]),
        SYS_SPAWN_ENV => {
            crate::process::spawn_env(args[0], args[1], args[2], args[3]).unwrap_or(u64::MAX)
        }
        SYS_GET_STATUS => sys_get_status(args[0]),
        SYS_GETENVP => sys_getenvp(args[0]),
        SYS_LOG_READ => sys_log_read(args[0], args[1], args[2]),
        SYS_KILL => sys_kill(args[0], args[1]),
        SYS_WAIT_PID => sys_wait_pid(args[0]),
        SYS_CAP_GRANT => sys_cap_grant(args[0], args[1], args[2]),
        SYS_CLOCK_NS => match arch::clock_ns() {
            0 if arch::tick_ns() == 0 => u64::MAX,
            ns => ns,
        },
        SYS_SYSINFO_STR => sys_sysinfo_str(args[0], args[1], args[2]),
        SYS_ENDPOINT_NEW => sys_endpoint_new(args[0]),
        SYS_CAP_MINT => sys_cap_mint(args[0], args[1], args[2]),
        SYS_CAP_MOVE => sys_cap_move(args[0], args[1]),
        SYS_CALL => sys_call(args[0], args[1], args[2], args[3]),
        SYS_RECV_MSG => sys_recv_msg(args[0], args[1], args[2], args[3]),
        SYS_REPLY => sys_reply(args[0], args[1], args[2]),
        SYS_UNTYPED_SPLIT => {
            if crate::process::current_untyped_split(args[0] as usize, args[1] as usize, args[2]) {
                0
            } else {
                println!("[cap] DENY untyped_split (no Untyped in slot {}, too little budget, or slot {} taken)", args[0], args[1]);
                u64::MAX
            }
        }
        SYS_IMAGE_FIND => sys_image_find(args[0], args[1]),
        SYS_THREAD_CREATE => {
            if args[0] >= USER_ADDR_MAX || args[1] >= USER_ADDR_MAX || args[1] % 16 != xabi::ENTRY_SP_MOD16 {
                u64::MAX
            } else {
                crate::process::thread_create(args[0], args[1], args[2]).unwrap_or(u64::MAX)
            }
        }
        SYS_THREAD_EXIT => {
            let _ = crate::process::thread_exit(args[0]);
            u64::MAX // only reached for the main thread
        }
        SYS_THREAD_JOIN => crate::process::thread_join(args[0]).unwrap_or(u64::MAX),
        SYS_SET_TLS => {
            if args[0] >= USER_ADDR_MAX {
                u64::MAX
            } else {
                crate::process::set_tls(args[0]);
                0
            }
        }
        SYS_WAIT_ON => sys_wait_on(args[0], args[1], args[2]),
        SYS_WAKE => {
            if args[0] >= USER_ADDR_MAX || args[0] % 4 != 0 {
                u64::MAX
            } else {
                crate::process::futex_wake(args[0], args[1])
            }
        }
        SYS_GETTID => crate::process::gettid(),
        SYS_NOTIFICATION_NEW => sys_notification_new(args[0]),
        SYS_WAIT_TIMEOUT => sys_wait_timeout(args[0], args[1]),
        SYS_RECV_TIMEOUT => sys_recv_timeout(args[0], args[1], args[2], args[3], args[4]),
        SYS_EP_BIND => sys_ep_bind(args[0], args[1], args[2]),
        SYS_CALL_TIMEOUT => sys_call_timeout(args[0], args[1], args[2], args[3], args[4]),
        SYS_EP_STATUS => sys_ep_status(args[0]),
        SYS_IOPORT_DERIVE => sys_ioport_derive(args[0], args[1], args[2], args[3]),
        SYS_REALTIME => realtime_ns(),
        SYS_REALTIME_SET => sys_realtime_set(args[0], args[1]),
        SYS_CAP_DELETE => match crate::process::current_cap_delete(args[0] as usize) {
            Some(c) => {
                crate::process::cap_dropped(Some(c));
                0
            }
            None => u64::MAX,
        },
        SYS_RECV_BADGED => sys_recv_inner(args[0], args[1], args[2], true),
        SYS_FAULT_SET => sys_fault_set(args[0], args[1]),
        SYS_FAULT_INFO => sys_fault_info(args[0], args[1]),
        SYS_RESUME => match process_target(args[0], "resume") {
            Some(pid) if crate::process::resume(pid) => 0,
            _ => u64::MAX,
        },
        other => {
            println!("[user] syscall: unknown number {other}");
            u64::MAX
        }
    }
}

/// Borrow a user buffer as a slice, validating it lies wholly in user space
/// **and is actually mapped there**. The range test alone would let a process
/// pass any unmapped lower-half address; the kernel would then fault in ring 0
/// on the caller's behalf and take the whole system down. See
/// [`arch::user_range_ok`].
fn user_slice(ptr: u64, len: u64) -> Option<&'static [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr == 0 || len > MAX_WRITE {
        return None;
    }
    let end = ptr.checked_add(len)?;
    if crate::kmod::active() {
        // SAFETY: a kernel module is part of the kernel; its buffers (on its
        // kernel stack, in kernel data) are trusted like the kernel's own.
        return Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) });
    }
    if ptr >= USER_ADDR_MAX || end > USER_ADDR_MAX {
        return None;
    }
    if !arch::user_range_ok(ptr, len, false) {
        return None;
    }
    // SAFETY: every page of the range was just verified present and
    // user-accessible in the active address space, so the read cannot fault.
    // The 'static lifetime is a lie we keep contained to this function: the
    // borrow never outlives the syscall, which runs in the caller's own space.
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) })
}

fn sys_write(_fd: u64, ptr: u64, len: u64) -> u64 {
    let Some(buf) = user_slice(ptr, len) else {
        return u64::MAX;
    };
    // Lossily decode so arbitrary bytes never panic the kernel; real programs
    // send UTF-8/ASCII.
    let text = String::from_utf8_lossy(buf);
    arch::serial_write(&text);
    // Mirror stdout (fd 1) and stderr (fd 2) into the process's log ring buffer
    // so that `SYS_LOG_READ` can retrieve it from another process.
    if _fd == 1 || _fd == 2 {
        crate::process::log_write(buf);
    }
    len
}

/// Validate a user buffer and borrow it mutably (for input). Like
/// [`user_slice`], but the range must additionally be mapped **writable**.
fn user_slice_mut(ptr: u64, len: u64) -> Option<&'static mut [u8]> {
    if len == 0 {
        return None;
    }
    if ptr == 0 || len > MAX_WRITE {
        return None;
    }
    let end = ptr.checked_add(len)?;
    if crate::kmod::active() {
        // SAFETY: as in `user_slice` — a kernel module's buffer is trusted.
        return Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len as usize) });
    }
    if ptr >= USER_ADDR_MAX || end > USER_ADDR_MAX {
        return None;
    }
    if !arch::user_range_ok(ptr, len, true) {
        return None;
    }
    // SAFETY: every page of the range was just verified present, user-accessible
    // and writable in the active address space, so the write cannot fault. The
    // syscall runs in the caller's own address space, and `SFMASK` clears IF on
    // entry, so no interrupt can preempt us into a path that aliases the buffer.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len as usize) })
}

fn sys_read(_fd: u64, ptr: u64, len: u64) -> u64 {
    let Some(buf) = user_slice_mut(ptr, len) else {
        return u64::MAX;
    };
    arch::keyboard_read(buf) as u64
}

fn sys_read_nb(_fd: u64, ptr: u64, len: u64) -> u64 {
    let Some(buf) = user_slice_mut(ptr, len) else {
        return u64::MAX;
    };
    arch::keyboard_read_nb(buf) as u64
}

fn sys_fb_info(ptr: u64) -> u64 {
    let Some(info) = arch::framebuffer_info() else {
        return u64::MAX;
    };
    // 5 u64 fields: [addr, width, height, pitch, bpp].
    let Some(buf) = user_slice_mut(ptr, 5 * 8) else {
        return u64::MAX;
    };
    for (i, value) in info.iter().enumerate() {
        buf[i * 8..i * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }
    0
}

/// Map `len` bytes of device physical memory (a PCI BAR) into the current
/// process's address space, uncached. Returns the user virtual address.
fn sys_iomap(phys: u64, len: u64) -> u64 {
    if len == 0 || len > (16 << 20) {
        return u64::MAX;
    }
    let phys_base = phys & !(PAGE - 1);
    let offset = phys - phys_base;
    let pages = (offset + len).div_ceil(PAGE);

    // Authority check: the process must hold an IoMem capability covering the
    // whole physical span we are about to map — no mapping arbitrary RAM.
    if !crate::process::current_authorizes_mmio(phys_base, pages * PAGE) {
        println!("[cap] DENY iomap phys {phys_base:#x} (no IoMem capability)");
        return u64::MAX;
    }

    let mut next = NEXT_MMIO_VA.lock();
    let va_base = *next;
    match va_base.checked_add(pages * PAGE) {
        Some(end) if end <= MMIO_REGION_END => {}
        _ => return u64::MAX,
    }
    for i in 0..pages {
        if !arch::map_user_device(va_base + i * PAGE, phys_base + i * PAGE) {
            return u64::MAX;
        }
    }
    *next = va_base + pages * PAGE;
    va_base + offset
}

/// Allocate a physically-contiguous, zeroed DMA buffer of `len` bytes, map it
/// into the current process (cached, RW, NX), and write `[user_vaddr, phys]`
/// to `out_ptr`. Returns 0 on success.
///
/// Bounded by an `Untyped` capability: the allocation is first charged against
/// the process's memory budget, so a driver cannot pin unbounded physical
/// memory for DMA. Unlike the port/MMIO gates (which check a fixed range), this
/// budget is consumable — it shrinks with each allocation.
fn sys_dma_alloc(len: u64, out_ptr: u64) -> u64 {
    if len == 0 || len > (1 << 20) {
        return u64::MAX;
    }
    let pages = len.div_ceil(PAGE);
    let need = pages * PAGE;

    if !crate::process::current_charge_untyped(need) {
        println!("[cap] DENY dma_alloc {need:#x} bytes (Untyped budget exhausted)");
        return u64::MAX;
    }

    // The charge is committed; if the allocation itself fails, give it back.
    match dma_alloc_charged(pages, out_ptr) {
        Some(()) => 0,
        None => {
            crate::process::current_refund_untyped(need);
            u64::MAX
        }
    }
}

/// Do the actual DMA allocation+mapping for `pages` pages, writing
/// `[user_vaddr, phys]` to `out_ptr`. The caller has already charged the
/// process's `Untyped` budget; returns `None` (so the caller refunds) on any
/// failure.
fn dma_alloc_charged(pages: u64, out_ptr: u64) -> Option<()> {
    let phys = frame::alloc_contiguous(pages)?;
    // Zero the buffer through the HHDM before user code sees it.
    // SAFETY: freshly allocated contiguous frames, reachable via the HHDM.
    unsafe {
        core::ptr::write_bytes(
            (phys + arch::hhdm_offset()) as *mut u8,
            0,
            (pages * PAGE) as usize,
        );
    }
    let mapped = crate::process::current_take_va(crate::process::VaWindow::Dma, pages * PAGE).filter(|&va| {
        (0..pages).all(|i| arch::map_user(va + i * PAGE, phys + i * PAGE, true, false))
    });
    let Some(va_base) = mapped else {
        for i in 0..pages {
            frame::free(phys + i * PAGE);
        }
        return None;
    };

    let buf = user_slice_mut(out_ptr, 16)?;
    buf[0..8].copy_from_slice(&va_base.to_le_bytes());
    buf[8..16].copy_from_slice(&phys.to_le_bytes());
    Some(())
}

/// Read an I/O port — but only if the calling process holds an `IoPort`
/// capability covering it. Returns the value, or `u64::MAX` if unauthorized.
fn sys_port_in(port: u16, size: u8) -> u64 {
    if !crate::process::current_authorizes_port(port, size) {
        println!("[cap] DENY port_in 0x{port:x} (no IoPort capability)");
        return u64::MAX;
    }
    u64::from(arch::port_in(port, size))
}

/// Write an I/O port, gated by an `IoPort` capability. Returns 0 on success,
/// `u64::MAX` if unauthorized (the write does not happen).
fn sys_port_out(port: u16, size: u8, value: u32) -> u64 {
    if !crate::process::current_authorizes_port(port, size) {
        println!("[cap] DENY port_out 0x{port:x} (no IoPort capability)");
        return u64::MAX;
    }
    arch::port_out(port, size, value);
    0
}

/// Identify the capability in the caller's CNode slot `slot`, writing the
/// normalized `[type, a, b]` triple to `out_ptr`. Returns 0 on success, or
/// `u64::MAX` if the slot is empty/out of range or the buffer is bad. A process
/// can only inspect its OWN capabilities — there is no global view.
fn sys_cap_identify(slot: u64, out_ptr: u64) -> u64 {
    let Some((ty, a, b)) = crate::process::current_cap_describe(slot as usize) else {
        return u64::MAX;
    };
    let Some(buf) = user_slice_mut(out_ptr, 24) else {
        return u64::MAX;
    };
    buf[0..8].copy_from_slice(&u64::from(ty).to_le_bytes());
    buf[8..16].copy_from_slice(&a.to_le_bytes());
    buf[16..24].copy_from_slice(&b.to_le_bytes());
    0
}

/// Send `word` (and optionally the capability in `cap_slot`) over the endpoint
/// named by the `Endpoint` cap in `ep_slot`. Non-blocking — the message waits in
/// the endpoint queue for a receiver.
/// Since 0.46 an endpoint holds at most `QUEUE_MAX` plain messages; on a
/// full one the sender blocks (`Space`) until a receiver takes one, the
/// endpoint dies (-> `u64::MAX`) or `timeout_ns` passes (-> 1, nothing sent).
fn sys_send(ep_slot: u64, word: u64, cap_slot: u64, timeout_ns: u64) -> u64 {
    let Some((id, badge)) = crate::process::current_endpoint(ep_slot as usize) else {
        println!("[cap] DENY send (no Endpoint capability in slot {ep_slot})");
        return u64::MAX;
    };
    let cap = if cap_slot == u64::MAX {
        None
    } else {
        match crate::process::current_cap_get(cap_slot as usize) {
            Some(c) if c.cap_type == xabi::cap::CapType::Untyped => {
                println!("[cap] DENY send of Untyped (would duplicate budget; use UNTYPED_SPLIT)");
                return u64::MAX;
            }
            Some(c) => Some(c),
            None => return u64::MAX, // nothing to grant from that slot
        }
    };
    let deadline = deadline_after(timeout_ns);
    crate::process::set_deadline(deadline);
    let r = loop {
        match crate::endpoint::try_send(id, word, cap, badge) {
            Ok(()) => {
                // Wake any process parked in RECV on this endpoint — the
                // message is now waiting for it.
                crate::endpoint::arrived(id);
                break 0;
            }
            Err(crate::endpoint::SendError::Dead) => break u64::MAX,
            Err(crate::endpoint::SendError::Full) => {}
        }
        if deadline.is_some() && crate::process::deadline_passed() {
            break 1;
        }
        crate::process::block_on(crate::process::BlockReason::Space(id));
    };
    crate::process::set_deadline(None);
    r
}

/// Receive one message from the endpoint named by the `Endpoint` cap in
/// `ep_slot`, blocking (by yielding the CPU) until one arrives. Writes the
/// message word to `out_ptr` and installs any granted capability into
/// `dst_slot` (or discards it if `dst_slot == u64::MAX`).
fn sys_recv(ep_slot: u64, out_ptr: u64, dst_slot: u64) -> u64 {
    sys_recv_inner(ep_slot, out_ptr, dst_slot, false)
}

fn sys_recv_inner(ep_slot: u64, out_ptr: u64, dst_slot: u64, badged: bool) -> u64 {
    let Some(id) = crate::process::current_endpoint_id(ep_slot as usize) else {
        println!("[cap] DENY recv (no Endpoint capability in slot {ep_slot})");
        return u64::MAX;
    };
    loop {
        if let Some(m) = crate::endpoint::try_recv(id) {
            let (word, cap, badge) = (m.word, m.cap, m.badge);
            if let Some((pid, seq)) = m.caller {
                // A one-word RECV cannot reply. Fail the call instead of
                // leaving the caller parked forever.
                crate::process::deliver_reply(pid, seq, crate::endpoint::Message::failure());
            }
            if let Some(c) = cap {
                if dst_slot == u64::MAX {
                    crate::process::cap_dropped(Some(c)); // discarded on request
                } else if !crate::process::current_cap_install(dst_slot as usize, c) {
                    crate::process::cap_dropped(Some(c));
                    return u64::MAX; // destination slot occupied/invalid
                }
            }
            let Some(buf) = user_slice_mut(out_ptr, if badged { 16 } else { 8 }) else {
                return u64::MAX;
            };
            buf[..8].copy_from_slice(&word.to_le_bytes());
            if badged {
                buf[8..].copy_from_slice(&badge.to_le_bytes());
            }
            return 0;
        }
        if crate::endpoint::is_dead(id) {
            return u64::MAX; // its owner ended: nothing will ever arrive
        }
        // Nothing yet — really block (no busy-yield). We wake and re-check when a
        // SEND arrives on this endpoint.
        crate::process::block_on(crate::process::BlockReason::Endpoint(id));
    }
}

/// Signal the notification named by the `Notification` cap in `notif_slot`,
/// OR-ing `bits` into its word. Non-blocking. Returns 0, or `u64::MAX` if the cap
/// is missing.
fn sys_signal(notif_slot: u64, bits: u64) -> u64 {
    let Some(id) = crate::process::current_notification_id(notif_slot as usize) else {
        println!("[cap] DENY signal (no Notification capability in slot {notif_slot})");
        return u64::MAX;
    };
    if crate::notification::signal(id, bits) {
        // Wake any process parked in WAIT on this notification.
        crate::process::wake(crate::process::BlockReason::Notification(id));
        0
    } else {
        u64::MAX
    }
}

/// Wait on the notification named by the `Notification` cap in `notif_slot`,
/// blocking (by yielding the CPU) until its bits are non-zero, then returning and
/// clearing them. Returns the bits (non-zero), or 0 if the cap is missing.
fn sys_wait(notif_slot: u64) -> u64 {
    let Some(id) = crate::process::current_notification_id(notif_slot as usize) else {
        println!("[cap] DENY wait (no Notification capability in slot {notif_slot})");
        return 0;
    };
    loop {
        match crate::notification::poll_take(id) {
            Ok(Some(bits)) => return bits,
            Ok(None) => {}
            Err(()) => return 0, // the notification died with its creator
        }
        // Really block until a SIGNAL on this notification wakes us.
        crate::process::block_on(crate::process::BlockReason::Notification(id));
    }
}

/// Reserve `pages` of the shared-frame VA window and map the physical run
/// `[phys, phys + pages*PAGE)` there in the CURRENT address space (cached, RW,
/// NX). Returns the base user virtual address, or `None` if the window is full
/// or a mapping fails. Shared by `SYS_FRAME_ALLOC` (its own fresh frames) and
/// `SYS_MAP_FRAME` (a delegated frame) — the same physical run mapped into a
/// second address space is exactly shared memory.
fn map_shared(phys: u64, pages: u64) -> Option<u64> {
    let va_base = crate::process::current_take_va(crate::process::VaWindow::Shared, pages * PAGE)?;
    for i in 0..pages {
        if !arch::map_user(va_base + i * PAGE, phys + i * PAGE, true, false) {
            for j in 0..i {
                arch::unmap_user(va_base + j * PAGE);
            }
            return None;
        }
    }
    Some(va_base)
}

/// Allocate `pages` contiguous frames, map them into the caller as shared
/// memory, install a `Frame` cap naming them into `cap_slot`, and write the
/// mapped virtual address to `out_ptr`. Bounded by the caller's `Untyped`
/// budget. On any failure after allocation the frames are freed and the budget
/// refunded.
fn sys_frame_alloc(pages: u64, cap_slot: u64, out_ptr: u64) -> u64 {
    if pages == 0 || pages > MAX_SHARED_PAGES {
        return u64::MAX;
    }
    let need = pages * PAGE;
    if !crate::process::current_charge_untyped(need) {
        println!("[cap] DENY frame_alloc {need:#x} bytes (Untyped budget exhausted)");
        return u64::MAX;
    }

    let unwind = |phys: Option<u64>| {
        if let Some(p) = phys {
            for i in 0..pages {
                frame::free(p + i * PAGE);
            }
        }
        crate::process::current_refund_untyped(need);
        u64::MAX
    };

    let Some(phys) = frame::alloc_contiguous(pages) else {
        return unwind(None);
    };
    // Zero the shared frames through the HHDM before any process sees them.
    // SAFETY: freshly allocated contiguous frames, reachable via the HHDM.
    unsafe {
        core::ptr::write_bytes((phys + arch::hhdm_offset()) as *mut u8, 0, need as usize);
    }
    let Some(va) = map_shared(phys, pages) else {
        return unwind(Some(phys));
    };
    let Some(buf) = user_slice_mut(out_ptr, 8) else {
        return unwind(Some(phys));
    };
    buf.copy_from_slice(&va.to_le_bytes());
    // Install the Frame cap last: only now does the caller gain a name it can
    // delegate. A bad/occupied slot is a caller error — unwind it.
    if !crate::process::current_cap_install(cap_slot as usize, crate::cap::CapEntry::frame(phys, pages))
    {
        // The pages are mapped already; take them out again before freeing.
        for i in 0..pages {
            arch::unmap_user(va + i * PAGE);
        }
        return unwind(Some(phys));
    }
    // A frame object now: it lives while a cap or a mapping names it.
    crate::frame_ref::register(phys, pages, crate::process::getpid());
    crate::process::current_note_shared(phys);
    0
}

/// Map a delegated `Frame` capability (in `cap_slot`) into the caller and write
/// the mapped virtual address to `out_ptr`. No budget charge — the frame is
/// already accounted to whoever allocated it; mapping it here is precisely how
/// the memory becomes shared.
fn sys_map_frame(cap_slot: u64, out_ptr: u64) -> u64 {
    let Some((phys, pages)) = crate::process::current_frame_cap(cap_slot as usize) else {
        println!("[cap] DENY map_frame (no Frame capability in slot {cap_slot})");
        return u64::MAX;
    };
    let Some(va) = map_shared(phys, pages) else {
        return u64::MAX;
    };
    crate::process::current_note_shared(phys);
    let Some(buf) = user_slice_mut(out_ptr, 8) else {
        return u64::MAX;
    };
    buf.copy_from_slice(&va.to_le_bytes());
    0
}

fn sysinfo(which: u64) -> u64 {
    let (used_frames, total_frames) = frame::stats();
    match which {
        INFO_RAM_TOTAL => total_frames * frame::FRAME_SIZE,
        INFO_RAM_USED => used_frames * frame::FRAME_SIZE,
        INFO_FRAME_SIZE => frame::FRAME_SIZE,
        INFO_CPU_COUNT => arch::cpu_count(),
        INFO_TICK_NS => match arch::tick_ns() {
            0 => u64::MAX,
            ns => ns,
        },
        INFO_CLOCK_RES_NS => match arch::clock_resolution_ns() {
            0 => u64::MAX,
            ns => ns,
        },
        xabi::nr::info::LIVE_ENDPOINTS => crate::endpoint::live_count() as u64,
        xabi::nr::info::LIVE_NOTIFICATIONS => crate::notification::live_count() as u64,
        xabi::nr::info::FRAME_OBJECTS => crate::frame_ref::count() as u64,
        xabi::nr::info::LIVE_PROCESSES => crate::process::live_count(),
        xabi::nr::info::KERNEL_HEAP_USED => crate::mm::heap_used() as u64,
        xabi::nr::info::KERNEL_HEAP_SIZE => crate::mm::heap_size() as u64,
        xabi::nr::info::CPUS_ONLINE => crate::smp::online(),
        xabi::nr::info::CURRENT_CPU => arch::cpu_id() as u64,
        xabi::nr::info::IRQ_HANDLERS => crate::irq::live_count() as u64,
        xabi::nr::info::IRQS_TAKEN => (0..arch::IRQ_LINES).map(crate::irq::fired).sum(),
        _ => u64::MAX,
    }
}

fn sys_sysinfo_str(which: u64, buf: u64, len: u64) -> u64 {
    let mut tmp = [0u8; 64];
    let text: &[u8] = match which {
        INFO_STR_VERSION => {
            let parts: [&[u8]; 4] = [b"Xernel ", KERNEL_VERSION.as_bytes(), b" ", arch::NAME.as_bytes()];
            let mut n = 0;
            for p in parts {
                tmp[n..n + p.len()].copy_from_slice(p);
                n += p.len();
            }
            &tmp[..n]
        }
        INFO_STR_CPU_NAME => {
            let mut name = [0u8; 48];
            let n = arch::cpu_name(&mut name);
            tmp[..n].copy_from_slice(&name[..n]);
            &tmp[..n]
        }
        xabi::nr::info_str::CMDLINE => arch::cmdline().as_bytes(),
        xabi::nr::info_str::KERNEL_MODULES => {
            let n = crate::kmod::list(&mut tmp);
            &tmp[..n]
        }
        _ => return u64::MAX,
    };
    if len > 0 {
        let Some(out) = user_slice_mut(buf, len) else {
            return u64::MAX;
        };
        let n = text.len().min(out.len());
        out[..n].copy_from_slice(&text[..n]);
    }
    text.len() as u64
}

/// Write `[envp_user, envp_len]` for the current process to `out_ptr`. Returns 0
/// on success, `u64::MAX` if the process has no environment or the buffer is bad.
fn sys_getenvp(out_ptr: u64) -> u64 {
    let (envp, len) = crate::process::current_getenvp();
    let Some(buf) = user_slice_mut(out_ptr, 16) else {
        return u64::MAX;
    };
    buf[0..8].copy_from_slice(&envp.to_le_bytes());
    buf[8..16].copy_from_slice(&len.to_le_bytes());
    0
}

/// Resolve the `Process` capability in `slot` to its PID, logging the denial if
/// there is none. Every cross-process operation goes through here — that single
/// funnel is what keeps "authority over another process" a capability rather
/// than something every process simply has.
fn process_target(slot: u64, what: &str) -> Option<u64> {
    match crate::process::current_process_pid(slot as usize) {
        Some(pid) => Some(pid),
        None => {
            println!("[cap] DENY {what} (no Process capability in slot {slot})");
            None
        }
    }
}

/// Query the state of the process named by the `Process` cap in `proc_slot`.
fn sys_get_status(proc_slot: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "get_status") else {
        return u64::MAX;
    };
    crate::process::get_status(pid)
}

/// Read up to `max` bytes from the log ring buffer of the process named by the
/// `Process` cap in `proc_slot`, into `out_ptr`. The bytes are consumed.
fn sys_log_read(proc_slot: u64, out_ptr: u64, max: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "log_read") else {
        return u64::MAX;
    };
    let max = max.min(65536) as usize; // hard cap 64 KiB per call
    let Some(buf) = user_slice_mut(out_ptr, max as u64) else {
        return u64::MAX;
    };
    crate::process::log_read(pid, buf, max)
}

/// Signal the process named by the `Process` cap in `proc_slot`.
fn sys_kill(proc_slot: u64, signal: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "kill") else {
        return u64::MAX;
    };
    crate::process::kill(pid, signal)
}

/// Block until the process named by the `Process` cap in `proc_slot` exits.
fn sys_wait_pid(proc_slot: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "wait_pid") else {
        return u64::MAX;
    };
    crate::process::wait_pid(pid)
}

/// Copy the caller's capability in `src_slot` into slot `dst_slot` of the
/// process named by the `Process` cap in `proc_slot`.
use crate::endpoint::COST as ENDPOINT_COST;

fn sys_endpoint_new(dst_slot: u64) -> u64 {
    if !crate::process::current_charge_untyped(ENDPOINT_COST) {
        println!("[cap] DENY endpoint_new (no Untyped budget)");
        return u64::MAX;
    }
    let Some(id) = crate::endpoint::create(crate::process::getpid()) else {
        crate::process::current_refund_untyped(ENDPOINT_COST);
        return u64::MAX;
    };
    if crate::process::current_cap_install(dst_slot as usize, CapEntry::endpoint(id)) {
        0
    } else {
        // Slot taken: the endpoint stays allocated but unreachable until its
        // owner (the caller) ends — then it is freed like all its endpoints.
        crate::process::current_refund_untyped(ENDPOINT_COST);
        u64::MAX
    }
}

fn sys_fault_set(proc_slot: u64, ep_slot: u64) -> u64 {
    // A process may route its OWN faults anywhere it can send to — that grants
    // nobody anything new. Doing it for another process needs its Process cap.
    let target = if proc_slot == xabi::nr::SELF {
        Some(crate::process::getpid())
    } else {
        process_target(proc_slot, "fault_set")
    };
    let Some(pid) = target else {
        return u64::MAX;
    };
    let ep = if ep_slot == u64::MAX {
        None
    } else {
        let Some((id, badge)) = crate::process::current_endpoint(ep_slot as usize) else {
            println!("[cap] DENY fault_set (no Endpoint capability in slot {ep_slot})");
            return u64::MAX;
        };
        Some((id, badge))
    };
    if crate::process::set_fault_endpoint(pid, ep) {
        0
    } else {
        u64::MAX
    }
}

fn sys_fault_info(proc_slot: u64, out_ptr: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "fault_info") else {
        return u64::MAX;
    };
    let Some(f) = crate::process::fault_of(pid) else {
        return u64::MAX;
    };
    let Some(out) = user_slice_mut(out_ptr, (xabi::nr::fault::INFO_WORDS * 8) as u64) else {
        return u64::MAX;
    };
    for (i, w) in [f.kind, f.addr, f.ip, f.code, f.vector].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    0
}

fn read_msg(ptr: u64) -> Option<(u64, usize, [u8; crate::endpoint::MSG_DATA])> {
    let b = user_slice(ptr, xabi::ipc::MSG_BYTES as u64)?;
    let word = u64::from_le_bytes(b[0..8].try_into().ok()?);
    let len = (u64::from_le_bytes(b[16..24].try_into().ok()?) as usize).min(crate::endpoint::MSG_DATA);
    let mut data = [0u8; crate::endpoint::MSG_DATA];
    data[..len].copy_from_slice(&b[24..24 + len]);
    Some((word, len, data))
}

fn write_msg(ptr: u64, m: &crate::endpoint::Message) -> bool {
    let Some(b) = user_slice_mut(ptr, xabi::ipc::MSG_BYTES as u64) else {
        return false;
    };
    b[0..8].copy_from_slice(&m.word.to_le_bytes());
    b[8..16].copy_from_slice(&m.badge.to_le_bytes());
    b[16..24].copy_from_slice(&(m.len as u64).to_le_bytes());
    b[24..24 + m.len].copy_from_slice(&m.data[..m.len]);
    true
}

/// Fetch the cap a message should carry: none for `u64::MAX`, refuse Untyped.
fn cap_to_send(cap_slot: u64) -> Result<Option<CapEntry>, ()> {
    if cap_slot == u64::MAX {
        return Ok(None);
    }
    match crate::process::current_cap_get(cap_slot as usize) {
        Some(c) if c.cap_type == xabi::cap::CapType::Untyped || c.cap_type == xabi::cap::CapType::Reply => {
            println!("[cap] DENY sending an Untyped/Reply cap in a message");
            Err(())
        }
        Some(c) => Ok(Some(c)),
        None => Err(()),
    }
}

fn sys_call(ep_slot: u64, msg_ptr: u64, cap_slot: u64, recv_slot: u64) -> u64 {
    sys_call_timeout(ep_slot, msg_ptr, cap_slot, recv_slot, u64::MAX)
}

fn sys_call_timeout(ep_slot: u64, msg_ptr: u64, cap_slot: u64, recv_slot: u64, timeout_ns: u64) -> u64 {
    let Some((id, badge)) = crate::process::current_endpoint(ep_slot as usize) else {
        println!("[cap] DENY call (no Endpoint capability in slot {ep_slot})");
        return u64::MAX;
    };
    let Some((word, len, data)) = read_msg(msg_ptr) else {
        return u64::MAX;
    };
    let Ok(cap) = cap_to_send(cap_slot) else {
        return u64::MAX;
    };
    // Nobody will ever answer on a dead endpoint: fail at once (the message
    // gets the failure reply too, as callers before 0.38 expected).
    let gone = |msg_ptr| {
        write_msg(msg_ptr, &crate::endpoint::Message::failure());
        2
    };
    if crate::endpoint::is_dead(id) {
        return gone(msg_ptr);
    }
    let (pid, seq) = crate::process::begin_call();
    let sent_cap = cap;
    let m = crate::endpoint::Message { word, cap, badge, len, data, caller: Some((pid, seq)), failed: false };
    if !crate::endpoint::enqueue(id, m) {
        return u64::MAX;
    }
    crate::endpoint::arrived(id);
    let deadline = deadline_after(timeout_ns);
    crate::process::set_deadline(deadline);
    let reply = loop {
        if let Some(r) = crate::process::take_reply() {
            crate::process::set_deadline(None);
            break r;
        }
        if deadline.is_some() && crate::process::deadline_passed() {
            crate::process::set_deadline(None);
            // Take the request back if no receiver has it yet, and make a
            // late reply to this call land nowhere.
            if crate::endpoint::cancel(id, pid, seq) {
                crate::process::cap_dropped(sent_cap); // the copy it carried
            }
            crate::process::abandon_call();
            return 1;
        }
        crate::process::block_on(crate::process::BlockReason::Reply(pid));
    };
    if reply.failed {
        return gone(msg_ptr);
    }
    if let Some(c) = reply.cap {
        if recv_slot == u64::MAX || !crate::process::current_cap_install(recv_slot as usize, c) {
            crate::process::cap_dropped(Some(c));
        }
    }
    if write_msg(msg_ptr, &reply) {
        0
    } else {
        u64::MAX
    }
}

fn sys_ioport_derive(src_slot: u64, dst_slot: u64, base: u64, count: u64) -> u64 {
    let Some(src) = crate::process::current_cap_get(src_slot as usize) else {
        return u64::MAX;
    };
    let (Ok(b), Ok(c)) = (u16::try_from(base), u16::try_from(count)) else {
        return u64::MAX;
    };
    // The whole new range must be inside the source cap: a derived cap can
    // only ever be narrower.
    let inside = c > 0
        && src.cap_type == xabi::cap::CapType::IoPort
        && u32::from(b) + u32::from(c) <= u32::from(u16::MAX) + 1
        && (src.object >> 16) as u16 <= b
        && u32::from(b) + u32::from(c) <= u32::from((src.object >> 16) as u16) + u32::from(src.object as u16);
    if !inside {
        println!("[cap] DENY ioport_derive {base:#x}+{count:#x} (not inside the source IoPort cap)");
        return u64::MAX;
    }
    if crate::process::current_cap_install(dst_slot as usize, CapEntry::io_port(b, c)) {
        0
    } else {
        u64::MAX
    }
}

fn sys_iomem_derive(src_slot: u64, dst_slot: u64, base: u64, len: u64) -> u64 {
    let Some(src) = crate::process::current_cap_get(src_slot as usize) else {
        return u64::MAX;
    };
    // Page-aligned: IOMAP maps whole pages, so a derived cap that ended
    // inside a page would still let its holder reach the rest of it.
    let aligned = len > 0 && base % PAGE == 0 && len % PAGE == 0;
    if !aligned || !src.authorizes_mmio(base, len) {
        println!("[cap] DENY iomem_derive {base:#x}+{len:#x} (not page-aligned inside the source IoMem cap)");
        return u64::MAX;
    }
    if crate::process::current_cap_install(dst_slot as usize, CapEntry::io_mem(base, len)) {
        0
    } else {
        u64::MAX
    }
}

fn sys_frame_phys(frame_slot: u64) -> u64 {
    let Some((phys, _pages)) = crate::process::current_frame_cap(frame_slot as usize) else {
        return u64::MAX;
    };
    if !crate::process::current_has_device_cap() {
        println!("[cap] DENY frame_phys (no IoMem/IoPort capability)");
        return u64::MAX;
    }
    phys
}

/// Does the caller's CSpace cover one of the BARs of `bus:dev.func`?
fn covers_a_bar(bus: u8, dev: u8, func: u8) -> bool {
    let mut i = 0u8;
    while i < 6 {
        let off = 0x10 + 4 * i;
        let v = arch::pci_config_read(bus, dev, func, off);
        if v & 1 == 1 {
            // An I/O BAR (bit 0 set — an unimplemented BAR reads all
            // zeros). Port 0 is a real address: Arm firmware hands out I/O
            // space from 0x0000 (until 0.53 it was skipped here, so the
            // block driver at port 0 could not attach its interrupt).
            let port = (v & 0xFFFC) as u16;
            if crate::process::current_authorizes_port(port, 1) {
                return true;
            }
            i += 1;
            continue;
        }
        let is64 = (v >> 1) & 3 == 2;
        let mut addr = u64::from(v & !0xF);
        if is64 && i < 5 {
            addr |= u64::from(arch::pci_config_read(bus, dev, func, off + 4)) << 32;
        }
        if addr != 0 && crate::process::current_authorizes_mmio(addr, 1) {
            return true;
        }
        i += if is64 { 2 } else { 1 };
    }
    false
}

fn sys_pci_command(bus: u64, dev: u64, func: u64, bits: u64) -> u64 {
    let (Ok(b), Ok(d), Ok(f)) = (u8::try_from(bus), u8::try_from(dev), u8::try_from(func)) else {
        return u64::MAX;
    };
    if d >= 32 || f >= 8 || bits > 7 || arch::pci_config_read(b, d, f, 0) & 0xFFFF == 0xFFFF {
        return u64::MAX;
    }
    if !covers_a_bar(b, d, f) {
        println!("[cap] DENY pci_command {b}:{d}.{f} (no capability for any of its BARs)");
        return u64::MAX;
    }
    // Command is the low half of dword 1; the high half (status) has
    // write-1-to-clear bits: write zeros there to leave it untouched.
    let old = arch::pci_config_read(b, d, f, 4) & 0xFFFF;
    let new = (old & !7) | bits as u32;
    arch::pci_config_write(b, d, f, 4, new);
    u64::from(old)
}

fn sys_irq_attach(bus: u64, dev: u64, func: u64, notif_slot: u64, bits: u64, dst_slot: u64) -> u64 {
    let (Ok(b), Ok(d), Ok(f)) = (u8::try_from(bus), u8::try_from(dev), u8::try_from(func)) else {
        return u64::MAX;
    };
    if d >= 32 || f >= 8 || bits == 0 || arch::pci_config_read(b, d, f, 0) & 0xFFFF == 0xFFFF {
        return u64::MAX;
    }
    if !covers_a_bar(b, d, f) {
        println!("[cap] DENY irq_attach {b}:{d}.{f} (no capability for any of its BARs)");
        return u64::MAX;
    }
    let Some(notification) = crate::process::current_notification_id(notif_slot as usize) else {
        println!("[cap] DENY irq_attach (no Notification capability in slot {notif_slot})");
        return u64::MAX;
    };
    let Some(line) = arch::irq_pci_line(b, d, f) else {
        println!("[xernel] irq_attach {b}:{d}.{f}: no interrupt pin, or a line this platform cannot route");
        return u64::MAX;
    };
    let (Some(owner), true) = (crate::process::current_group_pid(), crate::process::current_slot_free(dst_slot as usize)) else {
        return u64::MAX;
    };
    let Some(h) = crate::irq::attach(line, notification, bits, owner) else {
        return u64::MAX;
    };
    let number = arch::irq_number(line);
    if !crate::process::current_cap_install(dst_slot as usize, CapEntry::irq_handler(h, u64::from(number))) {
        crate::irq::detach(h);
        return u64::MAX;
    }
    u64::from(number)
}

fn sys_irq_ack(slot: u64) -> u64 {
    match crate::process::current_irq_handler(slot as usize) {
        Some(h) if crate::irq::ack(h) => 0,
        _ => u64::MAX,
    }
}

fn sys_token_new(dst_slot: u64) -> u64 {
    let Some(pid) = crate::process::current_group_pid() else {
        return u64::MAX;
    };
    if crate::process::current_cap_install(dst_slot as usize, CapEntry::token(pid)) {
        0
    } else {
        u64::MAX
    }
}

fn sys_token_status(slot: u64) -> u64 {
    match crate::process::current_token_pid(slot as usize) {
        // 0 = running/blocked/suspended; 1 = ended; 2 = already reaped.
        Some(pid) => u64::from(crate::process::get_status(pid) != 0),
        None => u64::MAX,
    }
}

fn sys_ep_status(ep_slot: u64) -> u64 {
    match crate::process::current_endpoint_id(ep_slot as usize) {
        Some(id) => u64::from(crate::endpoint::is_dead(id)),
        None => u64::MAX,
    }
}

fn sys_recv_msg(ep_slot: u64, msg_ptr: u64, dst_slot: u64, reply_slot: u64) -> u64 {
    sys_recv_timeout(ep_slot, msg_ptr, dst_slot, reply_slot, u64::MAX)
}

/// Clock deadline for a relative `timeout_ns`; `None` = wait forever.
/// Without a calibrated clock a finite limit degrades to "just look" rather
/// than to "forever" — a caller that asked for a limit never hangs.
fn deadline_after(timeout_ns: u64) -> Option<u64> {
    if timeout_ns == u64::MAX {
        None
    } else if arch::tick_ns() == 0 {
        Some(0)
    } else {
        Some(arch::clock_ns().saturating_add(timeout_ns))
    }
}

fn sys_recv_timeout(ep_slot: u64, msg_ptr: u64, dst_slot: u64, reply_slot: u64, timeout_ns: u64) -> u64 {
    let Some(id) = crate::process::current_endpoint_id(ep_slot as usize) else {
        println!("[cap] DENY recv_msg (no Endpoint capability in slot {ep_slot})");
        return u64::MAX;
    };
    // Check the destination slots BEFORE taking a message, so a bad slot
    // never loses one.
    for slot in [dst_slot, reply_slot] {
        if slot != u64::MAX && !crate::process::current_slot_free(slot as usize) {
            return u64::MAX;
        }
    }
    if user_slice_mut(msg_ptr, xabi::ipc::MSG_BYTES as u64).is_none() {
        return u64::MAX;
    }
    let deadline = deadline_after(timeout_ns);
    crate::process::set_deadline(deadline);
    loop {
        if let Some(m) = crate::endpoint::try_recv(id) {
            crate::process::set_deadline(None);
            if let Some(c) = m.cap {
                // The slot was checked free above; without one the cap is dropped.
                if dst_slot == u64::MAX || !crate::process::current_cap_install(dst_slot as usize, c) {
                    crate::process::cap_dropped(Some(c));
                }
            }
            if let Some((pid, seq)) = m.caller {
                if reply_slot == u64::MAX {
                    crate::process::deliver_reply(pid, seq, crate::endpoint::Message::failure());
                } else {
                    let _ = crate::process::current_cap_install(reply_slot as usize, CapEntry::reply(pid, seq));
                }
            }
            write_msg(msg_ptr, &m);
            return 0;
        }
        if crate::endpoint::is_dead(id) {
            crate::process::set_deadline(None);
            return u64::MAX; // its owner ended: nothing will ever arrive
        }
        if deadline.is_some() && crate::process::deadline_passed() {
            crate::process::set_deadline(None);
            return 1;
        }
        crate::process::block_on(crate::process::BlockReason::Endpoint(id));
    }
}

use crate::notification::COST as NOTIFICATION_COST;

fn sys_notification_new(dst_slot: u64) -> u64 {
    if !crate::process::current_slot_free(dst_slot as usize) {
        return u64::MAX;
    }
    if !crate::process::current_charge_untyped(NOTIFICATION_COST) {
        println!("[cap] DENY notification_new (no Untyped budget)");
        return u64::MAX;
    }
    let Some(id) = crate::notification::create(crate::process::getpid()) else {
        crate::process::current_refund_untyped(NOTIFICATION_COST);
        return u64::MAX;
    };
    if crate::process::current_cap_install(dst_slot as usize, CapEntry::notification(id)) {
        0
    } else {
        crate::process::current_refund_untyped(NOTIFICATION_COST);
        u64::MAX
    }
}

fn sys_wait_timeout(notif_slot: u64, timeout_ns: u64) -> u64 {
    let Some(id) = crate::process::current_notification_id(notif_slot as usize) else {
        println!("[cap] DENY wait (no Notification capability in slot {notif_slot})");
        return u64::MAX;
    };
    let deadline = deadline_after(timeout_ns);
    crate::process::set_deadline(deadline);
    loop {
        match crate::notification::poll_take(id) {
            Ok(Some(bits)) => {
                crate::process::set_deadline(None);
                return bits;
            }
            Ok(None) => {}
            Err(()) => {
                crate::process::set_deadline(None);
                return u64::MAX; // the notification died with its creator
            }
        }
        if deadline.is_some() && crate::process::deadline_passed() {
            crate::process::set_deadline(None);
            return 0;
        }
        crate::process::block_on(crate::process::BlockReason::Notification(id));
    }
}

fn sys_ep_bind(ep_slot: u64, notif_slot: u64, bits: u64) -> u64 {
    let Some(ep) = crate::process::current_endpoint_id(ep_slot as usize) else {
        println!("[cap] DENY ep_bind (no Endpoint capability in slot {ep_slot})");
        return u64::MAX;
    };
    let to = if notif_slot == u64::MAX {
        None
    } else {
        let Some(n) = crate::process::current_notification_id(notif_slot as usize) else {
            println!("[cap] DENY ep_bind (no Notification capability in slot {notif_slot})");
            return u64::MAX;
        };
        if bits == 0 {
            return u64::MAX;
        }
        Some((n, bits))
    };
    if crate::endpoint::bind(ep, to) {
        0
    } else {
        u64::MAX
    }
}

fn sys_reply(reply_slot: u64, msg_ptr: u64, cap_slot: u64) -> u64 {
    match crate::process::current_cap_get(reply_slot as usize) {
        Some(c) if c.cap_type == xabi::cap::CapType::Reply => {}
        _ => {
            println!("[cap] DENY reply (no Reply capability in slot {reply_slot})");
            return u64::MAX;
        }
    }
    let Some((word, len, data)) = read_msg(msg_ptr) else {
        return u64::MAX;
    };
    let Ok(cap) = cap_to_send(cap_slot) else {
        return u64::MAX;
    };
    // One-shot: the reply cap is consumed whether or not the caller still waits.
    let Some(rc) = crate::process::current_cap_delete(reply_slot as usize) else {
        return u64::MAX;
    };
    let m = crate::endpoint::Message { word, cap, badge: 0, len, data, caller: None, failed: false };
    if crate::process::deliver_reply(rc.object, rc.badge, m) {
        0
    } else {
        u64::MAX // the caller is gone or was already answered
    }
}

fn sys_wait_on(addr: u64, expected: u64, timeout_ns: u64) -> u64 {
    if addr % 4 != 0 {
        return u64::MAX;
    }
    let Some(word) = user_slice(addr, 4) else {
        return u64::MAX;
    };
    // Checked and slept on without anything running in between: the kernel is
    // not preempted (interrupts are off in a syscall) — no lost wake-up.
    let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    if u64::from(value) != expected & 0xffff_ffff {
        return 2;
    }
    let deadline = if timeout_ns == u64::MAX || arch::tick_ns() == 0 {
        None
    } else {
        Some(arch::clock_ns().saturating_add(timeout_ns))
    };
    match crate::process::futex_wait(addr, deadline) {
        crate::process::WaitOutcome::Woken => 0,
        crate::process::WaitOutcome::TimedOut => 1,
    }
}

fn sys_image_find(name_ptr: u64, len: u64) -> u64 {
    let Some(name) = user_slice(name_ptr, len) else {
        return u64::MAX;
    };
    (0..crate::kmod::image_count())
        .find(|&i| crate::kmod::image_name(i).is_some_and(|n| n.as_bytes() == name))
        .map_or(u64::MAX, |i| i as u64)
}

fn sys_cap_move(src_slot: u64, dst_slot: u64) -> u64 {
    if src_slot == dst_slot {
        return u64::MAX;
    }
    let Some(cap) = crate::process::current_cap_get(src_slot as usize) else {
        return u64::MAX;
    };
    if !crate::process::current_cap_install(dst_slot as usize, cap) {
        return u64::MAX; // destination occupied/invalid: source left intact
    }
    let _ = crate::process::current_cap_delete(src_slot as usize);
    0
}

fn sys_cap_mint(src_slot: u64, dst_slot: u64, badge: u64) -> u64 {
    let Some(src) = crate::process::current_cap_get(src_slot as usize) else {
        return u64::MAX;
    };
    if src.cap_type != xabi::cap::CapType::Endpoint || src.badge != 0 || badge == 0 {
        println!("[cap] DENY cap_mint (needs an unbadged Endpoint cap and a non-zero badge)");
        return u64::MAX;
    }
    let minted = CapEntry { badge, ..src };
    if crate::process::current_cap_install(dst_slot as usize, minted) {
        0
    } else {
        u64::MAX
    }
}

fn sys_cap_grant(proc_slot: u64, src_slot: u64, dst_slot: u64) -> u64 {
    let Some(pid) = process_target(proc_slot, "cap_grant") else {
        return u64::MAX;
    };
    let Some(cap) = crate::process::current_cap_get(src_slot as usize) else {
        println!("[cap] DENY cap_grant (nothing to grant in slot {src_slot})");
        return u64::MAX;
    };
    // Every cap is copied — except Untyped, which MOVES: a copy would double
    // the budget. To keep some, UNTYPED_SPLIT first and grant the split part.
    let moves = cap.cap_type == xabi::cap::CapType::Untyped;
    if crate::process::grant_to(pid, cap, dst_slot as usize) {
        if moves {
            let _ = crate::process::current_cap_delete(src_slot as usize);
        }
        0
    } else {
        println!("[cap] DENY cap_grant (slot {dst_slot} of pid {pid} not free)");
        u64::MAX
    }
}


/// The wall clock: nanoseconds since the epoch at monotonic time 0.
/// `UNSET` = not read yet; `UNKNOWN` = the bootloader had no date.
static WALL_AT_ZERO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(WALL_UNSET);
const WALL_UNSET: u64 = u64::MAX;
const WALL_UNKNOWN: u64 = u64::MAX - 1;

/// Nanoseconds since 1970-01-01 UTC, or `u64::MAX` if unknown. The date at
/// boot (seconds, from the firmware via Limine) counts as monotonic time 0:
/// the clock starts within a second of it.
fn realtime_ns() -> u64 {
    use core::sync::atomic::Ordering;
    let mut base = WALL_AT_ZERO.load(Ordering::Relaxed);
    if base == WALL_UNSET {
        base = arch::boot_unix_time().map_or(WALL_UNKNOWN, |t| (t as u64).saturating_mul(1_000_000_000));
        // A concurrent REALTIME_SET wins over the boot value.
        let _ = WALL_AT_ZERO.compare_exchange(WALL_UNSET, base, Ordering::Relaxed, Ordering::Relaxed);
        base = WALL_AT_ZERO.load(Ordering::Relaxed);
    }
    if base == WALL_UNKNOWN || arch::tick_ns() == 0 {
        return u64::MAX;
    }
    base.saturating_add(arch::clock_ns())
}

/// Set the wall clock to `ns` (since the epoch) — `Clock` cap required.
fn sys_realtime_set(slot: u64, ns: u64) -> u64 {
    if !crate::process::current_has_clock_cap(slot as usize) {
        println!("[cap] DENY realtime_set (no Clock cap in slot {slot})");
        return u64::MAX;
    }
    let mono = arch::clock_ns();
    if arch::tick_ns() == 0 || ns < mono || ns >= WALL_UNKNOWN {
        return u64::MAX;
    }
    WALL_AT_ZERO.store(ns - mono, core::sync::atomic::Ordering::Relaxed);
    0
}
