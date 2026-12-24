//! The name service protocol: publish a capability under a name, look it up
//! by name. This is how programs find each other without the parent wiring
//! every connection by hand — and without ambient authority: you can only
//! reach the name service through a cap your parent gave you, and you get back
//! exactly the cap that was published, nothing more.
//!
//! Transport: `CALL` on a badged cap to the name server. The badge identifies
//! the caller (only the publisher may withdraw a name). The name travels in the
//! message payload; the published cap travels with `REGISTER` and comes back
//! with `LOOKUP`.

use crate::ipc::{self, Msg};
use crate::vfs::err;

pub const OP_REGISTER: u64 = 1;
pub const OP_LOOKUP: u64 = 2;
pub const OP_UNREGISTER: u64 = 3;
/// Like `LOOKUP`, but if the name is not there yet, wait until it is
/// published or the time limit runs out (since 0.57). Payload: the time
/// limit in milliseconds (8 bytes, little endian), then the name. Errors:
/// `ETIMEDOUT`, `EBUSY` (too many waiters at once).
pub const OP_AWAIT: u64 = 4;
/// How many callers the server holds waiting at once.
pub const AWAIT_MAX: usize = 16;

/// Longest name (bytes). Names are opaque bytes; by convention short and
/// lowercase, e.g. `"vfs"`.
pub const NAME_MAX: usize = 64;

/// Error from the name service: an errno value (`ENOENT`, `EEXIST`, …).
pub type Errno = i64;

fn request(names: u64, op: u64, name: &[u8], cap_slot: u64, recv_slot: u64) -> Result<(), Errno> {
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(err::EINVAL);
    }
    let mut m = Msg::with_data(op, name);
    ipc::call(names, &mut m, cap_slot, recv_slot).map_err(|_| err::EIO)?;
    match m.word as i64 {
        0 => Ok(()),
        e if e < 0 => Err(-e),
        _ => Err(err::EIO),
    }
}

/// Publish the cap in `cap_slot` as `name`.
pub fn register(names: u64, name: &[u8], cap_slot: u64) -> Result<(), Errno> {
    request(names, OP_REGISTER, name, cap_slot, ipc::NO_CAP)
}

/// Fetch the cap published as `name` into `dst_slot` (must be free).
pub fn lookup(names: u64, name: &[u8], dst_slot: u64) -> Result<(), Errno> {
    request(names, OP_LOOKUP, name, ipc::NO_CAP, dst_slot)
}

/// Wait until `name` is published (at most `timeout_ms`), then fetch its
/// cap into `dst_slot` (must be free). The caller sleeps in the kernel
/// meanwhile — no polling. This is how a program waits for a service it
/// depends on, however long that service takes to start.
pub fn await_name(names: u64, name: &[u8], dst_slot: u64, timeout_ms: u64) -> Result<(), Errno> {
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(err::EINVAL);
    }
    let mut buf = [0u8; 8 + NAME_MAX];
    buf[..8].copy_from_slice(&timeout_ms.to_le_bytes());
    buf[8..8 + name.len()].copy_from_slice(name);
    let mut m = Msg::with_data(OP_AWAIT, &buf[..8 + name.len()]);
    ipc::call(names, &mut m, ipc::NO_CAP, dst_slot).map_err(|_| err::EIO)?;
    match m.word as i64 {
        0 => Ok(()),
        e if e < 0 => Err(-e),
        _ => Err(err::EIO),
    }
}

/// Withdraw `name` (only its publisher may).
pub fn unregister(names: u64, name: &[u8]) -> Result<(), Errno> {
    request(names, OP_UNREGISTER, name, ipc::NO_CAP, ipc::NO_CAP)
}
