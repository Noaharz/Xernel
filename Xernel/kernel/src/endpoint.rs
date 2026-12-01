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
}

impl Message {
    /// A plain one-word message (SEND, kernel reports).
    pub const fn word(word: u64, cap: Option<CapEntry>, badge: u64) -> Self {
        Self { word, cap, badge, len: 0, data: [0; MSG_DATA], caller: None }
    }
}

/// One endpoint: its message queue and an optional binding to a
/// notification (`EP_BIND`): `(notification id, bits)` signalled on every
/// message that arrives.
#[derive(Default)]
struct Queue {
    q: VecDeque<Message>,
    bound: Option<(usize, u64)>,
}

static ENDPOINTS: Mutex<Vec<Queue>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Vec<Queue>) -> R) -> R {
    let mut t = ENDPOINTS.lock();
    while t.len() < NUM_SEEDED {
        t.push(Queue::default());
    }
    f(&mut t)
}

/// Create a fresh endpoint and return its id, or `None` at the limit.
pub fn create() -> Option<usize> {
    with(|t| {
        if t.len() >= MAX_ENDPOINTS {
            return None;
        }
        t.push(Queue::default());
        Some(t.len() - 1)
    })
}

/// Enqueue a one-word message (`SEND`, kernel fault reports).
pub fn send(id: usize, word: u64, cap: Option<CapEntry>, badge: u64) -> bool {
    enqueue(id, Message::word(word, cap, badge))
}

/// Enqueue any message. Returns false if `id` is invalid. The caller then
/// calls [`arrived`] (outside any scheduler lock) to wake the receivers.
pub fn enqueue(id: usize, m: Message) -> bool {
    with(|t| match t.get_mut(id) {
        Some(e) => {
            e.q.push_back(m);
            true
        }
        None => false,
    })
}

/// A message was enqueued on `id`: wake whoever blocks in `RECV` there, and
/// signal the bound notification, if any (which wakes its `WAIT`ers).
pub fn arrived(id: usize) {
    crate::process::wake(crate::process::BlockReason::Endpoint(id));
    if let Some((n, bits)) = with(|t| t.get(id).and_then(|e| e.bound)) {
        if crate::notification::signal(n, bits) {
            crate::process::wake(crate::process::BlockReason::Notification(n));
        }
    }
}

/// Bind endpoint `id` to notification `n` with `bits` (`None` unbinds). If
/// messages are already queued the bits are signalled at once, so nothing
/// that arrived before the bind is missed. False if `id` is invalid.
pub fn bind(id: usize, to: Option<(usize, u64)>) -> bool {
    let pending = with(|t| {
        let e = t.get_mut(id)?;
        e.bound = to;
        Some(!e.q.is_empty())
    });
    match pending {
        None => false,
        Some(true) => {
            arrived(id);
            true
        }
        Some(false) => true,
    }
}

/// Try to dequeue one message from endpoint `id`.
pub fn try_recv(id: usize) -> Option<Message> {
    with(|t| t.get_mut(id)?.q.pop_front())
}
