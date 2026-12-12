//! The display protocol: what a display driver (`drivers/gpu`, virtio-gpu)
//! and its clients agree on. A user-space contract like [`crate::blk`]:
//!
//! - the driver is published as `"gpu"` at the name service;
//! - `CALL(OP_SESSION)` on that cap returns a **badged** cap for the session;
//! - `CALL(OP_INFO)` returns `width << 32 | height` of the screen in pixels;
//!   a row is `width` pixels, 4 bytes each, `0x00RRGGBB` (little endian:
//!   bytes B, G, R, unused);
//! - `CALL(OP_ATTACH_FRAME)` returns the frame buffer itself as a `Frame`
//!   cap. The client draws into it directly: the device reads the same
//!   memory, nothing is copied;
//! - `CALL(OP_FLUSH)` with `x, y, w, h` (four little-endian u32s in the
//!   payload) shows that rectangle. Until then the screen keeps the old
//!   picture.
//!
//! Every session sees the same frame buffer: there is no composition. A
//! display server (`servers/disp`) is meant to be the only client.
//!
//! Reply word: `>= 0` result, `< 0` is `-errno` ([`crate::vfs::err`]).

use crate::ipc::{self, Msg};
use crate::vfs::err;
use crate::{names, shm};

pub const OP_INFO: u64 = 1; //                      -> width << 32 | height
pub const OP_FLUSH: u64 = 2; // x, y, w, h (u32 LE) -> 0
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

/// An open session with a display driver.
pub struct Display {
    ep: u64,
    fb: u64,
    pub width: u32,
    pub height: u32,
}

impl Display {
    /// Look the driver up as `name`, open a session and map the frame
    /// buffer. Uses three free slots: `tmp` (the published cap, freed
    /// again), `ep` (the session cap) and `frame` (the frame buffer's cap).
    pub fn open(names_slot: u64, name: &[u8], tmp: u64, ep: u64, frame: u64) -> Result<Self, Errno> {
        names::lookup(names_slot, name, tmp)?;
        let mut m = Msg::new(OP_SESSION);
        let r = ipc::call(tmp, &mut m, ipc::NO_CAP, ep);
        let _ = ipc::cap_delete(tmp);
        r.map_err(|_| err::EIO)?;
        reply(m.word)?;
        let mut m = Msg::new(OP_INFO);
        ipc::call(ep, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| err::EIO)?;
        let wh = reply(m.word)?;
        let mut m = Msg::new(OP_ATTACH_FRAME);
        ipc::call(ep, &mut m, ipc::NO_CAP, frame).map_err(|_| err::EIO)?;
        reply(m.word)?;
        let fb = shm::map(frame).map_err(|_| err::EIO)?;
        Ok(Self { ep, fb, width: (wh >> 32) as u32, height: wh as u32 })
    }

    /// The frame buffer: `width * height` pixels, row after row.
    pub fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the driver's frame is mapped at `fb` for as long as we
        // hold its cap and covers width * height pixels.
        unsafe { core::slice::from_raw_parts_mut(self.fb as *mut u32, self.width as usize * self.height as usize) }
    }

    /// Show the rectangle `(x, y, w, h)` of the frame buffer on the screen.
    pub fn flush(&self, x: u32, y: u32, w: u32, h: u32) -> Result<(), Errno> {
        let mut a = [0u8; 16];
        for (i, v) in [x, y, w, h].into_iter().enumerate() {
            a[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut m = Msg::with_data(OP_FLUSH, &a);
        ipc::call(self.ep, &mut m, ipc::NO_CAP, ipc::NO_CAP).map_err(|_| err::EIO)?;
        reply(m.word).map(|_| ())
    }
}
