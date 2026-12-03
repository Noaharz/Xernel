//! The block-device protocol: what a block driver (`drivers/virtio`) and its
//! clients (the file server) agree on. A user-space contract, like
//! [`crate::vfs`]:
//!
//! - the driver is published as `"blk"` at the name service;
//! - `CALL(OP_SESSION)` on that cap returns a **badged** cap for the session;
//! - `CALL(OP_ATTACH_FRAME)` on the badged cap returns the session's shared
//!   frame ([`FRAME_PAGES`] pages, paid by the driver). Sector data travels
//!   through it, never through IPC messages;
//! - `CALL(OP_READ | OP_WRITE)` with `sector` and `count` (little-endian u64s
//!   in the message payload) moves `count` sectors between the disk and the
//!   start of the frame. `OP_FLUSH` returns only once everything written
//!   before it is on stable storage.
//!
//! Reply word: `>= 0` result, `< 0` is `-errno` ([`crate::vfs::err`]).

use crate::ipc::{self, Msg};
use crate::vfs::err;
use crate::{names, shm};

pub const SECTOR: usize = 512;
pub const FRAME_PAGES: u64 = 4;
pub const FRAME_BYTES: usize = 4096 * FRAME_PAGES as usize;
/// Sectors one request can move.
pub const FRAME_SECTORS: u64 = (FRAME_BYTES / SECTOR) as u64;

pub const OP_INFO: u64 = 1; //                 -> number of sectors
pub const OP_READ: u64 = 2; // sector, count   -> 0, data at frame start
pub const OP_WRITE: u64 = 3; // sector, count, data at frame start -> 0
pub const OP_FLUSH: u64 = 4; //                -> 0 once durable
pub const OP_ATTACH_FRAME: u64 = 100;
pub const OP_SESSION: u64 = 102;

/// Session badges start here (0 = the published, unbadged cap).
pub const FIRST_CLIENT_BADGE: u64 = 1;

/// An open session with a block driver.
pub struct Device {
    ep: u64,
    frame: u64,
    sectors: u64,
}

pub type Errno = i64;

fn reply(word: u64) -> Result<u64, Errno> {
    match word as i64 {
        e if e < 0 => Err(-e),
        v => Ok(v as u64),
    }
}

impl Device {
    /// Look the driver up as `name`, open a session. Uses three free slots:
    /// `tmp` (the published cap, freed again), `ep` (the session cap) and
    /// `frame` (the shared frame's cap).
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
        let mut d = Self { ep, frame: va, sectors: 0 };
        d.sectors = d.call(OP_INFO, 0, 0)?;
        Ok(d)
    }

    fn call(&self, op: u64, sector: u64, count: u64) -> Result<u64, Errno> {
        let mut args = [0u8; 16];
        args[..8].copy_from_slice(&sector.to_le_bytes());
        args[8..].copy_from_slice(&count.to_le_bytes());
        let mut m = Msg::with_data(op, &args);
        ipc::call(self.ep, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| err::EIO)?;
        reply(m.word)
    }

    /// Size of the device in sectors.
    pub fn sectors(&self) -> u64 {
        self.sectors
    }

    fn buf(&self) -> &'static mut [u8] {
        // SAFETY: the session frame is FRAME_BYTES long and mapped for good.
        unsafe { core::slice::from_raw_parts_mut(self.frame as *mut u8, FRAME_BYTES) }
    }

    /// Read `out.len() / SECTOR` sectors starting at `sector` (any length
    /// that is a multiple of [`SECTOR`]; split into frame-sized requests).
    pub fn read(&self, mut sector: u64, out: &mut [u8]) -> Result<(), Errno> {
        if out.len() % SECTOR != 0 {
            return Err(err::EINVAL);
        }
        for chunk in out.chunks_mut(FRAME_BYTES) {
            let n = (chunk.len() / SECTOR) as u64;
            self.call(OP_READ, sector, n)?;
            chunk.copy_from_slice(&self.buf()[..chunk.len()]);
            sector += n;
        }
        Ok(())
    }

    /// Write `data` (a multiple of [`SECTOR`] bytes) starting at `sector`.
    pub fn write(&self, mut sector: u64, data: &[u8]) -> Result<(), Errno> {
        if data.len() % SECTOR != 0 {
            return Err(err::EINVAL);
        }
        for chunk in data.chunks(FRAME_BYTES) {
            let n = (chunk.len() / SECTOR) as u64;
            self.buf()[..chunk.len()].copy_from_slice(chunk);
            self.call(OP_WRITE, sector, n)?;
            sector += n;
        }
        Ok(())
    }

    /// Everything written so far is durable when this returns `Ok`.
    pub fn flush(&self) -> Result<(), Errno> {
        self.call(OP_FLUSH, 0, 0).map(|_| ())
    }
}
