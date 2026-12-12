//! The modern virtio-pci transport (virtio 1.x, "non-transitional"):
//! devices such as virtio-gpu and virtio-sound have only this interface,
//! no legacy I/O ports.
//!
//! The device describes where its register blocks live through vendor
//! specific PCI capabilities (id 0x09): common configuration, notification
//! area, interrupt status, device configuration — each as (BAR, offset,
//! length). [`register_window`] turns them into one page-aligned physical
//! range, which a parent hands the driver as an `IoMem` cap
//! (`IOMEM_DERIVE`); [`Transport::open`] maps it and finds the blocks.
//!
//! [`Queue`] is a split virtqueue with one request in flight at a time: the
//! driver submits a chain and polls the used ring (no interrupts yet).

use core::sync::atomic::{fence, Ordering};
use xstd::hw;

/// Vendor-specific PCI capability.
const PCI_CAP_VENDOR: u8 = 0x09;
pub const CAP_COMMON: u8 = 1;
pub const CAP_NOTIFY: u8 = 2;
pub const CAP_ISR: u8 = 3;
pub const CAP_DEVICE: u8 = 4;

/// Device status bits.
pub const ST_ACK: u8 = 1;
pub const ST_DRIVER: u8 = 2;
pub const ST_DRIVER_OK: u8 = 4;
pub const ST_FEATURES_OK: u8 = 8;
pub const ST_FAILED: u8 = 128;

/// VIRTIO_F_VERSION_1: the device speaks virtio 1.x. Required here.
pub const F_VERSION_1: u64 = 1 << 32;

// Common configuration layout (virtio 1.x, 4.1.4.3).
const C_DEV_FEAT_SEL: u64 = 0x00;
const C_DEV_FEAT: u64 = 0x04;
const C_DRV_FEAT_SEL: u64 = 0x08;
const C_DRV_FEAT: u64 = 0x0C;
const C_NUM_QUEUES: u64 = 0x12;
const C_STATUS: u64 = 0x14;
const C_Q_SELECT: u64 = 0x16;
const C_Q_SIZE: u64 = 0x18;
const C_Q_ENABLE: u64 = 0x1C;
const C_Q_NOTIFY_OFF: u64 = 0x1E;
const C_Q_DESC: u64 = 0x20;
const C_Q_DRIVER: u64 = 0x28;
const C_Q_DEVICE: u64 = 0x30;

const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;

const PAGE: u64 = 4096;

/// One virtio PCI capability.
#[derive(Clone, Copy)]
pub struct Cap {
    pub kind: u8,
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
    /// Notify capability: `notify_off_multiplier`; otherwise 0.
    pub extra: u32,
}

fn cfg8(dev: u64, off: u64) -> u8 {
    (hw::pci_read(0, dev, 0, off & !3) >> (8 * (off & 3))) as u8
}

/// Call `f` for every virtio capability of bus-0 device `dev`.
pub fn caps(dev: u64, mut f: impl FnMut(Cap)) {
    // Status register bit 4: the device has a capability list.
    if hw::pci_read(0, dev, 0, 4) & (1 << 20) == 0 {
        return;
    }
    let mut p = u64::from(cfg8(dev, 0x34)) & !3;
    let mut guard = 0;
    while p != 0 && guard < 48 {
        guard += 1;
        let head = hw::pci_read(0, dev, 0, p);
        if head as u8 == PCI_CAP_VENDOR {
            let kind = (head >> 24) as u8;
            let bar = hw::pci_read(0, dev, 0, p + 4) as u8;
            let offset = hw::pci_read(0, dev, 0, p + 8);
            let length = hw::pci_read(0, dev, 0, p + 12);
            let extra = if kind == CAP_NOTIFY { hw::pci_read(0, dev, 0, p + 16) } else { 0 };
            f(Cap { kind, bar, offset, length, extra });
        }
        p = u64::from((head >> 8) as u8) & !3;
    }
}

/// Physical address of memory BAR `bar` (64-bit BARs included), `None` for
/// an I/O BAR or one the firmware left unassigned.
pub fn bar_addr(dev: u64, bar: u8) -> Option<u64> {
    if bar > 5 {
        return None;
    }
    let off = 0x10 + 4 * u64::from(bar);
    let v = hw::pci_read(0, dev, 0, off);
    if v & 1 == 1 {
        return None;
    }
    let mut addr = u64::from(v & !0xF);
    if (v >> 1) & 3 == 2 && bar < 5 {
        addr |= u64::from(hw::pci_read(0, dev, 0, off + 4)) << 32;
    }
    (addr != 0).then_some(addr)
}

/// The page-aligned physical range `(base, len)` from the start of the BAR
/// that holds all four register blocks of the virtio device `dev`. `None` if a block is missing
/// or they are spread over several BARs (not supported).
pub fn register_window(dev: u64) -> Option<(u64, u64)> {
    let mut bar = None;
    let mut hi = 0u64;
    let mut seen = 0u8;
    let mut mixed = false;
    caps(dev, |c| {
        if !(CAP_COMMON..=CAP_DEVICE).contains(&c.kind) {
            return;
        }
        if *bar.get_or_insert(c.bar) != c.bar {
            mixed = true;
        }
        seen |= 1 << c.kind;
        hi = hi.max(u64::from(c.offset) + u64::from(c.length));
    });
    if mixed || seen != 0b1_1110 {
        return None;
    }
    // From the start of the BAR: the kernel recognises the cap as one for
    // this device by its BAR address (PCI_COMMAND). Memory BARs of 4 KiB
    // and more are page-aligned.
    let base = bar_addr(dev, bar?)?;
    if base % PAGE != 0 {
        return None;
    }
    let end = (base + hi).div_ceil(PAGE) * PAGE;
    Some((base, end - base))
}

/// A device's register blocks, mapped.
pub struct Transport {
    pub dev: u64,
    common: u64,
    notify: u64,
    notify_mul: u64,
    /// Device-specific configuration (its layout depends on the device).
    pub device_cfg: u64,
    /// The mapped window, for checks against its bounds.
    pub window: (u64, u64),
}

/// Volatile accessors at a virtual address.
fn r8(a: u64) -> u8 {
    // SAFETY: callers pass addresses inside the mapped register window.
    unsafe { (a as *const u8).read_volatile() }
}
fn r16(a: u64) -> u16 {
    // SAFETY: as above.
    unsafe { (a as *const u16).read_volatile() }
}
fn r32(a: u64) -> u32 {
    // SAFETY: as above.
    unsafe { (a as *const u32).read_volatile() }
}
fn w8(a: u64, v: u8) {
    // SAFETY: as above.
    unsafe { (a as *mut u8).write_volatile(v) }
}
fn w16(a: u64, v: u16) {
    // SAFETY: as above.
    unsafe { (a as *mut u16).write_volatile(v) }
}
fn w32(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { (a as *mut u32).write_volatile(v) }
}
/// 64-bit fields as two 32-bit halves (the spec allows it, 4.1.3.1).
fn w64(a: u64, v: u64) {
    w32(a, v as u32);
    w32(a + 4, (v >> 32) as u32);
}

impl Transport {
    /// Map the register window of bus-0 device `dev` (the caller needs an
    /// `IoMem` cap covering [`register_window`]) and find the blocks. The
    /// error says which step failed.
    pub fn open(dev: u64) -> Result<Self, &'static str> {
        let window = register_window(dev).ok_or("keine virtio-Register-Capabilities")?;
        let va = hw::iomap(window.0, window.1).map_err(|_| "IOMAP des Registerfensters verweigert")?;
        let mut t = Self { dev, common: 0, notify: 0, notify_mul: 0, device_cfg: 0, window };
        let mut ok = true;
        caps(dev, |c| {
            // Other kinds (PCI config access, shared memory) are not ours.
            if !(CAP_COMMON..=CAP_DEVICE).contains(&c.kind) {
                return;
            }
            let Some(base) = bar_addr(dev, c.bar) else {
                ok = false;
                return;
            };
            let at = va + (base + u64::from(c.offset) - window.0);
            match c.kind {
                CAP_COMMON => t.common = at,
                CAP_NOTIFY => {
                    t.notify = at;
                    t.notify_mul = u64::from(c.extra);
                }
                CAP_DEVICE => t.device_cfg = at,
                _ => {}
            }
        });
        if ok && t.common != 0 && t.notify != 0 && t.device_cfg != 0 {
            Ok(t)
        } else {
            Err("Registerbloecke unvollstaendig")
        }
    }

    pub fn status(&self) -> u8 {
        r8(self.common + C_STATUS)
    }

    pub fn set_status(&self, s: u8) {
        w8(self.common + C_STATUS, s);
    }

    /// Reset the device; it forgets queues and features.
    pub fn reset(&self) -> bool {
        self.set_status(0);
        for _ in 0..1_000_000 {
            if self.status() == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    pub fn num_queues(&self) -> u16 {
        r16(self.common + C_NUM_QUEUES)
    }

    /// Reset, acknowledge, and accept `wanted` features (plus VERSION_1,
    /// which is required). Returns the accepted set, or `None` if the
    /// device refuses (then it is left in FAILED).
    pub fn negotiate(&self, wanted: u64) -> Option<u64> {
        if !self.reset() {
            return None;
        }
        self.set_status(ST_ACK);
        self.set_status(ST_ACK | ST_DRIVER);
        let mut offered = 0u64;
        for sel in 0..2u32 {
            w32(self.common + C_DEV_FEAT_SEL, sel);
            offered |= u64::from(r32(self.common + C_DEV_FEAT)) << (32 * sel);
        }
        if offered & F_VERSION_1 == 0 {
            self.set_status(ST_FAILED);
            return None;
        }
        let accepted = offered & (wanted | F_VERSION_1);
        for sel in 0..2u32 {
            w32(self.common + C_DRV_FEAT_SEL, sel);
            w32(self.common + C_DRV_FEAT, (accepted >> (32 * sel)) as u32);
        }
        self.set_status(ST_ACK | ST_DRIVER | ST_FEATURES_OK);
        if self.status() & ST_FEATURES_OK == 0 {
            self.set_status(ST_FAILED);
            return None;
        }
        Some(accepted)
    }

    /// Set up queue `idx` with at most `max` entries (memory from the
    /// caller's budget). Call between [`Self::negotiate`] and
    /// [`Self::driver_ok`].
    pub fn queue(&self, idx: u16, max: u16) -> Option<Queue> {
        w16(self.common + C_Q_SELECT, idx);
        let dev_max = r16(self.common + C_Q_SIZE);
        if dev_max == 0 {
            return None;
        }
        // Power of two, at most `max` and what the device offers.
        let mut n = 1u16;
        while n * 2 <= dev_max.min(max).min(128) {
            n *= 2;
        }
        let n64 = u64::from(n);
        let avail_off = 16 * n64;
        let used_off = (avail_off + 6 + 2 * n64 + 3) & !3;
        let total = used_off + 6 + 8 * n64;
        let (va, phys) = hw::dma_alloc(total).ok()?;
        w16(self.common + C_Q_SIZE, n);
        w64(self.common + C_Q_DESC, phys);
        w64(self.common + C_Q_DRIVER, phys + avail_off);
        w64(self.common + C_Q_DEVICE, phys + used_off);
        let off = u64::from(r16(self.common + C_Q_NOTIFY_OFF));
        w16(self.common + C_Q_ENABLE, 1);
        Some(Queue {
            idx,
            n,
            desc: va,
            avail: va + avail_off,
            used: va + used_off,
            notify: self.notify + off * self.notify_mul,
            next: 0,
        })
    }

    /// Tell the device the driver is ready: queues are live from now on.
    pub fn driver_ok(&self) {
        self.set_status(ST_ACK | ST_DRIVER | ST_FEATURES_OK | ST_DRIVER_OK);
    }
}

/// A split virtqueue with one request in flight at a time.
pub struct Queue {
    idx: u16,
    n: u16,
    desc: u64,
    avail: u64,
    used: u64,
    notify: u64,
    /// Requests submitted so far (wrapping): the avail and used index.
    next: u16,
}

impl Queue {
    pub fn size(&self) -> u16 {
        self.n
    }

    /// Submit one chain of buffers `(phys, len, device_writes)` and wait
    /// until the device has used it. Returns the length the device wrote,
    /// or `None` (chain too long, or the device did not answer in time).
    pub fn submit_wait(&mut self, bufs: &[(u64, u32, bool)]) -> Option<u32> {
        if bufs.is_empty() || bufs.len() > usize::from(self.n) {
            return None;
        }
        for (i, &(addr, len, write)) in bufs.iter().enumerate() {
            let p = self.desc + 16 * i as u64;
            let last = i + 1 == bufs.len();
            let flags = if write { DESC_WRITE } else { 0 } | if last { 0 } else { DESC_NEXT };
            // SAFETY: descriptor `i < n` lies in our queue memory.
            unsafe {
                (p as *mut u64).write_volatile(addr);
                ((p + 8) as *mut u32).write_volatile(len);
                ((p + 12) as *mut u16).write_volatile(flags);
                ((p + 14) as *mut u16).write_volatile(if last { 0 } else { i as u16 + 1 });
            }
        }
        let slot = u64::from(self.next % self.n);
        w16(self.avail + 4 + 2 * slot, 0); // the chain starts at descriptor 0
        self.next = self.next.wrapping_add(1);
        fence(Ordering::SeqCst);
        w16(self.avail + 2, self.next);
        fence(Ordering::SeqCst);
        w16(self.notify, self.idx);
        for _ in 0..20_000_000u64 {
            if r16(self.used + 2) == self.next {
                fence(Ordering::SeqCst);
                let e = self.used + 4 + 8 * u64::from((self.next.wrapping_sub(1)) % self.n);
                return Some(r32(e + 4));
            }
            xstd::process::yield_now();
        }
        None
    }
}
