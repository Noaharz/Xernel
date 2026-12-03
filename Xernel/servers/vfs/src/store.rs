//! Persistence for the `/data` subtree on a block device (`xstd::blk`).
//!
//! The disk is split into two equal **regions**. Each holds one complete
//! snapshot of `/data`: a header sector, then the payload.
//!
//! ```text
//! header: "XERNFS02" | generation u64 | payload length u64 | FNV-1a-64 of payload
//! payload: records in pre-order, record 0 = /data itself (implicit):
//!          kind u8 | name_len u16 | parent u32 (record index) | data_len u32 | name | data
//! ```
//!
//! A commit writes the new snapshot into the region that does **not** hold the
//! current one: payload, flush, header (generation + 1), flush. The header is
//! one sector, written last — until it lands, the old snapshot is the newest
//! valid one; after, the new one is. A crash at any point leaves one complete
//! snapshot. Mounting picks the valid header with the highest generation.

use alloc::vec;
use alloc::vec::Vec;

use xstd::blk::{Device, SECTOR};
use xstd::vfs::err;

const MAGIC: &[u8; 8] = b"XERNFS02";
pub const KIND_FILE: u8 = 1;
pub const KIND_DIR: u8 = 2;
/// Fixed bytes of one record before name and data.
pub const RECORD_HEAD: usize = 11;

pub struct Store {
    dev: Device,
    region: u64,
    /// Region holding the current snapshot, and its generation.
    active: u64,
    pub generation: u64,
}

/// One entry read back from disk.
pub struct Record {
    pub kind: u8,
    pub parent: usize,
    pub name: Vec<u8>,
    pub data: Vec<u8>,
}

fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

pub fn put_record(out: &mut Vec<u8>, kind: u8, parent: usize, name: &[u8], data: &[u8]) {
    out.push(kind);
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&(parent as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
}

fn parse(mut p: &[u8]) -> Option<Vec<Record>> {
    let mut recs = Vec::new();
    while !p.is_empty() {
        if p.len() < RECORD_HEAD {
            return None;
        }
        let kind = p[0];
        let nl = usize::from(u16::from_le_bytes([p[1], p[2]]));
        let parent = u32::from_le_bytes([p[3], p[4], p[5], p[6]]) as usize;
        let dl = u32::from_le_bytes([p[7], p[8], p[9], p[10]]) as usize;
        p = &p[RECORD_HEAD..];
        // Parents come first (pre-order): index 0 is /data, records are 1..
        if p.len() < nl + dl || parent > recs.len() || nl == 0 || !(kind == KIND_FILE || kind == KIND_DIR) {
            return None;
        }
        recs.push(Record { kind, parent, name: p[..nl].to_vec(), data: p[nl..nl + dl].to_vec() });
        p = &p[nl + dl..];
    }
    Some(recs)
}

impl Store {
    /// Bytes one snapshot may take.
    pub fn capacity(&self) -> usize {
        (self.region as usize - 1) * SECTOR
    }

    /// Read the newest valid snapshot. `Ok(None)`: the disk holds none (a
    /// fresh disk) — the caller starts empty and commits.
    pub fn mount(dev: Device) -> Result<(Self, Option<Vec<Record>>), i64> {
        let region = dev.sectors() / 2;
        if region < 2 {
            return Err(err::ENOSPC);
        }
        let mut st = Self { dev, region, active: 1, generation: 0 };
        let mut best: Option<(u64, u64, Vec<Record>)> = None;
        for r in 0..2 {
            let mut h = vec![0u8; SECTOR];
            st.dev.read(r * region, &mut h)?;
            let (gen, len, sum) = (u64_at(&h, 8), u64_at(&h, 16) as usize, u64_at(&h, 24));
            if &h[..8] != MAGIC || len > st.capacity() || best.as_ref().is_some_and(|b| b.0 >= gen) {
                continue;
            }
            let mut p = vec![0u8; len.div_ceil(SECTOR) * SECTOR];
            st.dev.read(r * region + 1, &mut p)?;
            p.truncate(len);
            if fnv(&p) != sum {
                continue; // torn or damaged: the other region stands
            }
            if let Some(recs) = parse(&p) {
                best = Some((gen, r, recs));
            }
        }
        Ok(match best {
            Some((gen, r, recs)) => {
                st.generation = gen;
                st.active = r;
                (st, Some(recs))
            }
            None => (st, None),
        })
    }

    /// Make `payload` the durable state of `/data` (see the module doc).
    pub fn commit(&mut self, mut payload: Vec<u8>) -> Result<(), i64> {
        if payload.len() > self.capacity() {
            return Err(err::ENOSPC);
        }
        let len = payload.len();
        let sum = fnv(&payload);
        payload.resize(len.div_ceil(SECTOR) * SECTOR, 0);
        let target = 1 - self.active;
        let base = target * self.region;
        if !payload.is_empty() {
            self.dev.write(base + 1, &payload)?;
        }
        self.dev.flush()?;
        let mut h = vec![0u8; SECTOR];
        h[..8].copy_from_slice(MAGIC);
        h[8..16].copy_from_slice(&(self.generation + 1).to_le_bytes());
        h[16..24].copy_from_slice(&(len as u64).to_le_bytes());
        h[24..32].copy_from_slice(&sum.to_le_bytes());
        self.dev.write(base, &h)?;
        self.dev.flush()?;
        self.generation += 1;
        self.active = target;
        Ok(())
    }
}
