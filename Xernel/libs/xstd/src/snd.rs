//! The sound protocol: what a sound driver (`drivers/snd`, virtio-sound)
//! and its clients agree on. A user-space contract like [`crate::blk`]:
//!
//! - the driver is published as `"snd"` at the name service;
//! - `CALL(OP_SESSION)` on that cap returns a **badged** cap for the session;
//! - `CALL(OP_INFO)` returns `rate << 16 | channels << 8 | bits`: the format
//!   the driver set the output to. Samples are signed little-endian 16 bit,
//!   channels interleaved (left, right, left, …);
//! - `CALL(OP_ATTACH_FRAME)` returns the session's shared frame
//!   ([`FRAME_BYTES`]); samples travel through it, never through messages;
//! - `CALL(OP_WRITE)` with `len` (a little-endian u64 in the payload)
//!   queues the first `len` bytes of the frame for playback. It returns once
//!   they are queued — waiting only while the driver's buffer is full — so
//!   a client that keeps writing plays without gaps;
//! - `CALL(OP_DRAIN)` returns once everything queued has been played; the
//!   output stops until the next write.
//!
//! All sessions play into the same output: there is no mixing yet.
//!
//! Reply word: `>= 0` result, `< 0` is `-errno` ([`crate::vfs::err`]).

use crate::ipc::{self, Msg};
use crate::vfs::err;
use crate::{names, shm};

pub const FRAME_PAGES: u64 = 4;
pub const FRAME_BYTES: usize = 4096 * FRAME_PAGES as usize;

pub const OP_INFO: u64 = 1; //               -> rate << 16 | channels << 8 | bits
pub const OP_WRITE: u64 = 2; // len          -> len, once queued
pub const OP_DRAIN: u64 = 3; //              -> 0, once played
pub const OP_ATTACH_FRAME: u64 = 100;
pub const OP_SESSION: u64 = 102;

/// Session badges start here (0 = the published, unbadged cap).
pub const FIRST_CLIENT_BADGE: u64 = 1;

pub type Errno = i64;

fn reply(word: u64) -> Result<u64, Errno> {
    match word as i64 {
        e if e < 0 => Err(-e),
        v => Ok(v as u64),
    }
}

/// An open session with a sound driver.
pub struct Output {
    ep: u64,
    frame: u64,
    pub rate: u32,
    pub channels: u32,
}

impl Output {
    /// Look the driver up as `name`, open a session and map its frame. Uses
    /// three free slots: `tmp` (the published cap, freed again), `ep` (the
    /// session cap) and `frame` (the shared frame's cap).
    pub fn open(names_slot: u64, name: &[u8], tmp: u64, ep: u64, frame: u64) -> Result<Self, Errno> {
        names::lookup(names_slot, name, tmp)?;
        let mut m = Msg::new(OP_SESSION);
        let r = ipc::call(tmp, &mut m, ipc::NO_CAP, ep);
        let _ = ipc::cap_delete(tmp);
        r.map_err(|_| err::EIO)?;
        reply(m.word)?;
        let mut m = Msg::new(OP_ATTACH_FRAME);
        ipc::call(ep, &mut m, ipc::NO_CAP, frame).map_err(|_| err::EIO)?;
        reply(m.word)?;
        let va = shm::map(frame).map_err(|_| err::EIO)?;
        let mut o = Self { ep, frame: va, rate: 0, channels: 0 };
        let info = o.call(OP_INFO, 0)?;
        o.rate = (info >> 16) as u32;
        o.channels = ((info >> 8) & 0xFF) as u32;
        Ok(o)
    }

    fn call(&self, op: u64, arg: u64) -> Result<u64, Errno> {
        let mut m = Msg::with_data(op, &arg.to_le_bytes());
        ipc::call(self.ep, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| err::EIO)?;
        reply(m.word)
    }

    /// The shared frame: fill it, then [`Self::write`].
    pub fn buffer(&mut self) -> &mut [u8] {
        // SAFETY: the session frame is mapped at `frame` for as long as we
        // hold its cap and is FRAME_BYTES long.
        unsafe { core::slice::from_raw_parts_mut(self.frame as *mut u8, FRAME_BYTES) }
    }

    /// Queue the first `len` bytes of the buffer for playback.
    pub fn write(&self, len: usize) -> Result<(), Errno> {
        self.call(OP_WRITE, len as u64).map(|_| ())
    }

    /// Wait until everything written has been played.
    pub fn drain(&self) -> Result<(), Errno> {
        self.call(OP_DRAIN, 0).map(|_| ())
    }
}
