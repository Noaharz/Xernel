//! Processes with isolated address spaces and cooperative scheduling.
//!
//! Each process owns:
//!   - a private address space (its own page table, via `arch::vspace_*`),
//!   - a user stack and heap mapped only in that space,
//!   - a **kernel thread**: a kernel stack plus a saved kernel stack pointer,
//!     so the process's in-kernel state survives while another process runs.
//!
//! A process runs in ring 3 until it makes a syscall. `SYS_YIELD` switches to
//! another process; `SYS_EXIT` ends it and runs the next. Switching means:
//! change CR3 (address space), repoint the per-process syscall kernel stack,
//! then context-switch the kernel thread (reusing `arch::switch_context`, the
//! same primitive the milestone-2.0 kernel threads used). This is cooperative —
//! a process yields voluntarily; timer-driven preemption is the next step.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use spin::Mutex;

use xabi::cap::CapType;

use crate::cap::{CapEntry, CNode};
use crate::{arch, elf, println};

const PAGE: u64 = 4096;
/// Capability-table size for a process.
/// Slots per CSpace (128 since 0.50; 64 were too few for a server with a
/// reply cap per waiting call and a few caps per client).
const CAP_SLOTS: usize = 128;
/// Highest user virtual address (exclusive). Used to validate user pointers.
const USER_ADDR_MAX: u64 = 0x0000_8000_0000_0000;
/// The PCI windows the root driver task gets capabilities over: the I/O-BAR
/// window as an `IoPort` capability and the memory-BAR window as an `IoMem`
/// capability. They cover device BARs but neither RAM, nor the kernel, nor the
/// platform's own system devices; where they lie is the architecture's
/// business (`arch::PCI_IO_WINDOW`, `arch::PCI_MMIO_WINDOW`).
const PCI_IO_BASE: u16 = arch::PCI_IO_WINDOW.0;
const PCI_IO_COUNT: u16 = arch::PCI_IO_WINDOW.1;
const PCI_MMIO_BASE: u64 = arch::PCI_MMIO_WINDOW.0;
const PCI_MMIO_LEN: u64 = arch::PCI_MMIO_WINDOW.1;
/// DMA-allocation budget granted to the root driver task as an `Untyped`
/// capability. Generous enough for real virtqueue/request buffers (tens of KiB),
/// but bounded — a driver cannot pin unbounded physical memory for DMA.
const DMA_BUDGET: u64 = 16 * 1024 * 1024;
/// CNode slots holding the two `Endpoint` capabilities every process is seeded
/// with: endpoint 0 (slot 3) carries requests from a client to a service, and
/// endpoint 1 (slot 4) carries the service's replies back. A request/reply pair
/// of unidirectional endpoints is what lets the file-service (pid 0) answer a
/// client (a spawned process with no device authority) purely over IPC.
const EP_SLOT: usize = 3;
const REPLY_EP_SLOT: usize = 4;
/// CNode slot holding the `Notification` capability every process is seeded with
/// (notification 0) — the async readiness object a service signals and a client
/// waits on.
const NOTIF_SLOT: usize = 5;
const USER_STACK_VA: u64 = 0x80_0000;
const USER_STACK_PAGES: u64 = 16;
const HEAP_START: u64 = 0x1000_0000;
const HEAP_MAX: u64 = 0x2000_0000;
const KSTACK_WORDS: usize = 4096; // 32 KiB kernel stack per process
/// What creating a process or thread costs its creator's `Untyped` budget
/// (since 0.43): the kernel stack. Kernel memory is authority — with a heap
/// that grows (0.43) an unbudgeted SPAWN loop could otherwise eat all RAM.
pub const KSTACK_COST: u64 = (KSTACK_WORDS * 8) as u64;
/// How many processes the kernel starts at boot. Like a real system, the kernel
/// boots exactly ONE init (the root, pid 0); the root then `spawn`s every other
/// process itself (see [`spawn`] / `SYS_SPAWN`). The same init binary takes a
/// role by its PID — pid 0 is the root/driver host (does the device work), any
/// other pid is a minimal child that only participates in the IPC/delegation
/// demo and never touches the framebuffer, so they do not collide.
const NUM_PROCESSES: u64 = 1;

/// Why a process is blocked — i.e. which resource it is waiting on. A blocked
/// process is skipped by the scheduler until something `wake`s exactly this
/// reason (a `SEND` to that endpoint, a `SIGNAL` to that notification).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    /// Waiting for a message on endpoint handle `h` (a blocked `RECV`).
    Endpoint(u64),
    /// Waiting for bits on notification handle `h` (a blocked `WAIT`).
    Notification(u64),
    /// `SEND` on a full endpoint `h`: waiting for a receiver to take one
    /// (or for the endpoint to die). Since 0.46.
    Space(u64),
    /// Waiting in `CALL` for the reply addressed to process `pid`.
    Reply(u64),
    /// `THREAD_JOIN`: waiting for thread `tid` to finish.
    Join(u64),
    /// `WAIT_PID`: waiting for process `pid` to end.
    Exit(u64),
    /// `WAIT_ON`: waiting on the word at user address `addr` of address space
    /// `space` (threads of one process share it).
    Futex(u64, u64),
}

#[derive(PartialEq, Eq)]
enum State {
    /// Runnable: the scheduler may switch to it.
    Ready,
    /// Parked inside a syscall, waiting on `BlockReason`. Not runnable until
    /// woken — the scheduler never picks it, so it burns no CPU (unlike the old
    /// busy-yield).
    Blocked(BlockReason),
    /// Created with `SPAWN_SUSPENDED`: exists, holds caps, never scheduled
    /// until its parent calls `RESUME`.
    Suspended,
    /// Exited; kept in the table (PIDs are never reused) but never run again.
    Done,
}

/// What the kernel recorded about a fatal ring-3 exception.
#[derive(Clone, Copy)]
pub struct Fault {
    pub kind: u64,
    pub addr: u64,
    pub ip: u64,
    pub code: u64,
    pub vector: u64,
}

struct Process {
    pid: u64,
    space: u64,
    entry: u64,
    user_stack_top: u64,
    heap_break: u64,
    _kstack: Vec<u64>, // owns the kernel stack memory
    ksp: u64,          // saved kernel stack pointer (for context switch)
    kstack_top: u64,   // top of the kernel stack (for syscall entry)
    state: State,
    caps: CNode, // this process's capability space (its only authority)
    /// Pointer to the environment block in the child's address space (HEAP_START).
    /// `0` means no environment was provided.
    envp_user: u64,
    /// Length of the environment block in bytes.
    envp_len: u64,
    /// Ring buffer capturing this process's stdout/stderr output. Readable by
    /// any process that knows this PID (via `SYS_LOG_READ`). 64 KiB per process.
    log_buf: VecDeque<u8>,
    /// Exit code passed to `exit()` or set by `kill()`. Only meaningful when
    /// `state == Done`. Convention: 0 = normal, 15 = SIGTERM, 9 = SIGKILL.
    exit_code: u64,
    /// Endpoint the kernel reports a fatal fault of this process to (set by a
    /// holder of its `Process` cap via `FAULT_SET`).
    /// `(endpoint id, badge)`: the badge of the cap given to FAULT_SET is
    /// stamped on the report, so the handler knows unforgeably whose it is.
    fault_ep: Option<(u64, u64)>,
    /// The fatal fault that killed this process, if any (`FAULT_INFO`).
    fault: Option<Fault>,
    /// Sequence number of this process's current/last `CALL`. A reply is
    /// accepted only for the matching number, so a stale or copied reply cap
    /// can never answer a later call.
    call_seq: u64,
    /// The reply to the current `CALL`, once a server delivered it.
    reply: Option<crate::endpoint::Message>,
    /// Thread-group id: the pid of the process this thread belongs to (its
    /// own pid for the main thread). Caps, heap, environment, log and fault
    /// channel are the group's and live in the leader's entry.
    tgid: u64,
    /// First argument (`rdi`) for the thread's entry function.
    user_arg: u64,
    /// The thread pointer (x86_64: FS base), switched with the thread.
    tls: u64,
    /// `WAIT_ON` timeout: wake at this `clock_ns` even if nobody calls WAKE.
    deadline: Option<u64>,
    /// Set by `WAKE` (as opposed to a timeout).
    futex_woken: bool,
    /// Frame objects mapped into this process's space (`FRAME_ALLOC`,
    /// `MAP_FRAME`) — each mapping is a reference until the space is
    /// destroyed (kept on the group leader).
    shared: Vec<u64>,
    /// Where this process's budget came from (the origin of its `Untyped`
    /// caps), recorded at death: what it paid for flows back there when the
    /// objects are freed later.
    budget_parent: Option<u64>,
    /// A finished thread whose exit code was collected by `THREAD_JOIN`.
    joined: bool,
    /// Who paid for the kernel stack (refunded when it is freed).
    kstack_payer: Option<u64>,
    /// Next free address in this space's DMA and shared-frame windows.
    next_dma_va: u64,
    next_shared_va: u64,
    /// A kernel module (since 0.56, see `kmod`): runs in kernel mode from
    /// `entry`, never in user mode; the kernel trusts its pointers.
    kmod: bool,
}

/// The per-space windows the kernel picks mapping addresses from.
pub enum VaWindow {
    /// `DMA_ALLOC` buffers: `[0x6000_0000, 0x7000_0000)`.
    Dma,
    /// Shared frame objects (`FRAME_ALLOC`, `MAP_FRAME`):
    /// `[0x7000_0000, 0x8000_0000)`.
    Shared,
}

/// Reserve `len` bytes in window `w` of the current process's space; the base.
/// Addresses are not reused within a space (no unmap yet), but every space
/// has the whole window to itself.
pub fn current_take_va(w: VaWindow, len: u64) -> Option<u64> {
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let lead = s.lead();
    let p = &mut s.procs[lead];
    let (next, end) = match w {
        VaWindow::Dma => (&mut p.next_dma_va, 0x7000_0000),
        VaWindow::Shared => (&mut p.next_shared_va, 0x8000_0000),
    };
    let base = *next;
    let top = base.checked_add(len).filter(|&t| t <= end)?;
    *next = top;
    Some(base)
}

impl Scheduler {
    /// Index of the thread this CPU runs (since 0.48 there is one per CPU).
    fn cur(&self) -> usize {
        self.cpus[arch::cpu_id()].expect("no process on this CPU")
    }

    /// Is process `i` the current one of some CPU (running, or idling in
    /// the kernel on its stack)? Such a process is never picked by another
    /// CPU, and its kernel stack and address space are never freed.
    fn running(&self, i: usize) -> bool {
        self.cpus.contains(&Some(i))
    }

    /// Index of the current thread's group leader — where the shared process
    /// state (caps, heap, environment, log, fault channel) lives.
    fn lead(&self) -> usize {
        let cur = self.cur();
        let tgid = self.procs[cur].tgid;
        self.procs.iter().position(|p| p.pid == tgid).unwrap_or(cur)
    }
}

struct Scheduler {
    /// Processes are **boxed** so a `Process` never moves once created: the
    /// scheduler keeps saved kernel-stack pointers and switches contexts into
    /// these structs, and `spawn` grows this vector at runtime — a reallocation
    /// must not relocate existing processes.
    procs: Vec<Box<Process>>,
    /// Per CPU: index of the process it runs (`None`: idle).
    cpus: [Option<usize>; crate::smp::MAX_CPUS],
    /// Per CPU: index it ran last — where its round-robin search continues.
    last: [usize; crate::smp::MAX_CPUS],
    /// Monotonic PID counter. The kernel boots pid 0; every `spawn` hands out the
    /// next id. Never reused (exited processes stay in `procs`, marked `Done`).
    next_pid: u64,
}

static SCHED: Mutex<Option<Scheduler>> = Mutex::new(None);

fn page_up(x: u64) -> u64 {
    (x + PAGE - 1) & !(PAGE - 1)
}

/// First-run entry of a process's kernel thread: the scheduler has already made
/// this process current (CR3, kernel stack set), so just drop into its user
/// space.
extern "C" fn trampoline() -> ! {
    let (entry, stack_top, arg) = {
        let guard = SCHED.lock();
        let s = guard.as_ref().expect("no scheduler");
        let p = &s.procs[s.cur()];
        (p.entry, p.user_stack_top, p.user_arg)
    };
    // Leaving the kernel for user mode: give the big kernel lock back.
    crate::smp::bkl_unlock();
    // SAFETY: CR3 is this process's space; entry/stack are user-mapped; syscall
    // MSRs initialised. `arg` arrives in rdi (0 for a process's main thread).
    unsafe { arch::enter_user_arg(entry, stack_top, arg) }
}

/// First run of a kernel module (since 0.56): call its main function right
/// here, in kernel mode. It keeps the big kernel lock — like any kernel code
/// path — and gives the CPU up only by blocking or yielding.
extern "C" fn kmod_trampoline() -> ! {
    let entry = {
        let guard = SCHED.lock();
        let s = guard.as_ref().expect("no scheduler");
        s.procs[s.cur()].entry
    };
    // SAFETY: `entry` was stored from a `fn() -> !` by `create_kmod`.
    let main: fn() -> ! = unsafe { core::mem::transmute(entry as usize) };
    main()
}

fn create(pid: u64, module: &[u8]) -> Option<Process> {
    let kstack = new_kstack()?;
    let space = arch::vspace_new()?;
    let loaded = elf::load(module, space).ok().filter(|_| {
        (0..USER_STACK_PAGES).all(|i| arch::vspace_alloc_map(space, USER_STACK_VA + i * PAGE, true, false))
    });
    let Some(entry) = loaded else {
        // SAFETY: the space was never active and nothing else knows it.
        unsafe { arch::vspace_destroy(space) };
        return None;
    };
    let user_stack_top = (USER_STACK_VA + USER_STACK_PAGES * PAGE) - 16 + xabi::ENTRY_SP_MOD16;
    Some(new_process(pid, space, entry, user_stack_top, kstack, trampoline, false))
}

/// A kernel module as a kernel thread (since 0.56): no image to load, it
/// starts at `main` in kernel mode. It still gets an address space of its
/// own — empty, for an environment block and so that switching to it is
/// like switching to any process.
fn create_kmod(pid: u64, main: fn() -> !) -> Option<Process> {
    let kstack = new_kstack()?;
    let space = arch::vspace_new()?;
    Some(new_process(pid, space, main as usize as u64, 0, kstack, kmod_trampoline, true))
}

fn new_process(
    pid: u64,
    space: u64,
    entry: u64,
    user_stack_top: u64,
    mut kstack: Vec<u64>,
    start: extern "C" fn() -> !,
    kmod: bool,
) -> Process {
    let ksp = arch::init_thread_stack(&mut kstack, start);
    let kstack_top = kstack.as_ptr_range().end as u64 & !0xf;
    // Grows on demand up to LOG_BUF_CAP; most processes log little, and an
    // up-front 64 KiB per process exhausted the kernel heap once a handful of
    // servers ran.
    let log_buf = VecDeque::new();
    Process {
        pid,
        space,
        entry,
        user_stack_top,
        heap_break: HEAP_START,
        _kstack: kstack,
        ksp,
        kstack_top,
        state: State::Ready,
        caps: seed_caps(pid),
        envp_user: 0,
        envp_len: 0,
        log_buf,
        exit_code: 0,
        fault_ep: None,
        fault: None,
        call_seq: 0,
        reply: None,
        tgid: pid,
        user_arg: 0,
        tls: 0,
        deadline: None,
        futex_woken: false,
        shared: Vec::new(),
        budget_parent: None,
        joined: false,
        kstack_payer: None,
        next_dma_va: 0x6000_0000,
        next_shared_va: 0x7000_0000,
        kmod,
    }
}

/// Create the process for image `index` (`kmod::image`): load a boot
/// module, or start a kernel module as a kernel thread.
fn create_image(pid: u64, index: u64) -> Option<Process> {
    let index = (index & !xabi::nr::SPAWN_SUSPENDED) as usize;
    match crate::kmod::image(index)? {
        crate::kmod::Image::Elf(module) => create(pid, module),
        crate::kmod::Image::Builtin(b) => {
            let p = create_kmod(pid, b.entry)?;
            println!("[kmod] {} laeuft im Kern (pid {pid}, Image {index})", b.name);
            Some(p)
        }
    }
}

/// Build a process's initial capability space. The root task (pid 0) is the
/// system's first driver host, so it is granted device authority directly —
/// here, an `IoPort` capability over the PCI I/O window. Every other process
/// starts with an empty CNode and receives authority only by delegation. A more
/// mature system would derive even the root's caps from firmware/a manifest
/// rather than hardcoding them.
fn seed_caps(pid: u64) -> CNode {
    let mut caps = CNode::new(CAP_SLOTS);
    // Every process shares the request/reply endpoint pair so a client and a
    // service can rendezvous; these are the only capabilities a spawned client
    // starts with. Everything else it would gain by delegation over an endpoint.
    let _ = caps.insert(EP_SLOT, CapEntry::endpoint(0));
    let _ = caps.insert(REPLY_EP_SLOT, CapEntry::endpoint(1));
    let _ = caps.insert(NOTIF_SLOT, CapEntry::notification(0));
    if pid == 0 {
        let _ = caps.insert(0, CapEntry::io_port(PCI_IO_BASE, PCI_IO_COUNT));
        let _ = caps.insert(1, CapEntry::io_mem(PCI_MMIO_BASE, PCI_MMIO_LEN));
        let _ = caps.insert(2, CapEntry::untyped(DMA_BUDGET));
        let _ = caps.insert(xabi::cap::ROOT_CLOCK_SLOT as usize, CapEntry::clock());
    }
    caps
}

/// Does the currently running process hold a capability authorizing a
/// `size`-byte I/O-port access at `port`? The port-I/O syscalls consult this —
/// there is no ambient permission to touch hardware ports.
pub fn current_authorizes_port(port: u16, size: u8) -> bool {
    let guard = SCHED.lock();
    guard
        .as_ref()
        .is_some_and(|s| s.procs[s.lead()].caps.authorizes_port(port, size))
}

/// Does the currently running process hold a capability authorizing a mapping
/// of the physical range `[phys, phys+len)`? Consulted by `SYS_IOMAP`.
pub fn current_authorizes_mmio(phys: u64, len: u64) -> bool {
    let guard = SCHED.lock();
    guard
        .as_ref()
        .is_some_and(|s| s.procs[s.lead()].caps.authorizes_mmio(phys, len))
}

/// Does the current process hold any device authority (an `IoMem` or
/// `IoPort` cap)? Gates `FRAME_PHYS`.
pub fn current_has_device_cap() -> bool {
    let guard = SCHED.lock();
    guard.as_ref().is_some_and(|s| s.procs[s.lead()].caps.has_device_cap())
}

/// Charge `amount` bytes against the current process's `Untyped` budget,
/// returning `true` if it had enough. Consulted by `SYS_DMA_ALLOC` — a driver
/// can pin only as much DMA memory as its budget allows.
pub fn current_charge_untyped(amount: u64) -> bool {
    let mut guard = SCHED.lock();
    guard.as_mut().is_some_and(|s| {
        let cur = s.lead();
        s.procs[cur].caps.charge_untyped(amount)
    })
}

/// Refund `amount` bytes to the current process's `Untyped` budget, undoing a
/// charge whose allocation later failed.
pub fn current_refund_untyped(amount: u64) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let cur = s.lead();
        s.procs[cur].caps.refund_untyped(amount);
    }
}

/// A normalized description of the capability in slot `slot` of the current
/// process, or `None` if the slot is empty/out of range. Backs
/// `SYS_CAP_IDENTIFY`, letting a process enumerate its own authority.
pub fn current_cap_describe(slot: usize) -> Option<(u8, u64, u64)> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    s.procs[s.lead()].caps.get(slot).ok().map(|c| c.describe())
}

/// If the current process holds an `Endpoint` capability in slot `slot`, return
/// the endpoint id it names. Backs `SYS_SEND`/`SYS_RECV` — a process can only
/// reach an endpoint it has a capability for.
pub fn current_endpoint_id(slot: usize) -> Option<u64> {
    current_endpoint(slot).map(|(id, _)| id)
}

/// `(endpoint id, badge)` of the `Endpoint` cap in `slot`.
pub fn current_endpoint(slot: usize) -> Option<(u64, u64)> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    let cap = s.procs[s.lead()].caps.get(slot).ok()?;
    (cap.cap_type == CapType::Endpoint).then_some((cap.object, cap.badge))
}

/// If the current process holds a `Notification` capability in slot `slot`,
/// return the notification id it names. Backs `SYS_SIGNAL`/`SYS_WAIT` — a process
/// can only reach a notification it has a capability for.
pub fn current_notification_id(slot: usize) -> Option<u64> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    let cap = s.procs[s.lead()].caps.get(slot).ok()?;
    (cap.cap_type == CapType::Notification).then_some(cap.object)
}

/// If the current process holds a `Frame` capability in slot `slot`, return the
/// physical base and page count it names (`(phys, pages)`). Backs
/// `SYS_MAP_FRAME` — a process can only map a frame it has a capability for.
/// The process named by the `Token` capability in slot `slot` (0.50).
/// The IRQ handler handle in `slot`, if it holds an `IrqHandler` cap.
pub fn current_irq_handler(slot: usize) -> Option<u64> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    let c = s.procs[s.lead()].caps.get(slot).ok()?;
    (c.cap_type == CapType::IrqHandler).then_some(c.object)
}

pub fn current_token_pid(slot: usize) -> Option<u64> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    let c = s.procs[s.lead()].caps.get(slot).ok()?;
    (c.cap_type == CapType::Token).then_some(c.object)
}

/// The pid that names the calling process (its thread group's leader).
pub fn current_group_pid() -> Option<u64> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    Some(s.procs[s.lead()].pid)
}

/// Does slot `slot` of the current process hold a `Clock` capability?
pub fn current_has_clock_cap(slot: usize) -> bool {
    let guard = SCHED.lock();
    guard
        .as_ref()
        .and_then(|s| s.procs[s.lead()].caps.get(slot).ok())
        .is_some_and(|c| c.cap_type == CapType::Clock)
}

pub fn current_frame_cap(slot: usize) -> Option<(u64, u64)> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    let cap = s.procs[s.lead()].caps.get(slot).ok()?;
    (cap.cap_type == CapType::Frame).then_some((cap.object, cap.badge))
}

/// Read (a copy of) the capability in slot `slot` of the current process, for
/// granting it over an endpoint. `None` if the slot is empty/out of range.
/// The PID named by the `Process` capability in slot `slot` of the current
/// process, or `None` if that slot holds no such capability. This is the single
/// gate for every operation one process performs on another: no capability, no
/// authority — not even to ask whether the target is alive.
pub fn current_process_pid(slot: usize) -> Option<u64> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    s.procs[s.lead()].caps.get(slot).ok()?.process_pid()
}

/// Copy `cap` into slot `dst_slot` of the process `target_pid`. Backs
/// `SYS_CAP_GRANT`: it is how a parent equips a child with authority it did not
/// get from `seed_caps` — before or after the child first runs, which is what
/// makes a freshly spawned program useful at all. Returns `false` if the PID is
/// unknown or the destination slot is occupied or out of range (capabilities
/// are never silently overwritten).
pub fn grant_to(target_pid: u64, cap: CapEntry, dst_slot: usize) -> bool {
    let mut guard = SCHED.lock();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let Some(p) = s.procs.iter_mut().find(|p| p.pid == target_pid) else {
        return false;
    };
    p.caps.insert(dst_slot, cap).is_ok()
}

pub fn current_cap_get(slot: usize) -> Option<CapEntry> {
    let guard = SCHED.lock();
    let s = guard.as_ref()?;
    s.procs[s.lead()].caps.get(slot).ok()
}

/// Remove and return the capability in slot `slot` of the current process, or
/// `None` if the slot is empty/out of range. The destroying half of a cap's
/// lifetime — backs `SYS_FRAME_DROP`.
pub fn current_cap_delete(slot: usize) -> Option<CapEntry> {
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let cur = s.lead();
    s.procs[cur].caps.delete(slot).ok()
}

/// Install a delegated capability into slot `slot` of the current process.
/// Returns false if the slot is occupied or out of range (capabilities are
/// never silently overwritten). This is the receiving half of delegation.
/// Is `slot` an existing, empty slot of the current process?
pub fn current_slot_free(slot: usize) -> bool {
    let guard = SCHED.lock();
    guard.as_ref().is_some_and(|s| s.procs[s.lead()].caps.is_free(slot))
}

/// Move `bytes` of budget from the `Untyped` cap in `src` into a new `Untyped`
/// cap in the empty slot `dst`. The total never grows: this is how budget is
/// handed on, instead of copying an `Untyped` cap.
pub fn current_untyped_split(src: usize, dst: usize, bytes: u64) -> bool {
    let mut guard = SCHED.lock();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let lead = s.lead();
    let caps = &mut s.procs[lead].caps;
    let Ok(mut u) = caps.get(src) else {
        return false;
    };
    if u.cap_type != CapType::Untyped || u.object < bytes || bytes == 0 || !caps.is_free(dst) {
        return false;
    }
    // The new cap remembers where its budget came from: if whoever ends up
    // holding it dies, the unspent rest flows back here (see on_group_death).
    let origin = CapEntry { badge: s.procs[lead].pid + 1, ..CapEntry::untyped(bytes) };
    let caps = &mut s.procs[lead].caps;
    if caps.insert(dst, origin).is_err() {
        return false;
    }
    u.object -= bytes;
    let _ = caps.delete(src);
    let _ = caps.insert(src, u);
    true
}

pub fn current_cap_install(slot: usize, cap: CapEntry) -> bool {
    let mut guard = SCHED.lock();
    guard.as_mut().is_some_and(|s| {
        let cur = s.lead();
        s.procs[cur].caps.insert(slot, cap).is_ok()
    })
}

/// Make process at index `i` the active one: switch its address space and
/// syscall kernel stack. Returns its saved kernel stack pointer. Caller must
/// hold the scheduler lock; the actual context switch happens after releasing
/// it.
fn activate(s: &mut Scheduler, i: usize) -> u64 {
    let me = arch::cpu_id();
    s.cpus[me] = Some(i);
    s.last[me] = i;
    let p = &s.procs[i];
    arch::set_kernel_stack(p.kstack_top);
    arch::set_tls(p.tls);
    crate::kmod::set_active(p.kmod);
    // SAFETY: `p.space` is a valid address space (kernel half shared). We are
    // running on the kernel stack in the shared higher half, so the CR3 change
    // keeps our code and stack mapped.
    unsafe { arch::vspace_switch(p.space) };
    p.ksp
}

/// Index of the next **ready** process after `current` (round-robin), or `None`
/// if nobody is runnable. Blocked and Done processes are skipped — this is what
/// makes blocking real: a parked waiter is simply not a candidate.
fn pick_next(s: &mut Scheduler) -> Option<usize> {
    promote_deadlines(s);
    let n = s.procs.len();
    let start = s.last[arch::cpu_id()];
    (1..=n)
        .map(|off| (start + off) % n)
        .find(|&i| s.procs[i].state == State::Ready && !s.running(i))
}

/// A timed waiter whose deadline has passed is runnable again.
fn promote_deadlines(s: &mut Scheduler) {
    if s.procs.iter().any(|p| p.deadline.is_some()) {
        let now = arch::clock_ns();
        for p in s.procs.iter_mut() {
            if matches!(p.state, State::Blocked(_)) && p.deadline.is_some_and(|d| now >= d) {
                p.state = State::Ready;
            }
        }
    }
}

/// Per CPU: the saved context of its idle loop ([`cpu_loop`]) — where a CPU
/// goes when its process blocks or ends and nothing else is runnable.
static IDLE_KSP: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CPUS];

/// The scheduling loop of one CPU, on that CPU's boot stack (SMP, 0.48):
/// run whatever is ready; with nothing ready, halt in the kernel's own
/// address space with the kernel lock released. Idling here — not on the
/// stack of the process that just blocked or died — leaves that process
/// free to resume on any CPU, and its stack and address space free to be
/// torn down. Called with the big kernel lock held; never returns.
pub fn cpu_loop() -> ! {
    let me = arch::cpu_id();
    loop {
        // Device interrupts that came in while this CPU idled (0.53).
        crate::irq::deliver();
        let (next, over) = {
            let mut guard = SCHED.lock();
            match guard.as_mut() {
                Some(s) => match pick_next(s) {
                    Some(i) => (Some(activate(s, i)), false),
                    None => {
                        let busy = s.cpus.iter().any(Option::is_some)
                            || s.procs.iter().any(|p| p.state == State::Ready);
                        let timed = s.procs.iter().any(|p| p.deadline.is_some() && matches!(p.state, State::Blocked(_)));
                        (None, !busy && !timed)
                    }
                },
                None => (None, false),
            }
        };
        if over {
            finished();
        }
        match next {
            Some(ksp) => {
                let save = IDLE_KSP[me].as_ptr();
                // SAFETY: a process kernel stack prepared by `init_thread_stack`
                // or saved by `switch_context`; our own context is saved for
                // the next time this CPU has nothing to do.
                unsafe { arch::switch_context(save, ksp) };
            }
            None => crate::smp::idle_unlocked(),
        }
    }
}

/// Leave the current thread's CPU (it blocks or ended): run the next ready
/// process, or this CPU's idle loop. `save` receives the current context
/// (`None`: the thread is gone, its context is discarded). Returns when a
/// CPU picks the saved thread again.
fn switch_away(save: Option<*mut u64>) {
    let me = arch::cpu_id();
    let next_ksp = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        match pick_next(s) {
            Some(i) => activate(s, i),
            None => {
                s.cpus[me] = None;
                // SAFETY: the kernel's own space: every process space may now
                // be torn down while this CPU idles.
                unsafe { arch::vspace_switch(arch::vspace_kernel()) };
                IDLE_KSP[me].load(core::sync::atomic::Ordering::Relaxed)
            }
        }
    };
    let mut discard = 0u64;
    let save = save.unwrap_or(&mut discard);
    // SAFETY: `next_ksp` is a saved or prepared context (a process or this
    // CPU's idle loop); the big kernel lock is held across the switch, so
    // nobody resumes the saved thread before its context is complete.
    unsafe { arch::switch_context(save, next_ksp) };
}

/// Create the processes and start running them. Never returns.
pub fn run() -> ! {
    arch::init_syscalls();
    let module = arch::init_module().expect("init boot module missing");
    println!("[xernel] init module: {} bytes", module.len());
    for i in 0..crate::kmod::image_count() {
        match crate::kmod::image(i) {
            Some(crate::kmod::Image::Elf(m)) => {
                println!("[xernel] image {}: {} ({} bytes)", i, crate::kmod::image_name(i).unwrap_or("?"), m.len());
            }
            Some(crate::kmod::Image::Builtin(b)) => {
                println!("[xernel] image {}: {} (Kern-Modul {})", i, b.image, b.name);
            }
            None => {}
        }
    }
    let mut list = [0u8; 64];
    let n = crate::kmod::list(&mut list);
    println!(
        "[xernel] Kern-Module: {}",
        if n == 0 { "keine" } else { core::str::from_utf8(&list[..n]).unwrap_or("?") }
    );

    let mut procs = Vec::new();
    for pid in 0..NUM_PROCESSES {
        let p = create(pid, module).expect("failed to create process");
        println!(
            "[xernel] process {} ready: cr3={:#x} entry={:#x}",
            pid, p.space, p.entry
        );
        procs.push(Box::new(p));
    }

    *SCHED.lock() = Some(Scheduler {
        procs,
        cpus: [None; crate::smp::MAX_CPUS],
        last: [NUM_PROCESSES as usize - 1; crate::smp::MAX_CPUS],
        next_pid: NUM_PROCESSES,
    });
    // The boot stack becomes this CPU's idle loop; it picks the root first.
    cpu_loop()
}

/// Create a new process at runtime and add it to the scheduler as `Ready`,
/// returning its PID. This is how userland grows the process table: the kernel
/// boots only the root, which `spawn`s every other process. The newcomer runs
/// in its own fresh address space with a freshly seeded capability space
/// (`seed_caps`); it is picked up by the round-robin scheduler the next time the
/// caller yields, blocks, or exits.
///
/// `module_index` selects which program to launch: an index into the boot
/// modules in the stable order the HAL defines (`arch::module_by_index`), where
/// 0 is always the boot init image. An index nobody loaded is a failure, not a
/// silent fallback to init — a caller that asks for a program Xernel does not
/// have must find that out, not get a different program.
///
/// Returns `None` if the image is missing or process creation fails.
/// Give back the kernel stacks of processes that have exited. A process cannot
/// free its own stack in `exit` (it is still running on it), so the next spawn
/// does it: a `Done` process never runs again. Its record (exit code, log,
/// fault) stays for `WAIT_PID`/`LOG_READ`/`FAULT_INFO`.
fn reap_stacks(s: &mut Scheduler) {
    let busy: Vec<usize> = s.cpus.iter().flatten().copied().collect();
    let mut refunds = Vec::new();
    for (i, p) in s.procs.iter_mut().enumerate() {
        if !busy.contains(&i) && p.state == State::Done && !p._kstack.is_empty() {
            p._kstack = Vec::new();
            if let Some(payer) = p.kstack_payer.take() {
                refunds.push(payer);
            }
        }
    }
    for payer in refunds {
        refund_to(s, payer, KSTACK_COST);
    }
}

/// A zeroed kernel stack, or `None` if the heap cannot grow (RAM full):
/// creation fails instead of the kernel panicking.
fn new_kstack() -> Option<Vec<u64>> {
    let mut v = Vec::new();
    v.try_reserve_exact(KSTACK_WORDS).ok()?;
    v.resize(KSTACK_WORDS, 0);
    Some(v)
}

/// Charge the current process for a new kernel stack; `Some(payer)`.
fn charge_kstack(s: &mut Scheduler) -> Option<u64> {
    let lead = s.lead();
    if !s.procs[lead].caps.charge_untyped(KSTACK_COST) {
        crate::println!("[cap] DENY spawn/thread_create (Untyped budget: a kernel stack costs {KSTACK_COST} bytes)");
        return None;
    }
    Some(s.procs[lead].pid)
}

/// Tear down the address spaces of process groups that have fully ended
/// (since 0.40): every page the space owns (image, stack, heap, environment)
/// and its page tables go back to the frame pool. A space is never destroyed
/// while it is active — a dying process runs on it until it switches away —
/// so this runs later, from whoever comes next (spawn, wait, kill). Returns
/// the frame objects those spaces had mapped: the caller sweeps them.
fn reap_spaces(s: &mut Scheduler) -> Vec<u64> {
    reap_stacks(s);
    // A space loaded on any CPU stays: every CPU runs (or idles) on the space
    // of its current process.
    let active: Vec<u64> = s.cpus.iter().flatten().map(|&i| s.procs[i].space).collect();
    let mut unmapped = Vec::new();
    for i in 0..s.procs.len() {
        let (tgid, space) = (s.procs[i].tgid, s.procs[i].space);
        if s.procs[i].pid != tgid || space == 0 || active.contains(&space) {
            continue;
        }
        if s.procs.iter().any(|p| p.tgid == tgid && p.state != State::Done) {
            continue;
        }
        // SAFETY: every thread of the group is Done (never scheduled again)
        // and the space is not the active one.
        unsafe { arch::vspace_destroy(space) };
        for p in s.procs.iter_mut().filter(|p| p.tgid == tgid) {
            p.space = 0;
        }
        unmapped.append(&mut s.procs[i].shared);
    }
    forget_records(s);
    unmapped
}

/// Drop the records of ended processes nobody can ask about any more: no
/// `Process` cap names them (in any CNode, undelivered reply or queued
/// message), so no one can wait for them, read their log or their fault.
/// Finished threads go once joined, or with their process. Without this every
/// process that ever ran kept a few KiB of kernel heap (CNode, log, record)
/// forever — a fixed-size heap ran out after a few hundred spawns.
fn forget_records(s: &mut Scheduler) {
    let named = |pid: u64| {
        let is_it = |c: &CapEntry| c.process_pid() == Some(pid);
        s.procs.iter().any(|p| {
            (0..p.caps.len()).any(|i| p.caps.get(i).is_ok_and(|c| is_it(&c)))
                || p.reply.as_ref().is_some_and(|m| m.cap.as_ref().is_some_and(is_it))
        }) || crate::endpoint::any_queued_cap(is_it)
    };
    let gone = |p: &Process| p.state == State::Done && p._kstack.is_empty();
    let mut forget = Vec::new();
    for p in s.procs.iter() {
        if p.pid == 0 || !gone(p) {
            continue;
        }
        let leader_forgettable = |tgid: u64| {
            s.procs.iter().find(|l| l.pid == tgid).is_none_or(|l| gone(l) && l.space == 0 && !named(tgid))
        };
        let ok = if p.pid == p.tgid {
            p.space == 0
                && !named(p.pid)
                && s.procs.iter().filter(|t| t.tgid == p.pid && t.pid != p.pid).all(|t| gone(t))
        } else {
            p.joined || leader_forgettable(p.tgid)
        };
        if ok {
            forget.push(p.pid);
        }
    }
    if forget.is_empty() {
        return;
    }
    for p in s.procs.iter().filter(|p| forget.contains(&p.pid)) {
        if let Some(up) = p.budget_parent {
            crate::frame_ref::repoint(p.pid, up);
        }
    }
    let pids: Vec<Option<u64>> = s.cpus.iter().map(|c| c.map(|i| s.procs[i].pid)).collect();
    s.procs.retain(|p| !forget.contains(&p.pid));
    for (slot, pid) in s.cpus.iter_mut().zip(pids) {
        *slot = pid.and_then(|pid| s.procs.iter().position(|p| p.pid == pid));
    }
}

/// Reap whatever has ended (see [`reap_spaces`]) and sweep what that freed.
/// Call without the scheduler lock held.
pub fn reap() {
    let unmapped = {
        let mut guard = SCHED.lock();
        match guard.as_mut() {
            Some(s) => reap_spaces(s),
            None => return,
        }
    };
    sweep_frames(unmapped);
}

/// Give `bytes` of budget back to process `tgid` — or, if it has ended (or
/// holds no `Untyped` cap any more), up the chain to where its budget came
/// from. Lost only when the chain ends (the kernel's own budget is not
/// tracked). Called with the scheduler locked.
fn refund_to(s: &mut Scheduler, mut tgid: u64, bytes: u64) {
    for _ in 0..s.procs.len() {
        let Some(p) = s.procs.iter_mut().find(|p| p.pid == tgid) else {
            return;
        };
        let has_untyped = (0..p.caps.len()).any(|i| p.caps.get(i).is_ok_and(|c| c.cap_type == CapType::Untyped));
        if p.state != State::Done && has_untyped {
            p.caps.refund_untyped(bytes);
            return;
        }
        match p.budget_parent {
            Some(up) => tgid = up,
            None => return,
        }
    }
}

/// Objects paid for by `payer` were freed: return their cost (see
/// [`refund_to`]).
pub fn refund(payer: u64, bytes: u64) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        refund_to(s, payer, bytes);
    }
}

/// Free every frame object in `candidates` that nothing references any more
/// (see `frame_ref`): no `Frame` cap in any CNode, none in a queued message or
/// undelivered reply, no mapping in a space that still exists. Call without
/// the scheduler lock held.
pub fn sweep_frames(mut candidates: Vec<u64>) {
    candidates.sort_unstable();
    candidates.dedup();
    for phys in candidates {
        if !crate::frame_ref::is_object(phys) {
            continue;
        }
        let names = |c: &CapEntry| c.frame_object() == Some(phys);
        let held = {
            let guard = SCHED.lock();
            guard.as_ref().is_some_and(|s| {
                s.procs.iter().any(|p| {
                    (0..p.caps.len()).any(|i| p.caps.get(i).is_ok_and(|c| names(&c)))
                        || (p.space != 0 && p.shared.contains(&phys))
                        || p.reply.as_ref().is_some_and(|m| m.cap.as_ref().is_some_and(names))
                })
            })
        };
        if !held && !crate::endpoint::any_queued_cap(names) {
            if let Some((pages, payer)) = crate::frame_ref::release(phys) {
                refund(payer, pages * PAGE);
            }
        }
    }
}

/// The current process mapped frame object `phys` (`FRAME_ALLOC`,
/// `MAP_FRAME`): that mapping is a reference until its space is destroyed.
pub fn current_note_shared(phys: u64) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let lead = s.lead();
        if !s.procs[lead].shared.contains(&phys) {
            s.procs[lead].shared.push(phys);
        }
    }
}

/// A capability left the system (deleted, dropped on receive, carried by a
/// message nobody will read): if it named a frame object, sweep it.
pub fn cap_dropped(cap: Option<CapEntry>) {
    if let Some(phys) = cap.and_then(|c| c.frame_object()) {
        sweep_frames(alloc::vec![phys]);
    }
}

pub fn spawn(module_index: u64, cap_slot: u64) -> Option<u64> {
    reap();
    let suspended = module_index & xabi::nr::SPAWN_SUSPENDED != 0;
    crate::kmod::image((module_index & !xabi::nr::SPAWN_SUSPENDED) as usize)?;
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let pid = s.next_pid;
    let payer = charge_kstack(s)?;
    let Some(mut p) = create_image(pid, module_index) else {
        refund_to(s, payer, KSTACK_COST);
        return None;
    };
    p.kstack_payer = Some(payer);
    if suspended {
        p.state = State::Suspended;
    }
    if install_process_cap(s, pid, cap_slot).is_none() {
        discard(s, p);
        return None;
    }
    s.procs.push(Box::new(p));
    s.next_pid += 1;
    Some(pid)
}

/// Hand the spawning process a `Process` capability for its new child. Called
/// with the scheduler already locked, before the child is pushed, so a bad
/// destination slot aborts the spawn instead of leaving a process nobody holds
/// a handle to. `cap_slot == u64::MAX` means the caller deliberately wants no
/// handle — a fire-and-forget child it can never touch again.
fn install_process_cap(s: &mut Scheduler, pid: u64, cap_slot: u64) -> Option<()> {
    if cap_slot == u64::MAX {
        return Some(());
    }
    let cur = s.lead();
    s.procs[cur]
        .caps
        .insert(cap_slot as usize, CapEntry::process(pid))
        .ok()
}

/// Like [`spawn`], but also copies an environment block from the parent's
/// address space into the child. `envp_ptr`/`envp_len` point into the
/// **caller's** (parent's) address space; the data is copied page-by-page into
/// the child's heap at `HEAP_START`. The child can later retrieve the pointer
/// via `SYS_GETENVP`. Returns the new PID, or `u64::MAX` on failure.
pub fn spawn_env(module_index: u64, envp_ptr: u64, envp_len: u64, cap_slot: u64) -> Option<u64> {
    if envp_len == 0 || envp_ptr == 0 {
        return spawn(module_index, cap_slot);
    }
    let suspended = module_index & xabi::nr::SPAWN_SUSPENDED != 0;
    reap();
    crate::kmod::image((module_index & !xabi::nr::SPAWN_SUSPENDED) as usize)?;
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let pid = s.next_pid;
    let payer = charge_kstack(s)?;
    let Some(mut p) = create_image(pid, module_index) else {
        refund_to(s, payer, KSTACK_COST);
        return None;
    };
    p.kstack_payer = Some(payer);
    if suspended {
        p.state = State::Suspended;
    }
    if fill_env(&mut p, envp_ptr, envp_len).is_none() || install_process_cap(s, pid, cap_slot).is_none() {
        discard(s, p);
        return None;
    }
    s.procs.push(Box::new(p));
    s.next_pid += 1;
    Some(pid)
}

/// A process that was created but will never run: give its space back.
fn discard(s: &mut Scheduler, p: Process) {
    // SAFETY: never active, never published.
    unsafe { arch::vspace_destroy(p.space) };
    if let Some(payer) = p.kstack_payer {
        refund_to(s, payer, KSTACK_COST);
    }
}

/// Copy the parent's environment block into the not-yet-running child `p`.
fn fill_env(p: &mut Process, envp_ptr: u64, envp_len: u64) -> Option<()> {
    // The source is a user pointer in the PARENT's (active) address space, so it
    // gets the same treatment as any other: in range AND actually mapped.
    let parent_end = envp_ptr.checked_add(envp_len)?;
    if parent_end >= USER_ADDR_MAX || !arch::user_range_ok(envp_ptr, envp_len, false) {
        return None;
    }

    // Copy the environment into the child's freshly created heap. The child is
    // not running yet, so its heap address is meaningless as a CPU address here:
    // each page has to be translated through the CHILD's tables and written
    // through the HHDM. (Treating the child's virtual address as physical is
    // what 0.26.0 did — it scribbled over whatever RAM sat at that physical
    // address and the child read zeros.)
    let env_pages = envp_len.div_ceil(PAGE);
    for i in 0..env_pages {
        let child_va = HEAP_START + i * PAGE;
        if !arch::vspace_alloc_map(p.space, child_va, true, false) {
            return None; // couldn't map child page
        }
        // `vspace_alloc_map` hands back a zeroed frame, so only the bytes we
        // actually have need copying; the rest of the page stays zero.
        let dst = arch::vspace_phys(p.space, child_va)? + arch::hhdm_offset();
        let start = i * PAGE;
        let n = (envp_len - start).min(PAGE);
        for off in 0..n {
            // SAFETY: the source page was verified mapped in the active address
            // space; the destination is the child's own frame, reached through
            // the HHDM, which maps all physical memory.
            unsafe {
                let byte = core::ptr::read_volatile((envp_ptr + start + off) as *const u8);
                core::ptr::write_volatile((dst + off) as *mut u8, byte);
            }
        }
    }
    p.envp_user = HEAP_START;
    p.envp_len = envp_len;
    // Adjust heap break past the environment block so SBRK starts after it.
    p.heap_break = HEAP_START + env_pages * PAGE;
    Some(())
}

/// Query the state of the process identified by `target_pid`. Returns:
///   0 = running (Ready or Blocked)
///   1 = exited (Done)
///   2 = unknown PID
pub fn get_status(target_pid: u64) -> u64 {
    let guard = SCHED.lock();
    let s = match guard.as_ref() {
        Some(s) => s,
        None => return 2,
    };
    for p in s.procs.iter() {
        if p.pid == target_pid {
            return match p.state {
                State::Ready | State::Blocked(_) | State::Suspended => 0,
                State::Done => 1,
            };
        }
    }
    2 // PID not found
}

/// Return the (user virtual address, length) of the environment block for the
/// current process, or `(0, 0)` if none was set.
pub fn current_getenvp() -> (u64, u64) {
    let guard = SCHED.lock();
    guard
        .as_ref()
        .map_or((0, 0), |s| (s.procs[s.lead()].envp_user, s.procs[s.lead()].envp_len))
}

/// Yield the CPU to the next ready process (one not running elsewhere).
pub fn yield_now() {
    retire_if_done();
    let (save_ptr, next_ksp) = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let Some(next) = pick_next(s) else {
            return; // nobody else to run
        };
        let prev = s.cur();
        let save_ptr = core::ptr::addr_of_mut!(s.procs[prev].ksp);
        let next_ksp = activate(s, next);
        (save_ptr, next_ksp)
    };
    // SAFETY: both stack pointers belong to processes whose kernel stacks live
    // in the shared higher half; processes are boxed, so growing the table via
    // `spawn` never relocates them and `save_ptr` stays valid. The big kernel
    // lock is held across the switch, so no other CPU can pick `prev` before
    // its context is saved.
    unsafe { arch::switch_context(save_ptr, next_ksp) };
}

/// Block the current process on `reason` and switch to another ready process —
/// the heart of real (non-spinning) blocking. The caller (`sys_recv`/`sys_wait`)
/// must re-check its condition after this returns, because being woken only means
/// the resource *might* now be available (several waiters can race for one
/// message). The process resumes here once a matching [`wake`] makes it `Ready`
/// again and some CPU picks it.
///
/// If nobody else is runnable, this CPU goes to its idle loop (0.48); any CPU
/// may resume the process once it is Ready. A process killed while blocked
/// is simply never resumed.
pub fn block_on(reason: BlockReason) {
    let save = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let cur = s.cur();
        if s.procs[cur].state != State::Ready {
            return;
        }
        s.procs[cur].state = State::Blocked(reason);
        // A deadline that already passed: no need to sleep at all.
        promote_deadlines(s);
        if s.procs[cur].state == State::Ready {
            return;
        }
        core::ptr::addr_of_mut!(s.procs[cur].ksp)
    };
    // Some CPU picks us again once a `wake` (or our deadline) made us Ready.
    switch_away(Some(save));
}

/// If the current thread was killed while it ran (another CPU ended its
/// process), never return to its user code: retire it. Called on every way
/// back to user mode.
pub fn retire_if_done() {
    let done = {
        let guard = SCHED.lock();
        guard.as_ref().is_some_and(|s| s.cpus[arch::cpu_id()].is_some_and(|i| s.procs[i].state == State::Done))
    };
    if done {
        retire_current();
    }
}

/// On every way back to user mode (end of a system call): a thread killed
/// meanwhile does not return; if runnable work waits while another CPU
/// idles, wake that CPU; then give the kernel lock back.
pub fn leave_kernel() {
    retire_if_done();
    let waiting = {
        let guard = SCHED.lock();
        guard
            .as_ref()
            .is_some_and(|s| (0..s.procs.len()).any(|i| s.procs[i].state == State::Ready && !s.running(i)))
    };
    if waiting {
        crate::smp::kick();
    }
    crate::smp::bkl_unlock();
}

/// A timer tick interrupted user mode (preemption): with the big kernel lock,
/// give the CPU to the next ready process; back to user mode afterwards.
pub fn preempt() {
    crate::smp::bkl_lock();
    crate::irq::deliver();
    yield_now();
    leave_kernel();
}

/// Wake every process blocked on exactly `reason`, marking it `Ready` so the
/// scheduler may pick it again. Called right after a `SEND` (wakes a blocked
/// `RECV` on that endpoint) or a `SIGNAL` (wakes a blocked `WAIT` on that
/// notification). Waking more than one waiter is fine — each re-checks and the
/// loser simply blocks again.
pub fn wake(reason: BlockReason) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let mut any = false;
        for p in s.procs.iter_mut() {
            if p.state == State::Blocked(reason) {
                p.state = State::Ready;
                any = true;
            }
        }
        if any {
            crate::smp::kick();
        }
    }
}

/// Exit code recorded for a process the kernel terminated after a fatal
/// user-mode CPU exception. Outside the range a program can pass to `exit()`,
/// so `WAIT_PID` can tell "crashed" from "chose to exit with this code".
pub const EXIT_FAULT: u64 = 0x100;

/// Terminate the current process and run the next. Never returns.
pub fn exit(code: u64) -> ! {
    exit_inner(code, None)
}

/// Terminate the current process because it took a fatal CPU exception **in
/// ring 3**, and keep the kernel running. This is what makes "a driver crash is
/// not a kernel panic" true rather than aspirational: the faulting process is
/// the only casualty, its parent observes [`EXIT_FAULT`] through `WAIT_PID`.
///
/// Only ever called for a fault whose saved `CS` says ring 3 — a ring-0 fault
/// is a kernel bug and must still panic, because the kernel's own invariants
/// are already broken at that point.
pub fn fault_exit(what: &str, fault: Fault) -> ! {
    let report = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let lead = s.lead();
        let p = &mut s.procs[lead];
        p.fault = Some(fault);
        p.fault_ep.map(|(ep, badge)| (ep, badge, p.pid))
    };
    // Report BEFORE the process is gone from the run queue, outside the
    // scheduler lock (`wake` takes it). The message carries a `Process` cap for
    // the dead process: the handler needs no prior handle to ask for details.
    if let Some((ep, badge, pid)) = report {
        let word = xabi::nr::fault::TAG | (fault.kind << 40) | (pid & xabi::nr::fault::PID_MASK);
        if crate::endpoint::send(ep, word, Some(CapEntry::process(pid)), badge) {
            crate::endpoint::arrived(ep);
        }
    }
    exit_inner(EXIT_FAULT, Some(what))
}

/// Begin a `CALL` for the current process: new sequence number, no reply yet.
/// Returns `(pid, seq)` — what the server's reply cap will name.
pub fn begin_call() -> (u64, u64) {
    let mut guard = SCHED.lock();
    let s = guard.as_mut().expect("no scheduler");
    let cur = s.cur();
    let p = &mut s.procs[cur];
    p.call_seq += 1;
    p.reply = None;
    (p.pid, p.call_seq)
}

/// The current call was given up (`CALL_TIMEOUT`): a reply still on its way
/// must not be taken for the next call's.
pub fn abandon_call() {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let cur = s.cur();
        let p = &mut s.procs[cur];
        p.call_seq += 1;
        p.reply = None;
    }
}

/// Process `tgid` has ended (exit, crash or kill). Nobody is left to answer
/// what it was asked: every call it had taken (its `Reply` caps) and every
/// call still queued on an endpoint it created fails at once, and those
/// endpoints die (receivers and bound notifications are woken). Must be
/// called without the scheduler lock held.
fn on_group_death(tgid: u64) {
    // Its interrupt handlers go first: a line it held masked comes back.
    crate::irq::owner_died(tgid);
    // Since 0.40 a dead process holds nothing: its whole capability space is
    // emptied here. Reply caps fail their callers; Untyped budget it did not
    // spend goes back to the process it came from (if that one still lives);
    // Frame caps are swept below.
    let (pending, frames) = {
        let mut guard = SCHED.lock();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let Some(i) = s.procs.iter().position(|p| p.pid == tgid) else {
            return;
        };
        let mut replies = Vec::new();
        let mut frames = Vec::new();
        let mut refunds = Vec::new();
        let p = &mut s.procs[i];
        for slot in 0..p.caps.len() {
            let Ok(c) = p.caps.delete(slot) else {
                continue;
            };
            match c.cap_type {
                CapType::Reply => replies.push((c.object, c.badge)),
                CapType::Untyped if c.badge != 0 => {
                    p.budget_parent.get_or_insert(c.badge - 1);
                    refunds.push((c.badge - 1, c.object));
                }
                _ => frames.extend(c.frame_object()),
            }
        }
        if let Some(m) = p.reply.take() {
            frames.extend(m.cap.and_then(|c| c.frame_object()));
        }
        for (origin, bytes) in refunds {
            refund_to(s, origin, bytes);
        }
        (replies, frames)
    };
    for (pid, seq) in pending {
        deliver_reply(pid, seq, crate::endpoint::Message::failure());
    }
    let (dead, callers, carried) = crate::endpoint::owner_died(tgid);
    for (pid, seq) in callers {
        deliver_reply(pid, seq, crate::endpoint::Message::failure());
    }
    for &id in &dead {
        crate::endpoint::arrived(id);
        wake(BlockReason::Space(id)); // senders waiting for room: it never comes
    }
    let (notes, notes_cost) = crate::notification::owner_died(tgid);
    for n in notes {
        wake(BlockReason::Notification(n));
    }
    // What it paid for its endpoints and notifications flows back too.
    refund(tgid, dead.len() as u64 * crate::endpoint::COST + notes_cost);
    let mut frames = frames;
    frames.extend(carried.iter().filter_map(CapEntry::frame_object));
    sweep_frames(frames);
}

/// Take the reply to the current process's call, if it has arrived.
pub fn take_reply() -> Option<crate::endpoint::Message> {
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let cur = s.cur();
    s.procs[cur].reply.take()
}

/// Hand `reply` to process `pid` if it is still waiting for call `seq`.
/// False if it is gone, already answered, or waiting for a different call.
pub fn deliver_reply(pid: u64, seq: u64, reply: crate::endpoint::Message) -> bool {
    let rejected = {
        let mut guard = SCHED.lock();
        let Some(s) = guard.as_mut() else {
            return false;
        };
        match s.procs.iter_mut().find(|p| p.pid == pid) {
            Some(p) if p.state != State::Done && p.call_seq == seq && p.reply.is_none() => {
                p.reply = Some(reply);
                None
            }
            _ => Some(reply.cap),
        }
    };
    if let Some(cap) = rejected {
        cap_dropped(cap);
        return false;
    }
    wake(BlockReason::Reply(pid));
    true
}

/// Most threads one process may have alive (bounds kernel-stack memory).
const MAX_THREADS: usize = 16;

/// Create a thread in the caller's process: same address space and shared
/// state, its own kernel stack, entering user mode at `entry` with stack
/// `stack_top` and `arg` in rdi. Returns the thread id.
pub fn thread_create(entry: u64, stack_top: u64, arg: u64) -> Option<u64> {
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    reap_stacks(s);
    let me = s.cur();
    let (tgid, space) = (s.procs[me].tgid, s.procs[me].space);
    let alive = s.procs.iter().filter(|p| p.tgid == tgid && p.state != State::Done).count();
    if alive >= MAX_THREADS {
        return None;
    }
    let tid = s.next_pid;
    let payer = charge_kstack(s)?;
    let Some(mut kstack) = new_kstack() else {
        refund_to(s, payer, KSTACK_COST);
        return None;
    };
    let ksp = arch::init_thread_stack(&mut kstack, trampoline);
    let kstack_top = kstack.as_ptr_range().end as u64 & !0xf;
    s.procs.push(Box::new(Process {
        pid: tid,
        space,
        entry,
        user_stack_top: stack_top,
        heap_break: 0, // the group's heap lives on the leader
        _kstack: kstack,
        ksp,
        kstack_top,
        state: State::Ready,
        caps: CNode::new(0), // the group's caps live on the leader
        envp_user: 0,
        envp_len: 0,
        log_buf: VecDeque::new(),
        exit_code: 0,
        fault_ep: None,
        fault: None,
        call_seq: 0,
        reply: None,
        tgid,
        user_arg: arg,
        tls: 0,
        deadline: None,
        futex_woken: false,
        shared: Vec::new(),
        budget_parent: None,
        joined: false,
        kstack_payer: Some(payer),
        next_dma_va: 0,
        next_shared_va: 0,
        // A thread always starts in user mode, also one of a kernel module.
        kmod: false,
    }));
    s.next_pid += 1;
    Some(tid)
}

/// Wait for thread `tid` of the caller's own process to finish; its exit code.
/// `None` if `tid` is not a thread of this process (or is the caller).
pub fn thread_join(tid: u64) -> Option<u64> {
    loop {
        {
            let mut guard = SCHED.lock();
            let s = guard.as_mut()?;
            let (my_tgid, my_pid) = (s.procs[s.cur()].tgid, s.procs[s.cur()].pid);
            let t = s.procs.iter_mut().find(|p| p.pid == tid)?;
            if t.tgid != my_tgid || t.pid == t.tgid || t.pid == my_pid {
                return None;
            }
            if t.state == State::Done {
                t.joined = true; // collected: its record may go (see reap)
                return Some(t.exit_code);
            }
        }
        block_on(BlockReason::Join(tid));
    }
}

/// Set the calling thread's thread pointer (x86_64: FS base).
pub fn set_tls(base: u64) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let me = s.cur();
        s.procs[me].tls = base;
    }
    arch::set_tls(base);
}

/// Arm (`Some(clock ns)`) or clear (`None`) the calling thread's deadline.
/// While armed, a `block_on` of any reason ends at the latest then — the
/// building block of every wait with a time limit. Clear it on every return.
pub fn set_deadline(deadline: Option<u64>) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let me = s.cur();
        s.procs[me].deadline = deadline;
    }
}

/// Has the calling thread's armed deadline passed? (`false` if none.)
pub fn deadline_passed() -> bool {
    let guard = SCHED.lock();
    guard
        .as_ref()
        .is_some_and(|s| s.procs[s.cur()].deadline.is_some_and(|d| arch::clock_ns() >= d))
}

/// Outcome of [`futex_wait`].
pub enum WaitOutcome {
    Woken,
    TimedOut,
}

/// Sleep on `(space, addr)` until [`futex_wake`] or until `deadline` (clock
/// ns). The caller has already checked the word's value.
pub fn futex_wait(addr: u64, deadline: Option<u64>) -> WaitOutcome {
    let space = {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let me = s.cur();
        s.procs[me].deadline = deadline;
        s.procs[me].futex_woken = false;
        s.procs[me].space
    };
    loop {
        block_on(BlockReason::Futex(space, addr));
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let me = s.cur();
        if s.procs[me].futex_woken {
            s.procs[me].deadline = None;
            return WaitOutcome::Woken;
        }
        if s.procs[me].deadline.is_some_and(|d| arch::clock_ns() >= d) {
            s.procs[me].deadline = None;
            return WaitOutcome::TimedOut;
        }
    }
}

/// Wake up to `n` threads sleeping on `addr` in the caller's address space.
/// Returns how many were woken.
pub fn futex_wake(addr: u64, n: u64) -> u64 {
    let mut guard = SCHED.lock();
    let Some(s) = guard.as_mut() else {
        return 0;
    };
    let space = s.procs[s.cur()].space;
    let mut woken = 0;
    for p in s.procs.iter_mut() {
        if woken >= n {
            break;
        }
        if p.state == State::Blocked(BlockReason::Futex(space, addr)) {
            p.state = State::Ready;
            p.futex_woken = true;
            woken += 1;
        }
    }
    woken
}

/// Start a process created with `SPAWN_SUSPENDED`. False if it is not
/// suspended (already running, exited, or unknown).
pub fn resume(target_pid: u64) -> bool {
    let mut guard = SCHED.lock();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    match s.procs.iter_mut().find(|p| p.pid == target_pid) {
        Some(p) if p.state == State::Suspended => {
            p.state = State::Ready;
            true
        }
        _ => false,
    }
}

/// Route fatal faults of `target_pid` to endpoint `ep` (`None` = stop).
pub fn set_fault_endpoint(target_pid: u64, ep: Option<(u64, u64)>) -> bool {
    let mut guard = SCHED.lock();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    match s.procs.iter_mut().find(|p| p.pid == target_pid) {
        Some(p) => {
            p.fault_ep = ep;
            true
        }
        None => false,
    }
}

/// The fault that killed `target_pid`, if it died of one.
pub fn fault_of(target_pid: u64) -> Option<Fault> {
    let guard = SCHED.lock();
    guard.as_ref()?.procs.iter().find(|p| p.pid == target_pid)?.fault
}

fn exit_inner(code: u64, fault: Option<&str>) -> ! {
    exit_common(code, fault, false)
}

/// End only the calling thread (`THREAD_EXIT`). The main thread may not: it
/// ends the process with `EXIT`, which takes every thread along.
pub fn thread_exit(code: u64) -> bool {
    {
        let guard = SCHED.lock();
        let Some(s) = guard.as_ref() else {
            return false;
        };
        let p = &s.procs[s.cur()];
        if p.pid == p.tgid {
            return false;
        }
    }
    exit_common(code, None, true)
}

fn exit_common(code: u64, fault: Option<&str>, only_thread: bool) -> ! {
    {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("no scheduler");
        let me = s.cur();
        let (pid, tgid) = (s.procs[me].pid, s.procs[me].tgid);
        s.procs[me].exit_code = code;
        s.procs[me].state = State::Done;
        if !only_thread {
            // The process ends: its exit code is recorded on the leader, and
            // every thread of the group stops with it.
            for p in s.procs.iter_mut().filter(|p| p.tgid == tgid) {
                if p.pid == tgid {
                    p.exit_code = code;
                }
                p.state = State::Done;
            }
            match fault {
                Some(what) => println!("[user pid {tgid}] killed by {what}"),
                None => println!("[user pid {tgid}] exit({code})"),
            }
        }
        // Whoever joins this thread — or waits for this process — may go on.
        for p in s.procs.iter_mut() {
            if p.state == State::Blocked(BlockReason::Join(pid))
                || (!only_thread && p.state == State::Blocked(BlockReason::Exit(tgid)))
            {
                p.state = State::Ready;
            }
        }
    }
    if !only_thread {
        let tgid = getpid();
        on_group_death(tgid);
    }
    retire_current()
}

/// Leave the current thread for good (it has ended): this CPU runs the next
/// ready process or its idle loop. Never returns.
fn retire_current() -> ! {
    crate::smp::kick();
    switch_away(None);
    unreachable!("an exited thread was resumed");
}

/// Nothing can ever run again: no CPU runs a process, nothing is runnable,
/// nobody waits with a deadline. Either everyone has ended — or the rest are
/// blocked with nothing left to wake them: a deadlock. (Until 0.38 both read
/// "all processes exited", and a deadlocked boot test passed with the root's
/// unset exit code 0.)
/// Set by the CPU that found the system finished (since 0.57).
static SYSTEM_DONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Stop this CPU at the end of the system: give the big kernel lock back
/// first and wake the others, so they see the end and stop too. Until 0.57
/// the first CPU halted HOLDING the lock, and every other CPU spun on it at
/// full speed forever.
fn stop_cpu() -> ! {
    crate::smp::bkl_unlock();
    crate::smp::kick();
    arch::halt_forever()
}

fn finished() -> ! {
    if SYSTEM_DONE.swap(true, core::sync::atomic::Ordering::AcqRel) {
        stop_cpu(); // another CPU reported the end already
    }
    let (stuck, root_code): (Vec<(u64, u64)>, Option<u64>) = {
        let guard = SCHED.lock();
        guard.as_ref().map_or((Vec::new(), None), |s| {
            (
                s.procs.iter().filter(|p| p.state != State::Done).map(|p| (p.pid, p.tgid)).collect(),
                s.procs.iter().find(|p| p.pid == 0).map(|p| p.exit_code),
            )
        })
    };
    if stuck.is_empty() {
        println!("[xernel] all processes exited.");
    } else {
        println!("[xernel] DEADLOCK: nothing runnable, still blocked (tid, pid): {stuck:?}");
    }
    // The root is the test driver: its exit status is the verdict. Without
    // this, a boot test only proved "nothing hung", not "everything worked".
    #[cfg(feature = "boot-test")]
    {
        if stuck.is_empty() && root_code == Some(0) {
            println!("[xernel] boot-test: ok");
            arch::exit(true);
        }
        if stuck.is_empty() {
            println!("[xernel] boot-test: root exited with {root_code:?} — FAILED");
        } else {
            println!("[xernel] boot-test: deadlock — FAILED");
        }
        arch::exit(false);
    }
    #[cfg(not(feature = "boot-test"))]
    {
        let _ = root_code;
        println!("[xernel] System angehalten.");
        stop_cpu();
    }
}

/// Threads (and processes) that have not ended.
pub fn live_count() -> u64 {
    SCHED.lock().as_ref().map_or(0, |s| s.procs.iter().filter(|p| p.state != State::Done).count() as u64)
}

/// PID of the currently running process.
/// For a thread this is its process's pid (POSIX: all threads share getpid).
pub fn getpid() -> u64 {
    SCHED.lock().as_ref().map_or(0, |s| s.procs[s.cur()].tgid)
}

/// The calling thread's own id (== getpid for the main thread).
pub fn gettid() -> u64 {
    SCHED.lock().as_ref().map_or(0, |s| s.procs[s.cur()].pid)
}

/// Maximum bytes kept in a process's log ring buffer (64 KiB).
const LOG_BUF_CAP: usize = 65536;

/// Append `data` to the current process's log ring buffer, dropping the oldest
/// bytes when the buffer is full. Called from `sys_write` when `fd` is 1 or 2.
pub fn log_write(data: &[u8]) {
    let mut guard = SCHED.lock();
    if let Some(s) = guard.as_mut() {
        let lead = s.lead();
        let p = &mut s.procs[lead];
        for &b in data {
            if p.log_buf.len() >= LOG_BUF_CAP {
                p.log_buf.pop_front();
            }
            p.log_buf.push_back(b);
        }
    }
}

/// Copy up to `max` bytes from the log ring buffer of the process identified by
/// `target_pid` into `out`, returning how many bytes were copied and removing
/// them from the buffer. Reaching this function at all requires a `Process`
/// capability for the target — a process's console output is its own.
pub fn log_read(target_pid: u64, out: &mut [u8], max: usize) -> u64 {
    let mut guard = SCHED.lock();
    let s = match guard.as_mut() {
        Some(s) => s,
        None => return 0,
    };
    let p = match s.procs.iter_mut().find(|p| p.pid == target_pid) {
        Some(p) => p,
        None => return 0,
    };
    let n = core::cmp::min(max, p.log_buf.len());
    for i in 0..n {
        if let Some(b) = p.log_buf.pop_front() {
            out[i] = b;
        }
    }
    n as u64
}

/// Send a signal to a process identified by `target_pid`.
/// - signal 15 (SIGTERM): mark the process as Done with exit_code 15.
/// - signal 9  (SIGKILL): same, but exit_code 9.
/// Returns 0 on success, `u64::MAX` if the PID is unknown or already exited.
/// The caller's authority was already checked by `sys_kill`, which resolves a
/// `Process` capability to this PID — there is no path here from a bare number.
pub fn kill(target_pid: u64, signal: u64) -> u64 {
    let mut guard = SCHED.lock();
    let s = match guard.as_mut() {
        Some(s) => s,
        None => return u64::MAX,
    };
    // Don't kill PID 0 (the root/init) — the system depends on it.
    if target_pid == 0 {
        return u64::MAX;
    }
    let p = match s.procs.iter_mut().find(|p| p.pid == target_pid) {
        Some(p) => p,
        None => return u64::MAX,
    };
    match p.state {
        State::Done => return u64::MAX, // already exited
        _ => {}
    }
    let code = match signal {
        9 => 9,   // SIGKILL
        15 => 15, // SIGTERM
        other => other, // arbitrary exit code
    };
    p.exit_code = code;
    p.state = State::Done;
    // A process dies with all its threads; its waiters may go on.
    for t in s.procs.iter_mut() {
        if t.tgid == target_pid {
            t.state = State::Done;
        } else if t.state == State::Blocked(BlockReason::Exit(target_pid)) {
            t.state = State::Ready;
        }
    }
    println!("[kernel] kill(pid={}, sig={}) → exit_code={}", target_pid, signal, code);
    drop(guard);
    on_group_death(target_pid);
    reap();
    0
}

/// Block until the process identified by `target_pid` has exited, then return
/// its exit code. Returns `u64::MAX` if the PID is unknown or is the caller
/// itself. If the target has already exited, returns immediately.
pub fn wait_pid(target_pid: u64) -> u64 {
    if target_pid == 0 {
        return u64::MAX;
    }
    // Really block until the target's exit (or a kill) wakes us. A yield loop
    // here kept the CPU in the kernel with interrupts off — the timer stopped,
    // and with it every timed wait in the system.
    loop {
        let done = {
            let guard = SCHED.lock();
            let s = match guard.as_ref() {
                Some(s) => s,
                None => return u64::MAX,
            };
            // Don't wait for yourself.
            if s.procs[s.cur()].tgid == target_pid {
                return u64::MAX;
            }
            match s.procs.iter().find(|p| p.pid == target_pid) {
                Some(p) if p.state == State::Done => Some(p.exit_code),
                Some(_) => None,
                None => return u64::MAX, // PID unknown
            }
        };
        if let Some(code) = done {
            // The waiter runs in its own space: the target's can go now.
            reap();
            return code;
        }
        block_on(BlockReason::Exit(target_pid));
    }
}

/// Adjust the current process's heap break; new pages map into its own space.
pub fn sbrk(delta: i64) -> Option<u64> {
    let mut guard = SCHED.lock();
    let s = guard.as_mut()?;
    let cur = s.lead();
    let old = s.procs[cur].heap_break;
    if delta == 0 {
        return Some(old);
    }
    let new = if delta > 0 {
        old.checked_add(delta as u64)?
    } else {
        old.checked_sub(delta.unsigned_abs())?
    };
    if new < HEAP_START || new > HEAP_MAX {
        return None;
    }
    if delta > 0 {
        let space = s.procs[cur].space;
        let mut page = page_up(old);
        while page < page_up(new) {
            if !arch::vspace_alloc_map(space, page, true, false) {
                return None;
            }
            page += PAGE;
        }
    }
    s.procs[cur].heap_break = new;
    Some(old)
}
