//! Endpoint objects — the rendezvous points for inter-process IPC.
//!
//! An Endpoint is a kernel object two user processes meet on: one SENDs a
//! message word (and, from stage 2, a capability), another RECVs it. A process
//! names an endpoint by an `Endpoint` capability whose `object` is the endpoint
//! id — there is no ambient way to reach an endpoint.
//!
//! Each endpoint is a FIFO of `(word, cap)`. Receivers really block (0.23);
//! the loop lives in the syscall handler. Since 0.32 endpoints can be created
//! at runtime (`ENDPOINT_NEW`), charged against the creator's `Untyped`.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use spin::Mutex;

use crate::cap::CapEntry;

/// Endpoints that exist from boot (slots 3/4 of every process name 0 and 1).
pub const NUM_SEEDED: usize = 4;
/// Hard cap on endpoints, so a buggy creator cannot grow kernel memory without
/// bound (creation is also charged against `Untyped`).
pub const MAX_ENDPOINTS: usize = 256;
/// Kernel memory one endpoint costs against `Untyped` (queue head + slack).
pub const COST: u64 = 256;
/// Plain messages (`SEND`) one endpoint holds at most (since 0.46). A full
/// queue makes `SEND` wait — backpressure — instead of letting a sender
/// nobody reads fill kernel memory. Calls are not counted: each thread has at
/// most one outstanding, and kernel reports (faults) are bounded by the
/// number of processes.
pub const QUEUE_MAX: usize = 64;
/// Bytes of inline payload a message may carry (`xabi::ipc::MSG_DATA`).
pub const MSG_DATA: usize = xabi::ipc::MSG_DATA;

/// One queued message.
pub struct Message {
    pub word: u64,
    pub cap: Option<CapEntry>,
    /// Badge of the cap the sender used (0 = unbadged / the kernel).
    pub badge: u64,
    pub len: usize,
    pub data: [u8; MSG_DATA],
    /// `Some((pid, seq))` if sent by `CALL`: the sender is parked until a
    /// `REPLY` for exactly this call arrives.
    pub caller: Option<(u64, u64)>,
    /// A kernel-made reply meaning "nobody will answer this call" (the
    /// receiver could not reply, died, or the endpoint died). `CALL` returns
    /// 2 for it.
    pub failed: bool,
}

impl Message {
    /// A plain one-word message (SEND, kernel reports).
    pub const fn word(word: u64, cap: Option<CapEntry>, badge: u64) -> Self {
        Self { word, cap, badge, len: 0, data: [0; MSG_DATA], caller: None, failed: false }
    }

    /// The reply for a call nobody will answer (word `u64::MAX`, no data).
    pub const fn failure() -> Self {
        Self { failed: true, ..Self::word(u64::MAX, None, 0) }
    }
}

/// One endpoint slot: its message queue, an optional binding to a
/// notification (`EP_BIND`): `(notification handle, bits)` signalled on every
/// message that arrives — and its owner: an endpoint made by `ENDPOINT_NEW`
/// lives as long as the process that made it (0.38). The seeded endpoints have
/// no owner and never die.
///
/// Since 0.40 a dead endpoint's slot is **freed and reused**. An `Endpoint`
/// cap names a *handle* — slot index in the low 32 bits, the slot's generation
/// in the high 32 — and the generation is bumped whenever the slot is freed.
/// So a cap to a dead endpoint can never reach whatever lives in that slot
/// later: it just reads as dead. The limit is [`MAX_ENDPOINTS`] *alive at
/// once*, no longer ever created.
#[derive(Default)]
struct Queue {
    q: VecDeque<Message>,
    bound: Option<(u64, u64)>,
    owner: Option<u64>,
    gen: u32,
    live: bool,
}

static ENDPOINTS: Mutex<Vec<Queue>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Vec<Queue>) -> R) -> R {
    let mut t = ENDPOINTS.lock();
    while t.len() < NUM_SEEDED {
        t.push(Queue { live: true, ..Queue::default() });
    }
    f(&mut t)
}

fn handle(idx: usize, gen: u32) -> u64 {
    idx as u64 | (u64::from(gen) << 32)
}

/// The live slot a handle names, if it still exists.
fn slot(t: &mut [Queue], h: u64) -> Option<&mut Queue> {
    let e = t.get_mut((h & 0xffff_ffff) as usize)?;
    (e.live && u64::from(e.gen) == h >> 32).then_some(e)
}

/// Create a fresh endpoint owned by process `owner` and return its handle, or
/// `None` if [`MAX_ENDPOINTS`] are alive.
pub fn create(owner: u64) -> Option<u64> {
    with(|t| {
        let fresh = Queue { owner: Some(owner), live: true, ..Queue::default() };
        if let Some(i) = (NUM_SEEDED..t.len()).find(|&i| !t[i].live) {
            let gen = t[i].gen;
            t[i] = Queue { gen, ..fresh };
            return Some(handle(i, gen));
        }
        if t.len() >= MAX_ENDPOINTS {
            return None;
        }
        t.push(fresh);
        Some(handle(t.len() - 1, 0))
    })
}

/// Is the endpoint `h` names gone (its owner ended, or it never existed)?
pub fn is_dead(h: u64) -> bool {
    with(|t| slot(t, h).is_none())
}

/// How many endpoints are alive (for the boot test's leak check).
pub fn live_count() -> usize {
    with(|t| t.iter().filter(|e| e.live).count())
}

/// Process `pid` ended: every endpoint it owns dies and its slot is freed.
/// Returns the handles that died, the `(pid, seq)` of every call that was
/// still queued there — the caller fails those calls and wakes the
/// endpoints' waiters (outside any lock) — and the capabilities the dropped
/// messages carried (the caller sweeps them).
pub fn owner_died(pid: u64) -> (Vec<u64>, Vec<(u64, u64)>, Vec<CapEntry>) {
    with(|t| {
        let mut ids = Vec::new();
        let mut callers = Vec::new();
        let mut caps = Vec::new();
        for (i, e) in t.iter_mut().enumerate() {
            if e.live && e.owner == Some(pid) {
                ids.push(handle(i, e.gen));
                for m in e.q.drain(..) {
                    callers.extend(m.caller);
                    caps.extend(m.cap);
                }
                e.live = false;
                e.bound = None;
                e.owner = None;
                e.gen = e.gen.wrapping_add(1);
            }
        }
        (ids, callers, caps)
    })
}

/// Does any queued message carry a cap for which `f` is true? (Frame sweep:
/// a cap in flight is still a reference.)
pub fn any_queued_cap(f: impl Fn(&CapEntry) -> bool) -> bool {
    with(|t| t.iter().any(|e| e.q.iter().any(|m| m.cap.as_ref().is_some_and(&f))))
}

/// Take back a call that is still queued (its caller gave up). True if it
/// was there — then no receiver ever saw it.
pub fn cancel(h: u64, pid: u64, seq: u64) -> bool {
    with(|t| {
        let Some(e) = slot(t, h) else {
            return false;
        };
        match e.q.iter().position(|m| m.caller == Some((pid, seq))) {
            Some(i) => {
                e.q.remove(i);
                true
            }
            None => false,
        }
    })
}

/// Enqueue a one-word message from the kernel (fault reports): never
/// refused for space.
pub fn send(h: u64, word: u64, cap: Option<CapEntry>, badge: u64) -> bool {
    enqueue(h, Message::word(word, cap, badge))
}

/// Why a user `SEND` could not be queued.
pub enum SendError {
    /// [`QUEUE_MAX`] plain messages wait already: try again when one is taken.
    Full,
    /// The endpoint is gone (or never existed).
    Dead,
}

/// Enqueue a user `SEND`, respecting [`QUEUE_MAX`]. On success the caller
/// calls [`arrived`].
pub fn try_send(h: u64, word: u64, cap: Option<CapEntry>, badge: u64) -> Result<(), SendError> {
    with(|t| {
        let e = slot(t, h).ok_or(SendError::Dead)?;
        if e.q.iter().filter(|m| m.caller.is_none()).count() >= QUEUE_MAX {
            return Err(SendError::Full);
        }
        e.q.push_back(Message::word(word, cap, badge));
        Ok(())
    })
}

/// Enqueue any message. Returns false if `h` is invalid or dead. The caller then
/// calls [`arrived`] (outside any scheduler lock) to wake the receivers.
pub fn enqueue(h: u64, m: Message) -> bool {
    with(|t| match slot(t, h) {
        Some(e) => {
            e.q.push_back(m);
            true
        }
        None => false,
    })
}

/// A message was enqueued on `h` (or `h` died): wake whoever blocks in `RECV`
/// there, and signal the bound notification, if any (which wakes its
/// `WAIT`ers).
pub fn arrived(h: u64) {
    crate::process::wake(crate::process::BlockReason::Endpoint(h));
    if let Some((n, bits)) = with(|t| slot(t, h).and_then(|e| e.bound)) {
        if crate::notification::signal(n, bits) {
            crate::process::wake(crate::process::BlockReason::Notification(n));
        }
    }
}

/// Bind endpoint `h` to notification handle `n` with `bits` (`None` unbinds).
/// If messages are already queued the bits are signalled at once, so nothing
/// that arrived before the bind is missed. False if `h` is invalid.
pub fn bind(h: u64, to: Option<(u64, u64)>) -> bool {
    let pending = with(|t| {
        let e = slot(t, h)?;
        e.bound = to;
        Some(!e.q.is_empty())
    });
    match pending {
        None => false,
        Some(true) => {
            arrived(h);
            true
        }
        Some(false) => true,
    }
}

/// Try to dequeue one message from endpoint `h`. Taking one makes room:
/// senders waiting for space are woken.
pub fn try_recv(h: u64) -> Option<Message> {
    let m = with(|t| slot(t, h)?.q.pop_front())?;
    crate::process::wake(crate::process::BlockReason::Space(h));
    Some(m)
}
