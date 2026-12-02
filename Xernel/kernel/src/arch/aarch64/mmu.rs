//! AArch64 virtual memory (4 KiB granule, 48-bit, 4 levels).
//!
//! The split is the hardware's own: `TTBR1_EL1` translates the upper half
//! (kernel image, HHDM, the device window below) and is the same for every
//! process; `TTBR0_EL1` translates the lower half and is switched per process.
//! An address space is therefore just the physical address of a lower-half
//! level-0 table — the kernel half needs no copying, unlike x86's PML4.
//!
//! All tables are edited through the HHDM. User entries are non-global (`nG`)
//! and tagged with ASID 0, so an address-space switch only has to drop the
//! non-global TLB entries (`TLBI ASIDE1IS`), never the kernel's.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::mm::frame;

const VALID: u64 = 1 << 0;
const TABLE: u64 = 1 << 1; // table descriptor at L0-L2, page descriptor at L3
const AP_EL0: u64 = 1 << 6;
const AP_RO: u64 = 1 << 7;
const SH_INNER: u64 = 3 << 8;
const AF: u64 = 1 << 10;
const NG: u64 = 1 << 11;
/// Software bit (55): the address space owns this leaf's frame (allocated
/// for it by `vspace_alloc_map`) and frees it in [`destroy`]. All other
/// mappings — shared frames, DMA, device memory — are borrowed.
pub const OWNED: u64 = 1 << 55;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const ADDR: u64 = 0x0000_ffff_ffff_f000;

/// Kernel VA of the device window: physical `[0, 1 GiB)` — on QEMU `virt` all
/// on-chip devices (GIC, UART, RTC, virtio-mmio, PCIe ECAM) live there.
const DEVICE_WINDOW: u64 = 0xffff_fe00_0000_0000;
const DEVICE_WINDOW_SIZE: u64 = 1 << 30;
/// Kernel scratch VA for the paging self-test.
const SCRATCH_VA: u64 = 0xffff_fd00_0000_0000;

static HHDM: AtomicU64 = AtomicU64::new(0);
static ATTR_NORMAL: AtomicU64 = AtomicU64::new(0);
static ATTR_DEVICE: AtomicU64 = AtomicU64::new(0);
static DEVICES: AtomicBool = AtomicBool::new(false);

/// The level-1 table of the device window; lives in the kernel image so the
/// window can be mapped before the frame allocator exists.
#[repr(C, align(4096))]
struct Table([u64; 512]);
static mut DEVICE_L1: Table = Table([0; 512]);

pub fn hhdm() -> u64 {
    HHDM.load(Ordering::Relaxed)
}

pub fn devices_mapped() -> bool {
    DEVICES.load(Ordering::Acquire)
}

/// Kernel virtual address of device register `phys` (inside the window).
pub fn device_va(phys: u64) -> u64 {
    DEVICE_WINDOW + phys
}

fn attr(idx: u64) -> u64 {
    idx << 2
}

/// Translate a kernel virtual address with the MMU itself (`AT S1E1R`).
fn kernel_phys(va: u64) -> Option<u64> {
    let par: u64;
    // SAFETY: address translation only reads the tables; PAR_EL1 is ours.
    unsafe {
        core::arch::asm!("at s1e1r, {va}", "isb", "mrs {par}, par_el1", va = in(reg) va, par = out(reg) par,
            options(nostack));
    }
    (par & 1 == 0).then_some((par & ADDR) | (va & 0xfff))
}

fn ttbr1_l0() -> u64 {
    let v: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, ttbr1_el1", out(reg) v, options(nomem, nostack)) };
    v & ADDR
}

/// Read MAIR, pick a Normal-WB and a Device-nGnRnE attribute slot, and map the
/// device window. Called first thing in `arch::init` (the UART lives there).
pub fn init(hhdm_offset: u64) {
    HHDM.store(hhdm_offset, Ordering::Relaxed);
    let mair: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, mair_el1", out(reg) mair, options(nomem, nostack)) };
    let byte = |i: u64| (mair >> (i * 8)) & 0xff;
    // Normal memory, inner+outer write-back (what Limine maps RAM with).
    let normal = (0..8).find(|&i| byte(i) == 0xff).unwrap_or(0);
    // An unused slot reads 0x00, which *is* Device-nGnRnE.
    let device = (0..8).find(|&i| byte(i) == 0x00).unwrap_or(7);
    ATTR_NORMAL.store(normal, Ordering::Relaxed);
    ATTR_DEVICE.store(device, Ordering::Relaxed);
    if byte(device) != 0 {
        // No free slot: claim the last one for device memory.
        let m = (mair & !(0xff << (device * 8))) | (0x00 << (device * 8));
        // SAFETY: slot 7 is not used by Limine's mappings (they use normal +
        // framebuffer slots); rewriting it changes only our device mappings.
        unsafe { core::arch::asm!("msr mair_el1, {}", "isb", in(reg) m, options(nostack)) };
    }

    // The device window: one 1 GiB block at L1, hung into TTBR1's L0.
    // SAFETY: DEVICE_L1 is only written here, before anything reads it.
    let l1_va = core::ptr::addr_of_mut!(DEVICE_L1) as u64;
    let Some(l1_pa) = kernel_phys(l1_va) else {
        return; // cannot happen with Limine; serial simply stays silent
    };
    // SAFETY: as above.
    unsafe {
        (*core::ptr::addr_of_mut!(DEVICE_L1)).0[0] =
            VALID | attr(device) | AF | PXN | UXN; // block: PA 0, EL1 RW
    }
    let l0 = (ttbr1_l0() + hhdm_offset) as *mut u64;
    let idx = ((DEVICE_WINDOW >> 39) & 0x1ff) as usize;
    // SAFETY: TTBR1's L0 table is reachable through the HHDM; slot `idx` is
    // outside the HHDM and the kernel image (checked: it must be empty).
    unsafe {
        if l0.add(idx).read_volatile() & VALID != 0 {
            return;
        }
        l0.add(idx).write_volatile(l1_pa | VALID | TABLE);
        core::arch::asm!("dsb ishst", "isb", options(nostack));
    }
    DEVICES.store(true, Ordering::Release);
}

fn sync_tables() {
    // SAFETY: barriers only.
    unsafe { core::arch::asm!("dsb ishst", "isb", options(nostack)) };
}

/// Walk from level-0 table `l0` to the level-3 entry for `va`, creating
/// missing tables when `create`. `None` if a level is missing (or a block).
fn walk(l0: u64, va: u64, create: bool) -> Option<*mut u64> {
    let hhdm = hhdm();
    let mut table = l0;
    for level in 0..3 {
        let idx = (va >> (39 - level * 9)) & 0x1ff;
        let e = (table + hhdm + idx * 8) as *mut u64;
        // SAFETY: page tables are frames reachable through the HHDM.
        let cur = unsafe { e.read_volatile() };
        if cur & VALID == 0 {
            if !create {
                return None;
            }
            let fresh = frame::alloc()?;
            // SAFETY: a fresh frame, mapped by the HHDM.
            unsafe { core::ptr::write_bytes((fresh + hhdm) as *mut u8, 0, 4096) };
            sync_tables();
            // SAFETY: see above.
            unsafe { e.write_volatile(fresh | VALID | TABLE) };
            table = fresh;
        } else if cur & TABLE == 0 {
            return None; // a block mapping: not ours to split
        } else {
            table = cur & ADDR;
        }
    }
    Some((table + hhdm + ((va >> 12) & 0x1ff) * 8) as *mut u64)
}

fn set_entry(l0: u64, va: u64, value: u64, overwrite: bool) -> bool {
    let Some(e) = walk(l0, va, true) else {
        return false;
    };
    // SAFETY: `e` is a level-3 entry inside a live table.
    unsafe {
        if !overwrite && e.read_volatile() & VALID != 0 {
            return false;
        }
        e.write_volatile(value);
    }
    sync_tables();
    true
}

fn user_entry(phys: u64, writable: bool, executable: bool, device: bool) -> u64 {
    let a = if device { ATTR_DEVICE.load(Ordering::Relaxed) } else { ATTR_NORMAL.load(Ordering::Relaxed) };
    let mut v = (phys & ADDR) | VALID | TABLE | attr(a) | AF | NG | AP_EL0 | PXN;
    if !device {
        v |= SH_INNER;
    }
    if !writable {
        v |= AP_RO;
    }
    if !executable || device {
        v |= UXN;
    }
    v
}

/// Map a user page into address space `l0` (need not be active). Fails if
/// the page is already mapped.
pub fn map_user(l0: u64, va: u64, pa: u64, writable: bool, executable: bool, owned: bool) -> bool {
    let own = if owned { OWNED } else { 0 };
    set_entry(l0, va, user_entry(pa, writable, executable, false) | own, false)
}

/// Tear down lower-half address space `l0`: free every frame it owns, all its
/// page tables and the level-0 table. Returns the number of frames given back.
///
/// # Safety
/// `l0` must come from [`new_space`], must not be active (its TLB entries are
/// non-global and dropped on every switch), and must never be used again.
pub unsafe fn destroy(l0: u64) -> u64 {
    fn walk(table: u64, level: u8) -> u64 {
        let base = (table + hhdm()) as *const u64;
        let mut freed = 0;
        for i in 0..512 {
            // SAFETY: page tables are frames reachable through the HHDM.
            let e = unsafe { base.add(i).read_volatile() };
            if e & VALID == 0 {
                continue;
            }
            if level == 3 {
                if e & OWNED != 0 {
                    frame::free(e & ADDR);
                    freed += 1;
                }
            } else if e & TABLE != 0 {
                freed += walk(e & ADDR, level + 1);
            }
        }
        frame::free(table);
        freed + 1
    }
    walk(l0, 0)
}

/// Map a user device page (uncached) into the active space; idempotent.
pub fn map_user_device(va: u64, pa: u64) -> bool {
    let l0 = current();
    if let Some(e) = walk(l0, va, false) {
        // SAFETY: a level-3 entry of the active table.
        if unsafe { e.read_volatile() } & VALID != 0 {
            return true;
        }
    }
    set_entry(l0, va, user_entry(pa, true, false, true), false)
}

/// Physical address of `va` in address space `l0`.
pub fn phys_of(l0: u64, va: u64) -> Option<u64> {
    let e = walk(l0, va, false)?;
    // SAFETY: a level-3 entry of a live table.
    let v = unsafe { e.read_volatile() };
    (v & VALID != 0).then_some((v & ADDR) | (va & 0xfff))
}

fn flush_va(va: u64) {
    // SAFETY: TLB maintenance for one page, all ASIDs.
    unsafe {
        core::arch::asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) (va >> 12) & 0xfff_ffff_ffff,
            options(nostack));
    }
}

/// Unmap one user page from the active space. The frame is not freed.
pub fn unmap_user(va: u64) -> bool {
    let Some(e) = walk(current(), va, false) else {
        return false;
    };
    // SAFETY: a level-3 entry of the active table.
    unsafe {
        if e.read_volatile() & VALID == 0 {
            return false;
        }
        e.write_volatile(0);
    }
    flush_va(va);
    true
}

/// Is `[va, va+len)` mapped and EL0-accessible (and writable when asked) in
/// the active space? The MMU answers itself: `AT S1E0R/W` translates as an
/// EL0 access would, permissions included.
pub fn user_range_ok(va: u64, len: u64, writable: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(last) = va.checked_add(len - 1) else {
        return false;
    };
    if last >= 1 << 48 {
        return false; // not a lower-half (TTBR0) address
    }
    let mut page = va & !0xfff;
    loop {
        let par: u64;
        // SAFETY: address translation only reads the tables.
        unsafe {
            if writable {
                core::arch::asm!("at s1e0w, {va}", "isb", "mrs {par}, par_el1", va = in(reg) page,
                    par = out(reg) par, options(nostack));
            } else {
                core::arch::asm!("at s1e0r, {va}", "isb", "mrs {par}, par_el1", va = in(reg) page,
                    par = out(reg) par, options(nostack));
            }
        }
        if par & 1 != 0 {
            return false;
        }
        if page >= last & !0xfff {
            return true;
        }
        page += 4096;
    }
}

/// A fresh, empty lower-half address space.
pub fn new_space() -> Option<u64> {
    let l0 = frame::alloc()?;
    // SAFETY: a fresh frame, mapped by the HHDM.
    unsafe { core::ptr::write_bytes((l0 + hhdm()) as *mut u8, 0, 4096) };
    Some(l0)
}

/// Make `l0` the active lower half and drop the old space's TLB entries
/// (only the non-global ones: the kernel's stay cached).
///
/// # Safety
/// `l0` must be a level-0 table from [`new_space`] (or the boot one).
pub unsafe fn switch(l0: u64) {
    // SAFETY: per the contract.
    unsafe {
        core::arch::asm!("dsb ish", "msr ttbr0_el1, {}", "isb", "tlbi aside1is, xzr", "dsb ish", "isb",
            in(reg) l0, options(nostack));
    }
}

pub fn current() -> u64 {
    let v: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, ttbr0_el1", out(reg) v, options(nomem, nostack)) };
    v & ADDR
}

/// Make freshly written code at kernel VA `[va, va+len)` visible to
/// instruction fetch: clean the data cache to the point of unification, then
/// invalidate the instruction cache for it.
pub fn sync_icache(va: u64, len: u64) {
    let ctr: u64;
    // SAFETY: reading a system register.
    unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    let dline = 4u64 << ((ctr >> 16) & 0xf);
    let iline = 4u64 << (ctr & 0xf);
    let end = va + len;
    let mut a = va & !(dline - 1);
    while a < end {
        // SAFETY: cache maintenance by VA on mapped kernel memory.
        unsafe { core::arch::asm!("dc cvau, {}", in(reg) a, options(nostack)) };
        a += dline;
    }
    // SAFETY: barrier.
    unsafe { core::arch::asm!("dsb ish", options(nostack)) };
    let mut a = va & !(iline - 1);
    while a < end {
        // SAFETY: as above.
        unsafe { core::arch::asm!("ic ivau, {}", in(reg) a, options(nostack)) };
        a += iline;
    }
    // SAFETY: barriers.
    unsafe { core::arch::asm!("dsb ish", "isb", options(nostack)) };
}

/// Kernel paging self-test: map a fresh frame at a scratch VA in the kernel
/// half, write and read a sentinel through it, and through the HHDM.
pub fn kernel_selftest() -> bool {
    let Some(pa) = frame::alloc() else {
        return false;
    };
    let a = ATTR_NORMAL.load(Ordering::Relaxed);
    let entry = (pa & ADDR) | VALID | TABLE | attr(a) | AF | SH_INNER | PXN | UXN;
    if !set_entry(ttbr1_l0(), SCRATCH_VA, entry, true) {
        return false;
    }
    flush_va(SCRATCH_VA);
    const SENTINEL: u64 = 0xdead_beef_cafe_f00d;
    let p = SCRATCH_VA as *mut u64;
    // SAFETY: SCRATCH_VA was just mapped read/write to a fresh frame.
    unsafe {
        p.write_volatile(SENTINEL);
        p.read_volatile() == SENTINEL && ((pa + hhdm()) as *const u64).read_volatile() == SENTINEL
    }
}

/// Address-space self-test: a fresh space, switched in, written and read at
/// a private address, switched back.
pub fn space_selftest() -> bool {
    let original = current();
    let Some(space) = new_space() else {
        return false;
    };
    const TEST_VA: u64 = 0x4000_0000;
    let Some(pa) = frame::alloc() else {
        return false;
    };
    if !map_user(space, TEST_VA, pa, true, false, true) {
        return false;
    }
    const SENTINEL: u64 = 0x1234_5678_9abc_def0;
    // SAFETY: `space` maps TEST_VA (user RW; EL1 may access it — no PAN), and
    // the kernel half is untouched by a TTBR0 switch. Restored right after.
    unsafe {
        switch(space);
        let p = TEST_VA as *mut u64;
        p.write_volatile(SENTINEL);
        let ok = p.read_volatile() == SENTINEL;
        switch(original);
        // The space owns TEST_VA's frame: tearing it down returns both the
        // frame and the four tables (L0..L3) it needed.
        ok && destroy(space) == 5
    }
}
