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

/// Withdraw `name` (only its publisher may).
pub fn unregister(names: u64, name: &[u8]) -> Result<(), Errno> {
    request(names, OP_UNREGISTER, name, ipc::NO_CAP, ipc::NO_CAP)
}
