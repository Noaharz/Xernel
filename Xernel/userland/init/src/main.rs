#![no_std]
#![no_main]

//! `init` — Xernel's first user program, demonstrating the bring-up syscall ABI.
//!
//! It is a freestanding (no_std, no alloc) ring-3 program. It talks to the
//! kernel only through `syscall`. This build prints a small boot banner and
//! some real system information queried from the kernel, then exits — a tiny
//! "first OS" you can grow.
//!
//! Syscall ABI: number in `rax`, args in `rdi, rsi, rdx`, return in `rax`.
//! `syscall` clobbers `rcx` and `r11`.

use core::arch::asm;

const SYS_WRITE: u64 = 1;
const SYS_EXIT: u64 = 2;
const SYS_SBRK: u64 = 8;
const SYS_FB_INFO: u64 = 9;
const SYS_GETPID: u64 = 10;
const SYS_YIELD: u64 = 11;
const SYS_PCI_READ: u64 = 12;
const SYS_IOMAP: u64 = 13;
const SYS_DMA_ALLOC: u64 = 14;
const SYS_PORT_IN: u64 = 15;
const SYS_PORT_OUT: u64 = 16;
const SYS_CAP_IDENTIFY: u64 = 17;
const SYS_SEND: u64 = 18;
const SYS_RECV: u64 = 19;
const SYS_SPAWN: u64 = 20;
const SYS_SIGNAL: u64 = 21;
const SYS_WAIT: u64 = 22;
const SYS_FRAME_ALLOC: u64 = 23;
const SYS_MAP_FRAME: u64 = 24;
const SYS_SPAWN_ENV: u64 = 25;
const SYS_GET_STATUS: u64 = 26;
const SYS_GETENVP: u64 = 27;
const SYS_LOG_READ: u64 = 28;
const SYS_KILL: u64 = 29;
const SYS_WAIT_PID: u64 = 30;
const SYS_CAP_GRANT: u64 = 31;
const SYS_CLOCK_NS: u64 = 32;
const SYS_ENDPOINT_NEW: u64 = 34;
const SYS_FAULT_SET: u64 = 35;
const SYS_FAULT_INFO: u64 = 36;
const SYS_RESUME: u64 = 37;
const SYS_CAP_MINT: u64 = 38;
const SYS_CAP_DELETE: u64 = 41;
/// OR into SPAWN's module index: create the child suspended (xabi::nr).
const SPAWN_SUSPENDED: u64 = 1 << 63;
const FAULT_TAG: u64 = 0xFA17 << 48;
const FAULT_KIND_PAGE: u64 = 1;
/// The architecture's exception number for a user page fault, as FAULT_INFO
/// reports it: x86 vector 14 (#PF); AArch64 exception class 0x24 (data abort
/// from a lower exception level).
#[cfg(target_arch = "x86_64")]
const PAGE_FAULT_VECTOR: u64 = 14;
#[cfg(target_arch = "aarch64")]
const PAGE_FAULT_VECTOR: u64 = 0x24;
const SYS_SYSINFO: u64 = 5;
const SYS_GET_TICKS: u64 = 4;

/// Endpoint capability slots (seeded by the kernel): `EP_SLOT` carries requests
/// from a client to the file-service, `REPLY_EP_SLOT` carries replies back.
/// `NO_CAP` is the send/recv sentinel for "no capability".
const EP_SLOT: u64 = 3;
const REPLY_EP_SLOT: u64 = 4;
const NOTIF_SLOT: u64 = 5;
const NO_CAP: u64 = u64::MAX;

/// Readiness bits the services raise on the notification once up.
const READY_BIT: u64 = 0x1;
const NET_READY_BIT: u64 = 0x2;

/// File-service protocol. A request is one `u64`: the opcode in the top byte,
/// its argument in the low 56 bits. Each request gets exactly one `u64` reply.
const OP_BYE: u64 = 0; // stop serving (no reply)
const OP_NFILES: u64 = 1; // -> number of files
const OP_FSIZE: u64 = 2; // arg = index            -> file size in bytes
const OP_NAMECH: u64 = 3; // arg = index<<8 | pos   -> one byte of the name
const OP_DATACH: u64 = 4; // arg = index<<16 | off  -> one byte of the contents
const OP_READFILE: u64 = 5; // arg = index   -> size; reply GRANTS a Frame cap to
                            //                  the shared page holding the file

/// Network-service protocol. Every net op carries the socket index in the top
/// 4 bits of the 56-bit argument (see `SOCK_SHIFT`), so the service can track
/// several concurrent TCP connections at once.
const OP_NET_CONNECT: u64 = 10; // arg = sock | ip[31..0] | port[47..32] -> 0/MAX
const OP_NET_SEND: u64 = 11; // arg = sock | len -> #bytes sent
const OP_NET_RECV: u64 = 12; // arg = sock | max -> #bytes received
const OP_NET_CLOSE: u64 = 13; // arg = sock -> 0
const OP_NET_GET_FRAME: u64 = 14; // arg = sock -> size; reply GRANTS a Frame cap
const OP_NET_GET_READY: u64 = 15; // arg = (unused) -> bitmask of sockets with data

/// Concurrent TCP connections the network service tracks. Each socket gets its
/// own local port (`49152 + index`) and its own shared data frame.
const SOCK_MAX: usize = 4;
/// Socket index lives in the top 4 bits of the op argument; the lower 52 bits
/// hold the op-specific payload.
const SOCK_SHIFT: u64 = 52;
const SOCK_MASK: u64 = 0xF;
const ARG_MASK: u64 = (1 << 52) - 1;

/// Ready-set bits on the shared notification (slot 5): bits 0/1 report service
/// readiness (`READY_BIT`, `NET_READY_BIT`), socket `i`'s data-readiness is
/// `1 << (NET_SOCK_BIT + i)` — one WAIT yields which of several sockets are
/// readable, the select/epoll shape.
const NET_SOCK_BIT: u64 = 2;

/// CNode slots for the shared-memory frames on BOTH sides (different address
/// spaces, so the same indexes are free in each): the service allocates one
/// shared page per socket here and grants a copy of the cap; the client receives
/// that cap here and maps it. Slots 0–2 are device caps (pid 0 only), 3/4 the
/// endpoints, 5 the notification — slot 6 is the first free one. Socket `i`
/// uses slot `SHM_FRAME_SLOT + i`.
const SHM_FRAME_SLOT: u64 = 6;

/// First CNode slot used for `Process` capabilities handed back by SPAWN.
/// Slots 6..9 hold the per-socket frame caps, so process handles start at 10.
const PROC_SLOT_BASE: u64 = 10;

/// Slot in a granted child where the parent parks a delegated `Frame` cap.
const GRANTED_FRAME_SLOT: u64 = 6;
/// Root's slot for the `Process` cap of the cap-grant demo child.
const GRANT_PROC_SLOT: u64 = PROC_SLOT_BASE + 1;
/// Root's slot holding the `Frame` cap it delegates to that child.
const GRANT_SRC_SLOT: u64 = PROC_SLOT_BASE + 2;

const STDOUT: u64 = 1;

#[cfg(target_arch = "aarch64")]
#[inline]
fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    syscall4(nr, a1, a2, a3, 0)
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn syscall4(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    let ret: u64;
    // SAFETY: Xernel syscall ABI on AArch64 (`svc #0`, number in x8).
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a1 => ret, in("x1") a2, in("x2") a3, in("x3") a4,
             options(nostack));
    }
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    let ret: u64;
    // SAFETY: Xernel syscall ABI; rcx/r11 are clobbered by the instruction.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn syscall4(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    let ret: u64;
    // SAFETY: Xernel syscall ABI; arg 4 goes in r10 (rcx is clobbered by syscall).
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

fn write(bytes: &[u8]) {
    syscall3(SYS_WRITE, STDOUT, bytes.as_ptr() as u64, bytes.len() as u64);
}

/// Print `v` as `digits` lowercase hex digits (no `0x` prefix).
fn print_hex(mut v: u64, digits: usize) {
    let mut buf = [0u8; 16];
    let mut i = digits;
    while i > 0 {
        i -= 1;
        let nib = (v & 0xF) as u8;
        buf[i] = if nib < 10 { b'0' + nib } else { b'a' + nib - 10 };
        v >>= 4;
    }
    write(&buf[..digits]);
}

fn pci_read(bus: u64, dev: u64, func: u64, offset: u64) -> u32 {
    syscall4(SYS_PCI_READ, bus, dev, func, offset) as u32
}

/// Scan PCI bus 0 from user space and report devices. Returns the slot of the
/// first virtio device (vendor 0x1AF4), or 0xFF if none.
fn pci_scan() -> u64 {
    print(" PCI-Scan (Bus 0):\n");
    let mut virtio = 0xFFu64;
    for dev in 0..32u64 {
        let id = pci_read(0, dev, 0, 0); // offset 0: vendor | device<<16
        let vendor = (id & 0xFFFF) as u16;
        if vendor == 0xFFFF {
            continue; // no device in this slot
        }
        let device = (id >> 16) as u16;
        print("   dev ");
        print_u64(dev);
        print(": vendor 0x");
        print_hex(u64::from(vendor), 4);
        print(" device 0x");
        print_hex(u64::from(device), 4);
        if vendor == 0x1af4 {
            print("   <- VIRTIO");
            if virtio == 0xFF {
                virtio = dev;
            }
        }
        print("\n");
    }
    virtio
}

/// Find the PCI bus-0 slot of the virtio device with device-id `devid`
/// (0x1001 = block, 0x1000 = network), or 0xFF if absent. Lets us pick a
/// specific virtio device now that several are present.
fn pci_find_virtio(devid: u16) -> u64 {
    for dev in 0..32u64 {
        let id = pci_read(0, dev, 0, 0);
        if (id & 0xFFFF) as u16 == 0x1af4 && (id >> 16) as u16 == devid {
            return dev;
        }
    }
    0xFF
}

/// The `nth` (0-based) virtio device with device-id `devid` on bus 0, or 0xFF.
fn pci_find_virtio_nth(devid: u16, nth: usize) -> u64 {
    let mut seen = 0;
    for dev in 0..32u64 {
        let id = pci_read(0, dev, 0, 0);
        if (id & 0xFFFF) as u16 == 0x1af4 && (id >> 16) as u16 == devid {
            if seen == nth {
                return dev;
            }
            seen += 1;
        }
    }
    0xFF
}

fn iomap(phys: u64, len: u64) -> u64 {
    syscall3(SYS_IOMAP, phys, len, 0)
}

fn port_in(port: u16, size: u64) -> u32 {
    syscall3(SYS_PORT_IN, u64::from(port), size, 0) as u32
}

fn port_out(port: u16, size: u64, value: u32) {
    syscall3(SYS_PORT_OUT, u64::from(port), size, u64::from(value));
}

// --- Legacy virtio-blk register offsets (relative to the I/O BAR base) ---
const VIO_DEVICE_FEATURES: u16 = 0x00; // u32, R
const VIO_GUEST_FEATURES: u16 = 0x04; // u32, W
const VIO_QUEUE_PFN: u16 = 0x08; // u32, RW (phys >> 12)
const VIO_QUEUE_SIZE: u16 = 0x0C; // u16, R
const VIO_QUEUE_SELECT: u16 = 0x0E; // u16, W
const VIO_QUEUE_NOTIFY: u16 = 0x10; // u16, W
const VIO_STATUS: u16 = 0x12; // u8, RW
const VIO_CONFIG: u16 = 0x14; // device config begins here (no MSI-X)

// Device-status bits.
const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;

// Descriptor flags + request type.
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2; // device writes into this buffer
const BLK_T_IN: u32 = 0; // read
const BLK_T_OUT: u32 = 1; // write

const QALIGN: u64 = 4096;

fn align_up(x: u64, a: u64) -> u64 {
    (x + a - 1) & !(a - 1)
}

/// A brought-up virtio-blk device: virtqueue 0 is ready and request buffers are
/// allocated. Reused across requests by `blk_rw` — the user-space block layer.
struct Blk {
    io: u16,
    q_va: u64,
    used_off: u64,
    n: u64,
    avail_va: u64,
    hdr_va: u64,
    hdr_phys: u64,
    data_va: u64,
    data_phys: u64,
    status_va: u64,
    status_phys: u64,
    seq: u16, // number of requests submitted so far (= expected used.idx)
}

/// Bring up virtio-blk device `dev`: status handshake, feature negotiation,
/// virtqueue 0 layout and request-buffer allocation. Returns a handle for
/// `blk_rw`, or `None` on failure. Prints the device capacity.
fn blk_init(dev: u64) -> Option<Blk> {
    let bar0 = pci_read(0, dev, 0, 0x10);
    if (bar0 & 1) != 1 {
        print(" virtio-blk: BAR0 ist kein I/O-Port\n");
        return None;
    }
    let io = (bar0 & 0xFFFC) as u16; // legacy virtio register block
    print(" virtio-blk @ I/O 0x");
    print_hex(u64::from(io), 4);
    print("\n");

    // Status handshake: reset -> ACKNOWLEDGE -> DRIVER.
    port_out(io + VIO_STATUS, 1, 0);
    port_out(io + VIO_STATUS, 1, ST_ACK);
    port_out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER);

    // Capacity (device config, u64 count of 512-byte sectors).
    let lo = u64::from(port_in(io + VIO_CONFIG, 4));
    let hi = u64::from(port_in(io + VIO_CONFIG + 4, 4));
    let sectors = lo | (hi << 32);
    print(" Kapazität: ");
    print_u64(sectors);
    print(" Sektoren (");
    print_u64(sectors * 512 / 1024);
    print(" KiB)\n");

    // Feature negotiation: we need nothing fancy -> accept none.
    let _devf = port_in(io + VIO_DEVICE_FEATURES, 4);
    port_out(io + VIO_GUEST_FEATURES, 4, 0);

    // Virtqueue 0: read its device-fixed size, lay out the legacy vring
    // (desc | avail | pad | used) in one contiguous DMA buffer.
    port_out(io + VIO_QUEUE_SELECT, 2, 0);
    let n = u64::from(port_in(io + VIO_QUEUE_SIZE, 2));
    if n == 0 {
        print(" virtio-blk: queue 0 nicht vorhanden\n");
        return None;
    }
    let desc_sz = 16 * n;
    let used_off = align_up(desc_sz + 6 + 2 * n, QALIGN);
    let total = used_off + 6 + 8 * n;

    let (q_va, q_phys) = dma_alloc(total);
    if q_va == u64::MAX {
        print(" virtio-blk: queue-DMA FEHLER\n");
        return None;
    }
    port_out(io + VIO_QUEUE_PFN, 4, (q_phys >> 12) as u32);
    port_out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER | ST_DRIVER_OK);

    // Request buffers: header (16) | data (512) | status (1), one DMA page.
    let (b_va, b_phys) = dma_alloc(4096);
    if b_va == u64::MAX {
        print(" virtio-blk: req-DMA FEHLER\n");
        return None;
    }
    Some(Blk {
        io,
        q_va,
        used_off,
        n,
        avail_va: q_va + desc_sz,
        hdr_va: b_va,
        hdr_phys: b_phys,
        data_va: b_va + 16,
        data_phys: b_phys + 16,
        status_va: b_va + 16 + 512,
        status_phys: b_phys + 16 + 512,
        seq: 0,
    })
}

/// Transfer one 512-byte sector to/from the device: read (`write = false`) or
/// write (`write = true`) sector `sector` through the 512-byte buffer `buf`.
/// Returns `true` on success. Polls the used ring for completion (no IRQ).
fn blk_rw(b: &mut Blk, sector: u64, write: bool, buf: *mut u8) -> bool {
    // SAFETY: every address below is mapped DMA/user memory set up by blk_init;
    // the buffers are physically contiguous for the device to DMA.
    unsafe {
        // Request header: type, reserved, sector.
        (b.hdr_va as *mut u32).write_volatile(if write { BLK_T_OUT } else { BLK_T_IN });
        ((b.hdr_va + 4) as *mut u32).write_volatile(0);
        ((b.hdr_va + 8) as *mut u64).write_volatile(sector);
        (b.status_va as *mut u8).write_volatile(0xFF); // sentinel

        // For a write we fill the data buffer (device READS it); for a read the
        // device WRITES into it (DESC_WRITE).
        if write {
            for i in 0..512usize {
                ((b.data_va + i as u64) as *mut u8).write_volatile(*buf.add(i));
            }
        }
        let data_flags = DESC_NEXT | if write { 0 } else { DESC_WRITE };
        write_desc(b.q_va, 0, b.hdr_phys, 16, DESC_NEXT, 1);
        write_desc(b.q_va, 1, b.data_phys, 512, data_flags, 2);
        write_desc(b.q_va, 2, b.status_phys, 1, DESC_WRITE, 0);

        // Publish descriptor head 0 into the next available-ring slot, bump idx.
        let slot = u64::from(b.seq) % b.n;
        ((b.avail_va + 4 + 2 * slot) as *mut u16).write_volatile(0);
        b.seq = b.seq.wrapping_add(1);
        ((b.avail_va + 2) as *mut u16).write_volatile(b.seq);
    }

    port_out(b.io + VIO_QUEUE_NOTIFY, 2, 0);

    // Poll the used ring until it catches up to our submitted count.
    let used_idx = (b.q_va + b.used_off + 2) as *const u16;
    let mut spins = 0u64;
    loop {
        // SAFETY: used-ring index lives in our mapped queue buffer.
        if unsafe { used_idx.read_volatile() } == b.seq {
            break;
        }
        spins += 1;
        if spins > 200_000_000 {
            print(" virtio-blk: TIMEOUT\n");
            return false;
        }
    }

    // SAFETY: completion is signalled; status (and data, for a read) are valid.
    let st = unsafe { (b.status_va as *const u8).read_volatile() };
    if st != 0 {
        print(" virtio-blk: Status ");
        print_u64(u64::from(st));
        print(" (Fehler)\n");
        return false;
    }
    if !write {
        // SAFETY: the device wrote 512 bytes into the data buffer.
        unsafe {
            for i in 0..512usize {
                *buf.add(i) = ((b.data_va + i as u64) as *const u8).read_volatile();
            }
        }
    }
    true
}

// --- XernelFS: a minimal on-disk filesystem on top of the block layer ---
//
// Layout (512-byte sectors, 1 MiB disk = 2048 sectors):
//   sector 0           reserved (boot/magic — the FS never touches it)
//   sector 1           superblock: magic | version | total_sectors | next_free
//   sector 2           directory: 16 entries × 32 bytes
//   sectors 3..        data region (files stored contiguously)
//
// A directory entry: name[24] (NUL-padded) | size:u32 | start_sector:u32.
// Flat namespace, bump allocation, no delete-reclaim — deliberately tiny. It is
// pure Ring-3 code over `blk_rw`; the kernel knows nothing about files.
const SECTOR: usize = 512;
/// One 4 KiB page — the width of a shared-memory frame.
const PAGE_BYTES: usize = 4096;
const FS_MAGIC: &[u8; 8] = b"XERNFS01";
const SB_SECTOR: u64 = 1;
const DIR_SECTOR: u64 = 2;
const DATA_START: u64 = 3;
const TOTAL_SECTORS: u64 = 2048;
const DIR_ENTRIES: usize = 16;
const ENT_SIZE: usize = 32;
const NAME_LEN: usize = 24;

fn rd_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn wr_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Write a fresh filesystem: superblock + empty directory. Returns false on I/O
/// error.
fn fs_format(b: &mut Blk) -> bool {
    let mut sb = [0u8; SECTOR];
    sb[..8].copy_from_slice(FS_MAGIC);
    wr_u32(&mut sb, 8, 1); // version
    wr_u32(&mut sb, 12, TOTAL_SECTORS as u32);
    wr_u32(&mut sb, 16, DATA_START as u32); // next_free
    let mut dir = [0u8; SECTOR];
    blk_rw(b, SB_SECTOR, true, sb.as_mut_ptr()) && blk_rw(b, DIR_SECTOR, true, dir.as_mut_ptr())
}

/// Create a file `name` with contents `data`. Bump-allocates contiguous data
/// sectors. Returns false if the directory or disk is full, or on I/O error.
fn fs_create(b: &mut Blk, name: &[u8], data: &[u8]) -> bool {
    let mut sb = [0u8; SECTOR];
    if !blk_rw(b, SB_SECTOR, false, sb.as_mut_ptr()) || &sb[..8] != FS_MAGIC {
        return false;
    }
    let mut next_free = u64::from(rd_u32(&sb, 16));

    let mut dir = [0u8; SECTOR];
    if !blk_rw(b, DIR_SECTOR, false, dir.as_mut_ptr()) {
        return false;
    }
    let Some(slot) = (0..DIR_ENTRIES).find(|&i| dir[i * ENT_SIZE] == 0) else {
        return false; // directory full
    };

    let nsec = data.len().div_ceil(SECTOR) as u64;
    if next_free + nsec > TOTAL_SECTORS {
        return false; // disk full
    }
    let start = next_free;

    // Write the data, zero-padding the final sector.
    let mut off = 0;
    let mut s = start;
    while off < data.len() {
        let mut secbuf = [0u8; SECTOR];
        let n = core::cmp::min(SECTOR, data.len() - off);
        secbuf[..n].copy_from_slice(&data[off..off + n]);
        if !blk_rw(b, s, true, secbuf.as_mut_ptr()) {
            return false;
        }
        off += n;
        s += 1;
    }

    // Fill the directory entry.
    let base = slot * ENT_SIZE;
    let nl = core::cmp::min(NAME_LEN, name.len());
    dir[base..base + nl].copy_from_slice(&name[..nl]);
    wr_u32(&mut dir, base + 24, data.len() as u32);
    wr_u32(&mut dir, base + 28, start as u32);
    if !blk_rw(b, DIR_SECTOR, true, dir.as_mut_ptr()) {
        return false;
    }

    // Commit the bumped free pointer.
    next_free += nsec;
    wr_u32(&mut sb, 16, next_free as u32);
    blk_rw(b, SB_SECTOR, true, sb.as_mut_ptr())
}

/// Look up `name` in a loaded directory sector. Returns (size, start_sector).
fn fs_find(dir: &[u8], name: &[u8]) -> Option<(u32, u32)> {
    (0..DIR_ENTRIES).find_map(|i| {
        let base = i * ENT_SIZE;
        if dir[base] == 0 {
            return None;
        }
        let matches = (0..NAME_LEN).all(|x| {
            let want = if x < name.len() { name[x] } else { 0 };
            dir[base + x] == want
        });
        matches.then(|| (rd_u32(dir, base + 24), rd_u32(dir, base + 28)))
    })
}

/// Read file `name` into `out`. Returns the file size (bytes copied is capped at
/// `out.len()`), or None if not found / on I/O error.
fn fs_read(b: &mut Blk, name: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut dir = [0u8; SECTOR];
    if !blk_rw(b, DIR_SECTOR, false, dir.as_mut_ptr()) {
        return None;
    }
    let (size, start) = fs_find(&dir, name)?;
    let size = size as usize;
    let mut off = 0;
    let mut s = u64::from(start);
    while off < size {
        let mut secbuf = [0u8; SECTOR];
        if !blk_rw(b, s, false, secbuf.as_mut_ptr()) {
            return None;
        }
        let n = core::cmp::min(SECTOR, size - off);
        if off + n <= out.len() {
            out[off..off + n].copy_from_slice(&secbuf[..n]);
        }
        off += n;
        s += 1;
    }
    Some(size)
}

/// Print every file in the directory with its size.
fn fs_list(b: &mut Blk) {
    let mut dir = [0u8; SECTOR];
    if !blk_rw(b, DIR_SECTOR, false, dir.as_mut_ptr()) {
        print(" fs: list FEHLER\n");
        return;
    }
    print(" Dateien:\n");
    for i in 0..DIR_ENTRIES {
        let base = i * ENT_SIZE;
        if dir[base] == 0 {
            continue;
        }
        print("   ");
        for &c in dir[base..base + NAME_LEN].iter() {
            if c == 0 {
                break;
            }
            write(&[c]);
        }
        print("  (");
        print_u64(u64::from(rd_u32(&dir, base + 24)));
        print(" B)\n");
    }
}

/// Prepare the disk the file-service will serve: format it and create a couple
/// of files, then print the catalogue. Returns false on any I/O error.
fn fs_setup(b: &mut Blk) -> bool {
    print(" XernelFS: formatiere und befuelle Disk\n");
    if !fs_format(b) {
        print("   format FEHLER\n");
        return false;
    }
    if !(fs_create(b, b"hallo.txt", b"Hallo von XernelFS!")
        && fs_create(b, b"readme", b"Xernel filesystem v1 - flach, 16 Dateien."))
    {
        print("   create FEHLER\n");
        return false;
    }
    fs_list(b);
    true
}

/// Answer one file-service request: do the real disk I/O the client cannot do
/// itself (it holds no device authority) and return a single `u64` result.
fn serve_one(b: &mut Blk, op: u64, arg: u64) -> u64 {
    let mut dir = [0u8; SECTOR];
    if !blk_rw(b, DIR_SECTOR, false, dir.as_mut_ptr()) {
        return u64::MAX;
    }
    match op {
        // Number of files = non-empty directory entries.
        OP_NFILES => (0..DIR_ENTRIES).filter(|&i| dir[i * ENT_SIZE] != 0).count() as u64,
        // Size of file `arg`.
        OP_FSIZE => {
            let i = arg as usize;
            if i >= DIR_ENTRIES || dir[i * ENT_SIZE] == 0 {
                u64::MAX
            } else {
                u64::from(rd_u32(&dir, i * ENT_SIZE + 24))
            }
        }
        // One byte of file `arg>>8`'s name at position `arg & 0xFF`.
        OP_NAMECH => {
            let i = (arg >> 8) as usize;
            let pos = (arg & 0xFF) as usize;
            if i >= DIR_ENTRIES || pos >= NAME_LEN || dir[i * ENT_SIZE] == 0 {
                0
            } else {
                u64::from(dir[i * ENT_SIZE + pos])
            }
        }
        // One byte of file `arg>>16`'s contents at offset `arg & 0xFFFF`. Reads
        // the file through the existing read path, keyed by the entry's name.
        OP_DATACH => {
            let i = (arg >> 16) as usize;
            let off = (arg & 0xFFFF) as usize;
            if i >= DIR_ENTRIES || dir[i * ENT_SIZE] == 0 {
                return 0;
            }
            let mut name = [0u8; NAME_LEN];
            name.copy_from_slice(&dir[i * ENT_SIZE..i * ENT_SIZE + NAME_LEN]);
            let mut buf = [0u8; SECTOR];
            match fs_read(b, &name, &mut buf) {
                Some(size) if off < size && off < buf.len() => u64::from(buf[off]),
                _ => 0,
            }
        }
        _ => u64::MAX,
    }
}

/// Read file at directory index `i` into `out`, returning its size (bytes copied
/// capped at `out.len()`), or `None` if the slot is empty / on I/O error. Keyed
/// by the entry's name, reusing the normal read path.
fn read_by_index(b: &mut Blk, i: usize, out: &mut [u8]) -> Option<usize> {
    let mut dir = [0u8; SECTOR];
    if !blk_rw(b, DIR_SECTOR, false, dir.as_mut_ptr()) || i >= DIR_ENTRIES || dir[i * ENT_SIZE] == 0 {
        return None;
    }
    let mut name = [0u8; NAME_LEN];
    name.copy_from_slice(&dir[i * ENT_SIZE..i * ENT_SIZE + NAME_LEN]);
    fs_read(b, &name, out)
}

#[derive(Copy, Clone)]
struct TcpState {
    dmac: [u8; 6],
    dip: [u8; 4],
    sport: u16,
    dport: u16,
    our_seq: u32,
    their_ack: u32,
    active: bool,
}

impl TcpState {
    fn new() -> Self {
        Self {
            dmac: [0; 6],
            dip: [0; 4],
            sport: 0,
            dport: 0,
            our_seq: 0,
            their_ack: 0,
            active: false,
        }
    }
}

/// The combined service loop: receives requests on the request endpoint,
/// dispatches to the filesystem or network stack, and replies. This is
/// the consolidated driver/service host for Xernel.
fn combined_service(blk: &mut Blk, net: &mut Net) {
    // One TCP state per socket; each uses its own local port so incoming
    // segments can be demultiplexed by destination port.
    let mut socks = [TcpState::new(); SOCK_MAX];
    for (i, s) in socks.iter_mut().enumerate() {
        s.sport = (49152 + i) as u16;
    }
    // Ready-set bookkeeping: `pending[i]` is set once a data frame for socket
    // `i` arrived and was buffered into its shared frame but not yet handed
    // out; `pending_len[i]` is how many bytes are waiting there.
    let mut pending = [false; SOCK_MAX];
    let mut pending_len = [0u32; SOCK_MAX];

    // Initialize network: DHCP + ARP gateway.
    print(" Service-Host: Initialisiere Netzwerk (DHCP)...\n");
    if let Some(ip) = net_dhcp(net) {
        print(" Service-Host: IP erhalten: ");
        print_ip(&ip);
        print("\n");
    } else {
        print(" Service-Host: DHCP fehlgeschlagen (nutze Default 10.0.2.15)\n");
    }

    print(" Service-Host: Aufloesen Gateway-MAC...\n");
    let mut gmac = [0u8; 6];
    if let Some(mac) = net_resolve(net, GW_IP) {
        gmac = mac;
        print(" Service-Host: Gateway bei ");
        print_mac(&gmac);
        print("\n");
    } else {
        print(" Service-Host: ARP-Gateway FEHLER\n");
    }

    // Allocate one shared page per socket; keep the Frame caps in slots 6..9.
    let mut shm_va = [0u64; SOCK_MAX];
    let mut have_shm = [false; SOCK_MAX];
    for i in 0..SOCK_MAX {
        have_shm[i] = frame_alloc(1, SHM_FRAME_SLOT + i as u64, &mut shm_va[i]) == 0;
        if have_shm[i] {
            print(" Service-Host: Socket-");
            print_u64(i as u64);
            print(" Frame bei 0x");
            print_hex(shm_va[i], 8);
            print(" (Cap in Slot ");
            print_u64(SHM_FRAME_SLOT + i as u64);
            print(")\n");
        }
    }
    print(" Service-Host: bereit, warte auf Anfragen\n");
    loop {
        let mut req = 0u64;
        if ipc_recv(EP_SLOT, &mut req, NO_CAP) != 0 {
            print(" Service-Host: recv FEHLER\n");
            return;
        }
        let op = req >> 56;
        let arg = req & ((1u64 << 56) - 1);
        if op == OP_BYE {
            print(" Service-Host: Abschied — beende\n");
            return;
        }

        match op {
            OP_READFILE => {
                // Bulk file data is handed out through socket 0's shared frame
                // (slot 6) — the same bulk-data page mechanism.
                let (size, grant) = if have_shm[0] {
                    let page =
                        unsafe { core::slice::from_raw_parts_mut(shm_va[0] as *mut u8, PAGE_BYTES) };
                    match read_by_index(blk, arg as usize, page) {
                        Some(n) => (n as u64, SHM_FRAME_SLOT),
                        None => (u64::MAX, NO_CAP),
                    }
                } else {
                    (u64::MAX, NO_CAP)
                };
                ipc_send(REPLY_EP_SLOT, size, grant);
            }
            OP_NET_CONNECT => {
                // arg = sock | ip[31..0] | port[47..32]
                let sock = ((arg >> SOCK_SHIFT) & SOCK_MASK) as usize;
                if sock >= SOCK_MAX {
                    ipc_send(REPLY_EP_SLOT, u64::MAX, NO_CAP);
                    continue;
                }
                let a = arg & ARG_MASK;
                let dip = (a as u32).to_be_bytes();
                let dport = (a >> 32) as u16;
                print(" Service-Host: Socket ");
                print_u64(sock as u64);
                print(" Connect an ");
                print_ip(&dip);
                print(":");
                print_u64(u64::from(dport));
                print("\n");

                let tcp = &mut socks[sock];
                tcp.dip = dip;
                tcp.dport = dport;
                tcp.dmac = gmac;
                tcp.active = net_connect(net, tcp);
                ipc_send(REPLY_EP_SLOT, if tcp.active { 0 } else { u64::MAX }, NO_CAP);
            }
            OP_NET_SEND => {
                // arg = sock | len
                let sock = ((arg >> SOCK_SHIFT) & SOCK_MASK) as usize;
                let len = (arg & ARG_MASK) as usize;
                let mut res = u64::MAX;
                if sock < SOCK_MAX && socks[sock].active && have_shm[sock] && len <= PAGE_BYTES {
                    let tcp = &mut socks[sock];
                    let data =
                        unsafe { core::slice::from_raw_parts(shm_va[sock] as *const u8, len) };
                    if net_tcp_send(
                        net,
                        tcp.dmac,
                        tcp.dip,
                        tcp.sport,
                        tcp.dport,
                        tcp.our_seq,
                        tcp.their_ack,
                        TCP_PSH | TCP_ACK,
                        data,
                    ) {
                        tcp.our_seq += len as u32;
                        res = len as u64;
                    }
                }
                ipc_send(REPLY_EP_SLOT, res, NO_CAP);
            }
            OP_NET_RECV => {
                // arg = sock | max. Drains any frame the ready-set already
                // buffered for this socket; otherwise polls the NIC, buffering
                // (not dropping) frames that belong to other sockets.
                let sock = ((arg >> SOCK_SHIFT) & SOCK_MASK) as usize;
                let max = (arg & ARG_MASK) as usize;
                let mut res = u64::MAX;
                if sock < SOCK_MAX && socks[sock].active && have_shm[sock] {
                    let mut got = 0u64;
                    if pending[sock] {
                        got = pending_len[sock].min(max as u32) as u64;
                        pending[sock] = false;
                        pending_len[sock] = 0;
                    } else {
                        let my_port = socks[sock].sport;
                        for _attempt in 0..6 {
                            net_rx_arm(net);
                            let mut e = [0u8; 256];
                            if !net_rx_wait(net, &mut e) {
                                break;
                            }
                            // TCP dest port (offset 34+2) demuxes which socket
                            // this segment belongs to.
                            let f_dport = (usize::from(e[36]) << 8) | usize::from(e[37]);
                            if f_dport != usize::from(my_port) {
                                net_buffer_frame(
                                    net,
                                    &e,
                                    &mut socks,
                                    &shm_va,
                                    &mut pending,
                                    &mut pending_len,
                                );
                                continue;
                            }
                            if net_buffer_frame(
                                net,
                                &e,
                                &mut socks,
                                &shm_va,
                                &mut pending,
                                &mut pending_len,
                            ) == Some(sock)
                            {
                                got = pending_len[sock].min(max as u32) as u64;
                                pending[sock] = false;
                                pending_len[sock] = 0;
                                break;
                            }
                        }
                    }
                    res = got;
                }
                ipc_send(REPLY_EP_SLOT, res, NO_CAP);
            }
            OP_NET_CLOSE => {
                // arg = sock
                let sock = ((arg >> SOCK_SHIFT) & SOCK_MASK) as usize;
                if sock < SOCK_MAX && socks[sock].active {
                    let tcp = &socks[sock];
                    net_tcp_send(
                        net,
                        tcp.dmac,
                        tcp.dip,
                        tcp.sport,
                        tcp.dport,
                        tcp.our_seq,
                        tcp.their_ack,
                        TCP_FIN | TCP_ACK,
                        &[],
                    );
                    socks[sock].active = false;
                }
                ipc_send(REPLY_EP_SLOT, 0, NO_CAP);
            }
            OP_NET_GET_FRAME => {
                // arg = sock -> grant that socket's shared frame.
                let sock = ((arg >> SOCK_SHIFT) & SOCK_MASK) as usize;
                let (size, grant) = if sock < SOCK_MAX && have_shm[sock] {
                    (PAGE_BYTES as u64, SHM_FRAME_SLOT + sock as u64)
                } else {
                    (u64::MAX, NO_CAP)
                };
                ipc_send(REPLY_EP_SLOT, size, grant);
            }
            OP_NET_GET_READY => {
                // arg = (unused) -> bitmask of sockets whose shared frame holds
                // buffered data. Blocks in the NIC until at least one tracked
                // socket has data, buffering each frame per socket. Each buffer
                // already raised the socket's ready bit on the shared
                // notification, so a WAIT returns the same ready-set.
                let mut mask = 0u64;
                for (i, p) in pending.iter().enumerate() {
                    if *p {
                        mask |= 1u64 << i;
                    }
                }
                for _attempt in 0..6 {
                    if mask != 0 {
                        break;
                    }
                    net_rx_arm(net);
                    let mut e = [0u8; 256];
                    if !net_rx_wait(net, &mut e) {
                        break;
                    }
                    if let Some(sock) =
                        net_buffer_frame(net, &e, &mut socks, &shm_va, &mut pending, &mut pending_len)
                    {
                        mask |= 1u64 << sock;
                    }
                }
                ipc_send(REPLY_EP_SLOT, mask, NO_CAP);
            }
            _ => {
                let reply = serve_one(blk, op, arg);
                ipc_send(REPLY_EP_SLOT, reply, NO_CAP);
            }
        }
    }
}

/// Ready-set helper: classify one received Ethernet frame. If it carries data
/// for a tracked active socket, ACK it, buffer the payload into that socket's
/// shared frame, and raise the socket's ready bit on the shared notification —
/// so a `WAIT` on the notification wakes with exactly the set of readable
/// sockets. Returns the socket that got data, or `None` if the frame was not
/// socket data. Frames are buffered, never dropped.
fn net_buffer_frame(
    net: &mut Net,
    e: &[u8],
    socks: &mut [TcpState],
    shm_va: &[u64],
    pending: &mut [bool],
    pending_len: &mut [u32],
) -> Option<usize> {
    let f_dport = (usize::from(e[36]) << 8) | usize::from(e[37]);
    if !(49152..49152 + SOCK_MAX).contains(&f_dport) {
        return None;
    }
    let sock = f_dport - 49152;
    if shm_va[sock] == 0 || !socks[sock].active {
        return None;
    }
    let ip_total = (usize::from(e[16]) << 8) | usize::from(e[17]);
    let plen = ip_total.saturating_sub(40); // 20 IP + 20 TCP
    if plen == 0 {
        return None;
    }
    let seg_seq = u32::from_be_bytes([e[38], e[39], e[40], e[41]]);
    let tcp = &mut socks[sock];
    tcp.their_ack = seg_seq + plen as u32;
    let n = plen.min(PAGE_BYTES).min(e.len() - 54);
    let dest = unsafe { core::slice::from_raw_parts_mut(shm_va[sock] as *mut u8, PAGE_BYTES) };
    dest[..n].copy_from_slice(&e[54..54 + n]);
    net_tcp_send(
        net,
        tcp.dmac,
        tcp.dip,
        tcp.sport,
        tcp.dport,
        tcp.our_seq,
        tcp.their_ack,
        TCP_ACK,
        &[],
    );
    pending[sock] = true;
    pending_len[sock] = n as u32;
    notify(NOTIF_SLOT, 1u64 << (NET_SOCK_BIT + sock as u64));
    Some(sock)
}

// --- virtio-net: a user-space NIC driver, with ARP + IPv4/ICMP (ping) ---
//
// Same legacy virtio register block as virtio-blk, but two virtqueues: queue 0
// is the receiveq (device writes incoming frames), queue 1 the transmitq. With
// no features negotiated, each buffer is prefixed by a 10-byte virtio_net_hdr.
// On top of the raw frames we speak just enough Ethernet/ARP/IPv4/ICMP to
// resolve the gateway's MAC and ping it — real networking, all in Ring 3.

const VNET_RX: u16 = 0; // receiveq index
const VNET_TX: u16 = 1; // transmitq index
const VNET_HDR_LEN: u64 = 10; // legacy virtio_net_hdr, no MRG_RXBUF
const NET_BUF: u64 = 2048; // per-direction packet buffer

const OUR_IP: [u8; 4] = [10, 0, 2, 15]; // our address on the SLIRP network
const GW_IP: [u8; 4] = [10, 0, 2, 2]; // the SLIRP gateway
const ECHO_IP: [u8; 4] = [10, 0, 2, 100]; // SLIRP guestfwd -> a `cat` TCP echo

// TCP control-bit flags.
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

/// A brought-up virtio-net device. `rx_posted`/`tx_posted` are the running
/// counts of buffers handed to each queue; an exchange arms a receive buffer,
/// transmits, then waits for the used ring to catch up to the count.
struct Net {
    io: u16,
    mac: [u8; 6],
    rx_ring: u64,
    rx_used_off: u64,
    rx_avail: u64,
    rx_buf_va: u64,
    rx_buf_phys: u64,
    rx_posted: u16,
    tx_ring: u64,
    tx_used_off: u64,
    tx_avail: u64,
    tx_buf_va: u64,
    tx_buf_phys: u64,
    tx_posted: u16,
}

/// Lay out one legacy virtqueue `idx` in a fresh DMA buffer and tell the device
/// its page frame. Returns (ring_va, used_off, avail_va).
fn vq_setup(io: u16, idx: u16) -> Option<(u64, u64, u64)> {
    port_out(io + VIO_QUEUE_SELECT, 2, u32::from(idx));
    let n = u64::from(port_in(io + VIO_QUEUE_SIZE, 2));
    if n == 0 {
        return None;
    }
    let desc_sz = 16 * n;
    let used_off = align_up(desc_sz + 6 + 2 * n, QALIGN);
    let total = used_off + 6 + 8 * n;
    let (q_va, q_phys) = dma_alloc(total);
    if q_va == u64::MAX {
        return None;
    }
    port_out(io + VIO_QUEUE_PFN, 4, (q_phys >> 12) as u32);
    Some((q_va, used_off, q_va + desc_sz))
}

/// Bring up virtio-net device `dev`: status handshake, read the MAC, lay out the
/// receive and transmit queues, go live. Receive buffers are armed per exchange
/// (see `net_rx_arm`). Returns a handle, or `None` on failure.
fn net_init(dev: u64) -> Option<Net> {
    let bar0 = pci_read(0, dev, 0, 0x10);
    if (bar0 & 1) != 1 {
        print(" virtio-net: BAR0 ist kein I/O-Port\n");
        return None;
    }
    let io = (bar0 & 0xFFFC) as u16;

    port_out(io + VIO_STATUS, 1, 0);
    port_out(io + VIO_STATUS, 1, ST_ACK);
    port_out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER);

    // Accept no optional features -> plain 10-byte header, no offloads.
    let _ = port_in(io + VIO_DEVICE_FEATURES, 4);
    port_out(io + VIO_GUEST_FEATURES, 4, 0);

    // Device config begins at VIO_CONFIG; the first 6 bytes are the MAC.
    let mut mac = [0u8; 6];
    for (i, b) in mac.iter_mut().enumerate() {
        *b = port_in(io + VIO_CONFIG + i as u16, 1) as u8;
    }

    let (rx_ring, rx_used_off, rx_avail) = vq_setup(io, VNET_RX)?;
    let (rx_buf_va, rx_buf_phys) = dma_alloc(NET_BUF);
    if rx_buf_va == u64::MAX {
        return None;
    }
    let (tx_ring, tx_used_off, tx_avail) = vq_setup(io, VNET_TX)?;
    let (tx_buf_va, tx_buf_phys) = dma_alloc(NET_BUF);
    if tx_buf_va == u64::MAX {
        return None;
    }

    port_out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER | ST_DRIVER_OK);

    print(" virtio-net @ I/O 0x");
    print_hex(u64::from(io), 4);
    print(", MAC ");
    print_mac(&mac);
    print("\n");
    Some(Net {
        io,
        mac,
        rx_ring,
        rx_used_off,
        rx_avail,
        rx_buf_va,
        rx_buf_phys,
        rx_posted: 0,
        tx_ring,
        tx_used_off,
        tx_avail,
        tx_buf_va,
        tx_buf_phys,
        tx_posted: 0,
    })
}

/// Write one byte to a DMA buffer.
///
/// # Safety
/// `va` must be a mapped, writable DMA address.
unsafe fn wr_u8(va: u64, v: u8) {
    (va as *mut u8).write_volatile(v);
}

/// Print a 6-byte MAC address as `xx:xx:xx:xx:xx:xx`.
fn print_mac(mac: &[u8; 6]) {
    for (i, b) in mac.iter().enumerate() {
        if i > 0 {
            print(":");
        }
        print_hex(u64::from(*b), 2);
    }
}

/// The Internet checksum (RFC 1071) over `buf`: ones-complement sum of 16-bit
/// words. Used for both the IPv4 header and the ICMP message.
fn inet_checksum(buf: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < buf.len() {
        sum += u32::from(u16::from_be_bytes([buf[i], buf[i + 1]]));
        i += 2;
    }
    if i < buf.len() {
        sum += u32::from(buf[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Print an IPv4 address as dotted decimal.
fn print_ip(ip: &[u8; 4]) {
    for (i, b) in ip.iter().enumerate() {
        if i > 0 {
            print(".");
        }
        print_u64(u64::from(*b));
    }
}

/// Arm one receive buffer so the device can deliver the next frame.
fn net_rx_arm(n: &mut Net) {
    n.rx_posted += 1;
    // SAFETY: ring/avail are inside our mapped DMA queue buffer.
    unsafe {
        write_desc(n.rx_ring, 0, n.rx_buf_phys, NET_BUF as u32, DESC_WRITE, 0);
        ((n.rx_avail + 4 + 2 * u64::from(n.rx_posted - 1)) as *mut u16).write_volatile(0);
        ((n.rx_avail + 2) as *mut u16).write_volatile(n.rx_posted);
    }
    port_out(n.io + VIO_QUEUE_NOTIFY, 2, u32::from(VNET_RX));
}

/// Wait for the armed receive buffer to be filled, then copy the Ethernet frame
/// (past the virtio-net header) into `out`. Returns false on timeout.
fn net_rx_wait(n: &Net, out: &mut [u8]) -> bool {
    let used = (n.rx_ring + n.rx_used_off + 2) as *const u16;
    let mut spins = 0u64;
    while unsafe { used.read_volatile() } != n.rx_posted {
        spins += 1;
        if spins > 800_000_000 {
            return false;
        }
    }
    for (k, b) in out.iter_mut().enumerate() {
        // SAFETY: the device wrote the frame into our mapped RX buffer.
        *b = unsafe { ((n.rx_buf_va + VNET_HDR_LEN + k as u64) as *const u8).read_volatile() };
    }
    true
}

/// Transmit one Ethernet `frame` (the virtio-net header is prepended for us) and
/// wait for the device to consume it. Returns false on timeout.
fn net_tx(n: &mut Net, frame: &[u8]) -> bool {
    n.tx_posted += 1;
    // SAFETY: every address is inside our mapped TX DMA buffer/queue.
    unsafe {
        for i in 0..VNET_HDR_LEN {
            wr_u8(n.tx_buf_va + i, 0);
        }
        for (i, b) in frame.iter().enumerate() {
            wr_u8(n.tx_buf_va + VNET_HDR_LEN + i as u64, *b);
        }
        write_desc(
            n.tx_ring,
            0,
            n.tx_buf_phys,
            (VNET_HDR_LEN + frame.len() as u64) as u32,
            0,
            0,
        );
        ((n.tx_avail + 4 + 2 * u64::from(n.tx_posted - 1)) as *mut u16).write_volatile(0);
        ((n.tx_avail + 2) as *mut u16).write_volatile(n.tx_posted);
    }
    port_out(n.io + VIO_QUEUE_NOTIFY, 2, u32::from(VNET_TX));
    let used = (n.tx_ring + n.tx_used_off + 2) as *const u16;
    let mut spins = 0u64;
    while unsafe { used.read_volatile() } != n.tx_posted {
        spins += 1;
        if spins > 200_000_000 {
            return false;
        }
    }
    true
}

/// Resolve `ip`'s hardware address via ARP. Returns the MAC, or None on timeout.
fn net_resolve(n: &mut Net, ip: [u8; 4]) -> Option<[u8; 6]> {
    let mut f = [0u8; 42];
    for i in 0..6 {
        f[i] = 0xFF; // dst = broadcast
        f[6 + i] = n.mac[i]; // src = us
    }
    f[12] = 0x08;
    f[13] = 0x06; // ethertype ARP
    // htype=1, ptype=0x0800, hlen=6, plen=4, op=1 (request)
    f[14..22].copy_from_slice(&[0x00, 0x01, 0x08, 0x00, 6, 4, 0x00, 0x01]);
    f[22..28].copy_from_slice(&n.mac); // sender HW
    f[28..32].copy_from_slice(&OUR_IP); // sender IP
    f[38..42].copy_from_slice(&ip); // target IP (target HW left zero)

    net_rx_arm(n);
    if !net_tx(n, &f) {
        print(" net: ARP-TX-Timeout\n");
        return None;
    }
    let mut r = [0u8; 42];
    if !net_rx_wait(n, &mut r) {
        print(" net: ARP keine Antwort\n");
        return None;
    }
    if r[12] != 0x08 || r[13] != 0x06 {
        return None; // not ARP
    }
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&r[22..28]); // reply's sender HW = target's MAC
    Some(mac)
}

/// Send an ICMP echo request to `dst_ip` (reachable at `dst_mac`) and wait for
/// the echo reply — a real ping, all in Ring 3. Returns true on a valid reply.
#[allow(dead_code)] // Referenz-Implementierung: der Service-Host geht heute
// ueber IPC, dieser direkte Pfad bleibt als Vorlage fuer neue Netz-Clients.
fn net_ping(n: &mut Net, dst_mac: [u8; 6], dst_ip: [u8; 4]) -> bool {
    const PAYLOAD: usize = 32;
    let icmp_len = 8 + PAYLOAD;
    let ip_len = 20 + icmp_len;
    let frame_len = 14 + ip_len;
    let mut f = [0u8; 14 + 20 + 8 + PAYLOAD];

    // Ethernet.
    for i in 0..6 {
        f[i] = dst_mac[i];
        f[6 + i] = n.mac[i];
    }
    f[12] = 0x08;
    f[13] = 0x00; // IPv4

    // IPv4 header (offset 14..34).
    f[14] = 0x45; // version 4, IHL 5
    f[16] = (ip_len >> 8) as u8;
    f[17] = ip_len as u8;
    f[18] = 0x12;
    f[19] = 0x34; // identification
    f[22] = 64; // TTL
    f[23] = 1; // protocol ICMP
    f[26..30].copy_from_slice(&OUR_IP);
    f[30..34].copy_from_slice(&dst_ip);
    let ipsum = inet_checksum(&f[14..34]);
    f[24] = (ipsum >> 8) as u8;
    f[25] = ipsum as u8;

    // ICMP echo request (offset 34..).
    f[34] = 8; // type: echo request
    f[38] = 0x00;
    f[39] = 0x01; // identifier
    f[40] = 0x00;
    f[41] = 0x01; // sequence
    for (i, b) in f[42..42 + PAYLOAD].iter_mut().enumerate() {
        *b = b'a' + (i % 26) as u8;
    }
    let icsum = inet_checksum(&f[34..34 + icmp_len]);
    f[36] = (icsum >> 8) as u8;
    f[37] = icsum as u8;

    net_rx_arm(n);
    if !net_tx(n, &f[..frame_len]) {
        print(" net: ICMP-TX-Timeout\n");
        return false;
    }
    let mut r = [0u8; 64];
    if !net_rx_wait(n, &mut r) {
        print(" net: ping keine Antwort (RX-Timeout)\n");
        return false;
    }
    // IPv4 (r[12..14]) carrying ICMP (r[23]==1) with type echo-reply (r[34]==0)?
    if r[12] == 0x08 && r[13] == 0x00 && r[23] == 1 && r[34] == 0 {
        print(" net: ping-Antwort von ");
        print_ip(&[r[26], r[27], r[28], r[29]]);
        print(" (seq 1) — IPv4 + ICMP funktionieren!\n");
        true
    } else {
        print(" net: Frame empfangen, aber keine ping-Antwort\n");
        false
    }
}

/// TCP checksum: the Internet checksum over a pseudo-header (src/dst IP, proto,
/// TCP length) followed by the TCP segment `seg`.
fn tcp_checksum(src: [u8; 4], dst: [u8; 4], seg: &[u8]) -> u16 {
    let mut buf = [0u8; 128];
    buf[0..4].copy_from_slice(&src);
    buf[4..8].copy_from_slice(&dst);
    buf[9] = 6; // protocol TCP (byte 8 stays zero)
    let len = seg.len();
    buf[10] = (len >> 8) as u8;
    buf[11] = len as u8;
    buf[12..12 + len].copy_from_slice(seg);
    inet_checksum(&buf[..12 + len])
}

/// Build and transmit one TCP segment (Ethernet/IPv4/TCP, no options) carrying
/// `data`. Returns false on a transmit timeout.
#[allow(clippy::too_many_arguments)]
fn net_tcp_send(
    n: &mut Net,
    dmac: [u8; 6],
    dip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    data: &[u8],
) -> bool {
    let tcp_len = 20 + data.len();
    let ip_len = 20 + tcp_len;
    let frame_len = 14 + ip_len;
    let mut f = [0u8; 14 + 20 + 20 + 64];

    for i in 0..6 {
        f[i] = dmac[i];
        f[6 + i] = n.mac[i];
    }
    f[12] = 0x08;
    f[13] = 0x00; // IPv4

    f[14] = 0x45;
    f[16] = (ip_len >> 8) as u8;
    f[17] = ip_len as u8;
    f[18] = 0x42; // identification
    f[22] = 64; // TTL
    f[23] = 6; // protocol TCP
    f[26..30].copy_from_slice(&OUR_IP);
    f[30..34].copy_from_slice(&dip);
    let ipsum = inet_checksum(&f[14..34]);
    f[24] = (ipsum >> 8) as u8;
    f[25] = ipsum as u8;

    // TCP header at offset 34.
    f[34] = (sport >> 8) as u8;
    f[35] = sport as u8;
    f[36] = (dport >> 8) as u8;
    f[37] = dport as u8;
    f[38..42].copy_from_slice(&seq.to_be_bytes());
    f[42..46].copy_from_slice(&ack.to_be_bytes());
    f[46] = 5 << 4; // data offset = 5 (20 bytes), no options
    f[47] = flags;
    f[48] = 0x40; // window 0x4000
    for (i, b) in data.iter().enumerate() {
        f[54 + i] = *b;
    }
    let cks = tcp_checksum(OUR_IP, dip, &f[34..34 + tcp_len]);
    f[50] = (cks >> 8) as u8;
    f[51] = cks as u8;

    net_tx(n, &f[..frame_len])
}

/// Perform a TCP three-way handshake for `tcp` (dmac/dip/dport/sport already
/// set): SYN -> SYN/ACK -> ACK. On success `active` is set by the caller.
/// Returns true if the connection is established.
///
/// Frames NOT destined for this socket (e.g. a leftover FIN/ACK from a previous
/// connection) are skipped, so a fresh connect is not confused by stale traffic.
fn net_connect(n: &mut Net, tcp: &mut TcpState) -> bool {
    tcp.our_seq = 0x1000 + u32::from(tcp.sport);
    tcp.their_ack = 0;

    net_rx_arm(n);
    if !net_tcp_send(
        n,
        tcp.dmac,
        tcp.dip,
        tcp.sport,
        tcp.dport,
        tcp.our_seq,
        0,
        TCP_SYN,
        &[],
    ) {
        print(" Service-Host: SYN TX-Fehler\n");
        return false;
    }
    print(" Service-Host: SYN gesendet, warte auf SYN/ACK...\n");
    for _attempt in 0..4 {
        let mut r = [0u8; 128];
        if !net_rx_wait(n, &mut r) {
            print(" Service-Host: SYN/ACK RX-Timeout\n");
            return false;
        }
        // TCP dest port (offset 34+2): skip segments for other sockets.
        let f_dport = (usize::from(r[36]) << 8) | usize::from(r[37]);
        if f_dport != usize::from(tcp.sport) {
            net_rx_arm(n);
            continue;
        }
        print(" Service-Host: Paket empfangen, pruefe SYN/ACK...\n");
        if r[12] == 0x08
            && r[13] == 0x00
            && r[23] == 6
            && (r[47] & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK)
        {
            let their_isn = u32::from_be_bytes([r[38], r[39], r[40], r[41]]);
            tcp.our_seq += 1;
            tcp.their_ack = their_isn + 1;
            if net_tcp_send(
                n,
                tcp.dmac,
                tcp.dip,
                tcp.sport,
                tcp.dport,
                tcp.our_seq,
                tcp.their_ack,
                TCP_ACK,
                &[],
            ) {
                print(" Service-Host: ACK gesendet, Verbindung AKTIV\n");
                return true;
            }
        } else {
            print(" Service-Host: Kein SYN/ACK (Flags 0x");
            print_hex(u64::from(r[47]), 2);
            print(")\n");
            return false;
        }
    }
    false
}

/// Open a TCP connection to `dip` (reachable at `dmac`), send a line, and verify
/// the echo server sends it back — a real three-way handshake, data stream and
/// close, all in Ring 3. Returns true if the echo matched.
#[allow(dead_code)] // Referenz-Implementierung: der Service-Host geht heute
// ueber IPC, dieser direkte Pfad bleibt als Vorlage fuer neue Netz-Clients.
fn net_tcp_echo(n: &mut Net, dmac: [u8; 6], dip: [u8; 4]) -> bool {
    let (sport, dport) = (49152u16, 9u16);
    let isn = 0x0000_1000u32;

    // 1. SYN.
    net_rx_arm(n);
    if !net_tcp_send(n, dmac, dip, sport, dport, isn, 0, TCP_SYN, &[]) {
        return false;
    }
    let mut r = [0u8; 128];
    if !net_rx_wait(n, &mut r) {
        print(" net: TCP keine SYN/ACK\n");
        return false;
    }
    if !(r[12] == 0x08 && r[13] == 0x00 && r[23] == 6 && (r[47] & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK))
    {
        print(" net: TCP-Handshake fehlgeschlagen\n");
        return false;
    }
    let their_isn = u32::from_be_bytes([r[38], r[39], r[40], r[41]]);
    let our_seq = isn + 1;
    let our_ack = their_isn + 1;

    // 2. ACK to finish the handshake.
    if !net_tcp_send(n, dmac, dip, sport, dport, our_seq, our_ack, TCP_ACK, &[]) {
        return false;
    }

    // 3. Send a line, armed to receive the echo.
    let payload = b"HELLO XERNEL TCP\n";
    net_rx_arm(n);
    if !net_tcp_send(n, dmac, dip, sport, dport, our_seq, our_ack, TCP_PSH | TCP_ACK, payload) {
        return false;
    }
    let our_seq2 = our_seq + payload.len() as u32;

    // 4. Receive segments until one carries our echoed bytes (the server may ACK
    //    first and send the data in a later segment).
    let mut ok = false;
    let mut their_end = our_ack;
    for attempt in 0..4 {
        let mut e = [0u8; 256];
        if !net_rx_wait(n, &mut e) {
            break;
        }
        let ip_total = (usize::from(e[16]) << 8) | usize::from(e[17]);
        let plen = ip_total.saturating_sub(40); // 20 IP + 20 TCP
        let seg_seq = u32::from_be_bytes([e[38], e[39], e[40], e[41]]);
        if plen > 0 {
            their_end = seg_seq + plen as u32;
            let want = payload.len().min(plen);
            if e[54..54 + want] == payload[..want] {
                ok = true;
            }
            break;
        }
        if attempt < 3 {
            net_rx_arm(n);
        }
    }

    // 5. Close from our side (best effort, no wait).
    net_tcp_send(n, dmac, dip, sport, dport, our_seq2, their_end, TCP_FIN | TCP_ACK, &[]);

    if ok {
        print(" net: TCP-Echo bestätigt — Handshake + Datenstrom funktionieren!\n");
    } else {
        print(" net: TCP verbunden, aber Echo kam nicht an\n");
    }
    ok
}

/// Obtain an IP address via DHCP: broadcast a DISCOVER, read the OFFER, return
/// the offered address. Proof that UDP works — and the way a real machine boots
/// onto a network. SLIRP answers DHCP entirely offline.
fn net_dhcp(n: &mut Net) -> Option<[u8; 4]> {
    let mut f = [0u8; 290];
    // Ethernet: broadcast.
    for i in 0..6 {
        f[i] = 0xFF;
        f[6 + i] = n.mac[i];
    }
    f[12] = 0x08;
    f[13] = 0x00; // IPv4

    // IPv4 (offset 14): UDP, src 0.0.0.0, dst 255.255.255.255.
    let ip_len = 20 + 8 + 244;
    f[14] = 0x45;
    f[16] = (ip_len >> 8) as u8;
    f[17] = ip_len as u8;
    f[18] = 0x39;
    f[19] = 0x03; // identification
    f[22] = 64; // TTL
    f[23] = 17; // protocol UDP
    f[30] = 0xFF;
    f[31] = 0xFF;
    f[32] = 0xFF;
    f[33] = 0xFF; // dst 255.255.255.255 (src stays 0.0.0.0)
    let ipsum = inet_checksum(&f[14..34]);
    f[24] = (ipsum >> 8) as u8;
    f[25] = ipsum as u8;

    // UDP (offset 34): src 68, dst 67, len, checksum 0 (optional for IPv4).
    f[35] = 68;
    f[37] = 67;
    let udp_len = 8 + 244;
    f[38] = (udp_len >> 8) as u8;
    f[39] = udp_len as u8;

    // DHCP/BOOTP (offset 42).
    let b = 42;
    f[b] = 1; // op = BOOTREQUEST
    f[b + 1] = 1; // htype = Ethernet
    f[b + 2] = 6; // hlen
    f[b + 4..b + 8].copy_from_slice(&[0x39, 0x03, 0xF3, 0x26]); // xid
    f[b + 10] = 0x80; // flags: broadcast (so the reply reaches us without an IP)
    f[b + 28..b + 34].copy_from_slice(&n.mac); // chaddr
    f[b + 236..b + 240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]); // magic cookie
    // options: 53 (DHCP message type) = 1 (DISCOVER), 255 (end).
    f[b + 240..b + 244].copy_from_slice(&[53, 1, 1, 255]);
    let frame_len = 14 + ip_len;

    net_rx_arm(n);
    if !net_tx(n, &f[..frame_len]) {
        print(" net: DHCP-TX-Timeout\n");
        return None;
    }
    let mut r = [0u8; 128];
    if !net_rx_wait(n, &mut r) {
        print(" net: DHCP keine Antwort\n");
        return None;
    }
    // IPv4/UDP from the DHCP server (src port 67), BOOTP reply (op = 2)?
    if r[12] == 0x08 && r[13] == 0x00 && r[23] == 17 && r[35] == 67 && r[42] == 2 {
        Some([r[58], r[59], r[60], r[61]]) // yiaddr (offered address)
    } else {
        None
    }
}

/// Networking demo: get an IP via DHCP (UDP), resolve the gateway's MAC via ARP,
/// then ping it. Proof that a user-space driver speaks Ethernet, ARP, IPv4, UDP
/// and ICMP with the outside.
#[allow(dead_code)] // Referenz-Implementierung: der Service-Host geht heute
// ueber IPC, dieser direkte Pfad bleibt als Vorlage fuer neue Netz-Clients.
fn net_demo(n: &mut Net) {
    match net_dhcp(n) {
        Some(ip) => {
            print(" net: DHCP-Offer -> IP ");
            print_ip(&ip);
            print("\n");
        }
        None => print(" net: DHCP fehlgeschlagen\n"),
    }
    match net_resolve(n, GW_IP) {
        Some(mac) => {
            print(" net: Gateway 10.0.2.2 -> MAC ");
            print_mac(&mac);
            print("\n");
            net_ping(n, mac, GW_IP);
            // SLIRP serves all its addresses behind the gateway's MAC, so we can
            // reach the guestfwd echo server (10.0.2.100) via the same MAC.
            net_tcp_echo(n, mac, ECHO_IP);
        }
        None => print(" net: ARP fehlgeschlagen\n"),
    }
}

/// Write one virtqueue descriptor at index `i` of the table starting at `base`.
///
/// # Safety
/// `base` must point at a mapped descriptor table with room for index `i`.
unsafe fn write_desc(base: u64, i: u64, addr: u64, len: u32, flags: u16, next: u16) {
    let d = base + i * 16;
    (d as *mut u64).write_volatile(addr);
    ((d + 8) as *mut u32).write_volatile(len);
    ((d + 12) as *mut u16).write_volatile(flags);
    ((d + 14) as *mut u16).write_volatile(next);
}

/// Allocate a DMA buffer; returns (user_vaddr, phys_addr) or (u64::MAX, 0).
fn dma_alloc(len: u64) -> (u64, u64) {
    let mut out = [0u64; 2];
    if syscall3(SYS_DMA_ALLOC, len, out.as_mut_ptr() as u64, 0) == u64::MAX {
        return (u64::MAX, 0);
    }
    (out[0], out[1])
}

/// Allocate a DMA buffer, write a pattern and read it back — proof that a
/// user-space driver has physically-contiguous memory it can hand to a device.
fn dma_demo() {
    let (va, phys) = dma_alloc(4096);
    if va == u64::MAX {
        print(" DMA: alloc FEHLER\n");
        return;
    }
    print(" DMA: 4 KiB @ user 0x");
    print_hex(va, 8);
    print(" phys 0x");
    print_hex(phys, 8);
    let p = va as *mut u64;
    let mut ok = true;
    // SAFETY: the kernel mapped [va, va+4096) as user read/write memory.
    unsafe {
        for i in 0..512u64 {
            p.add(i as usize).write_volatile(0xDEAD_0000 + i);
        }
        for i in 0..512u64 {
            if p.add(i as usize).read_volatile() != 0xDEAD_0000 + i {
                ok = false;
                break;
            }
        }
    }
    print(if ok { "  ok\n" } else { "  VERIFY FEHLER\n" });
}

/// Map the first memory BAR of `dev` into our address space and read a register
/// — proof that a user-space driver can reach device MMIO.
fn iomap_demo(dev: u64) {
    print(" MMIO-Map (dev ");
    print_u64(dev);
    print("):\n");
    let mut i = 0u64;
    while i < 6 {
        let bar = pci_read(0, dev, 0, (0x10 + i * 4) as u64);
        if bar == 0 || (bar & 1) == 1 {
            i += 1; // empty slot or I/O BAR (we want memory)
            continue;
        }
        let is_64 = ((bar >> 1) & 3) == 2;
        let mut base = u64::from(bar & 0xFFFF_FFF0);
        if is_64 {
            base |= u64::from(pci_read(0, dev, 0, (0x10 + (i + 1) * 4) as u64)) << 32;
        }
        if base == 0 {
            i += if is_64 { 2 } else { 1 };
            continue;
        }
        print("   BAR");
        print_u64(i);
        print(" phys 0x");
        print_hex(base, 8);
        let va = iomap(base, 0x1000);
        if va == u64::MAX {
            print("  -> iomap FEHLER\n");
            return;
        }
        print("  -> user 0x");
        print_hex(va, 8);
        // SAFETY: the kernel just mapped this page as uncached device memory.
        let val = unsafe { (va as *const u32).read_volatile() };
        print(", [0]=0x");
        print_hex(u64::from(val), 8);
        print("\n");
        return;
    }
    print("   keine Memory-BAR\n");
}

/// Human-readable name for a capability type tag (see `xabi::cap::CapType`).
fn cap_type_name(ty: u64) -> &'static str {
    match ty {
        1 => "Untyped",
        2 => "CNode",
        3 => "Frame",
        7 => "Endpoint",
        8 => "Notification",
        9 => "IrqHandler",
        10 => "IoPort",
        11 => "IoMem",
        _ => "?",
    }
}

/// Enumerate this process's own capability table and print each capability it
/// holds — the process discovering exactly the authority it was granted. No
/// global view exists: a process can only inspect its OWN CNode.
fn cap_list() {
    print(" Eigene Capabilities:\n");
    for slot in 0..8u64 {
        let mut out = [0u64; 3];
        if syscall3(SYS_CAP_IDENTIFY, slot, out.as_mut_ptr() as u64, 0) == u64::MAX {
            continue; // empty slot
        }
        let [ty, a, b] = out;
        print("   slot ");
        print_u64(slot);
        print(": ");
        print(cap_type_name(ty));
        match ty {
            10 => {
                // IoPort: a = base, b = count
                print("   base 0x");
                print_hex(a, 4);
                print(" count 0x");
                print_hex(b, 4);
            }
            11 => {
                // IoMem: a = base, b = len
                print("    base 0x");
                print_hex(a, 8);
                print(" len 0x");
                print_hex(b, 8);
            }
            1 => {
                // Untyped: a = remaining budget
                print("  budget ");
                print_u64(a);
                print(" bytes");
            }
            _ => {
                print("  0x");
                print_hex(a, 8);
                print(" 0x");
                print_hex(b, 8);
            }
        }
        print("\n");
    }
}

/// Demonstrate that hardware authority is capability-gated. The virtio-blk
/// driver above only worked because this process holds an `IoPort` capability
/// covering the PCI I/O window. A port OUTSIDE that range — here CMOS/RTC at
/// 0x70 — must be refused by the kernel, even though the call is identical.
/// Every request outside the granted authority must be refused; `false` if
/// one went through.
fn cap_demo() -> bool {
    let mut ok = true;
    print(" Capability-Check:\n");
    // IoPort: a port outside our granted window must be refused. x86: the
    // CMOS/RTC at 0x70 (the window starts at 0xc000); AArch64: the window is
    // [0, 0xffff), so its last port 0xffff lies outside.
    #[cfg(target_arch = "x86_64")]
    const OUTSIDE_PORT: u64 = 0x70;
    #[cfg(not(target_arch = "x86_64"))]
    const OUTSIDE_PORT: u64 = 0xffff;
    let r = syscall3(SYS_PORT_IN, OUTSIDE_PORT, 1, 0);
    if r == u64::MAX {
        print("   port_in(0x");
        print_hex(OUTSIDE_PORT, 4);
        print(")  -> VERWEIGERT (keine IoPort-Cap) — korrekt\n");
    } else {
        ok = false;
        print("   port_in(0x");
        print_hex(OUTSIDE_PORT, 4);
        print(")  -> 0x");
        print_hex(r, 2);
        print("  (FEHLER: haette gesperrt sein muessen)\n");
    }
    // IoMem: phys 0x100000 is outside the PCI MMIO window (x86: RAM holding
    // the kernel; AArch64: boot flash) — a driver must not be able to map
    // arbitrary physical memory.
    let m = iomap(0x10_0000, 0x1000);
    if m == u64::MAX {
        print("   iomap(0x100000)  -> VERWEIGERT (keine IoMem-Cap) — korrekt\n");
    } else {
        ok = false;
        print("   iomap(0x100000)  -> 0x");
        print_hex(m, 8);
        print("  (FEHLER: haette gesperrt sein muessen)\n");
    }
    // Untyped: a 1 MiB DMA request exceeds our whole memory budget — a driver
    // must not be able to pin unbounded physical memory.
    let mut out = [0u64; 2];
    let d = syscall3(SYS_DMA_ALLOC, 1 << 20, out.as_mut_ptr() as u64, 0);
    if d == u64::MAX {
        print("   dma(1 MiB)       -> VERWEIGERT (Untyped-Budget) — korrekt\n");
    } else {
        ok = false;
        print("   dma(1 MiB)       -> 0x");
        print_hex(out[0], 8);
        print("  (FEHLER: haette gesperrt sein muessen)\n");
    }
    ok
}

/// Signal a notification: OR `bits` into the notification in `notif_slot`.
fn notify(notif_slot: u64, bits: u64) -> u64 {
    syscall3(SYS_SIGNAL, notif_slot, bits, 0)
}

/// Block on the notification in `notif_slot` until its bits are non-zero; return
/// (and clear) them. One wait can cover many readiness sources.
fn wait_notif(notif_slot: u64) -> u64 {
    syscall3(SYS_WAIT, notif_slot, 0, 0)
}

/// Send `word` (and optionally a capability) over the endpoint in `ep_slot`.
/// Allocate `pages` shared frames, install a `Frame` cap in `cap_slot`, and
/// write the mapped virtual address to `*out_va`. Returns 0 on success.
fn frame_alloc(pages: u64, cap_slot: u64, out_va: *mut u64) -> u64 {
    syscall3(SYS_FRAME_ALLOC, pages, cap_slot, out_va as u64)
}

/// Map a delegated `Frame` cap (in `cap_slot`) and write its virtual address to
/// `*out_va`. Returns 0 on success.
fn map_frame(cap_slot: u64, out_va: *mut u64) -> u64 {
    syscall3(SYS_MAP_FRAME, cap_slot, out_va as u64, 0)
}

fn ipc_send(ep_slot: u64, word: u64, cap_slot: u64) -> u64 {
    syscall3(SYS_SEND, ep_slot, word, cap_slot)
}

/// Block until a message arrives on the endpoint in `ep_slot`; the message word
/// is written to `*out`. A granted capability lands in `dst_slot`.
fn ipc_recv(ep_slot: u64, out: *mut u64, dst_slot: u64) -> u64 {
    syscall3(SYS_RECV, ep_slot, out as u64, dst_slot)
}

/// Spawn a new process from program image `module` (0 = the init image) and
/// receive a `Process` capability for it in `cap_slot` — that handle is the ONLY
/// way to touch the child afterwards. Pass `u64::MAX` to spawn without one.
/// Returns the new PID, or `u64::MAX` on failure.
fn spawn(module: u64, cap_slot: u64) -> u64 {
    syscall3(SYS_SPAWN, module, cap_slot, 0)
}

/// Spawn a new process with environment variables. `envp` is a pointer to a
/// sequence of null-terminated strings terminated by a final null byte; the
/// child's `Process` capability lands in `cap_slot`.
/// Returns the new PID, or `u64::MAX` on failure.
fn spawn_env(module: u64, envp: *const u8, envp_len: u64, cap_slot: u64) -> u64 {
    syscall4(SYS_SPAWN_ENV, module, envp as u64, envp_len, cap_slot)
}

/// Copy our own capability in `src_slot` into slot `dst_slot` of the process
/// named by the `Process` cap in `proc_slot`. This is how a parent equips a
/// child with authority — it works before the child has ever run, so a program
/// can start with exactly the rights it needs and nothing more.
fn cap_grant(proc_slot: u64, src_slot: u64, dst_slot: u64) -> u64 {
    syscall3(SYS_CAP_GRANT, proc_slot, src_slot, dst_slot)
}

/// Query the state of the process named by the `Process` cap in `proc_slot`.
/// Returns 0 = running, 1 = exited, `u64::MAX` = no such capability.
fn get_status(proc_slot: u64) -> u64 {
    syscall3(SYS_GET_STATUS, proc_slot, 0, 0)
}

/// Retrieve the environment pointer and length for the current process.
/// Writes `[envp, len]` to `out`. Returns 0 on success.
fn getenvp(out: &mut [u64; 2]) -> u64 {
    syscall3(SYS_GETENVP, out.as_mut_ptr() as u64, 0, 0)
}

/// Read and drain up to `max` bytes from the log ring buffer of the process
/// named by the `Process` cap in `proc_slot`. Returns bytes copied.
fn log_read(proc_slot: u64, out: &mut [u8], max: u64) -> u64 {
    syscall3(SYS_LOG_READ, proc_slot, out.as_mut_ptr() as u64, max)
}

/// Signal the process named by the `Process` cap in `proc_slot`. signal=15
/// (SIGTERM), signal=9 (SIGKILL). Returns 0 on success, u64::MAX on error.
fn kill(proc_slot: u64, signal: u64) -> u64 {
    syscall3(SYS_KILL, proc_slot, signal, 0)
}

/// Block until the process named by the `Process` cap in `proc_slot` has
/// exited, then return its exit code. Returns u64::MAX on error.
fn wait_pid(proc_slot: u64) -> u64 {
    syscall3(SYS_WAIT_PID, proc_slot, 0, 0)
}

/// Client helper: send one request to the file-service and block for its
/// one-word reply. The client holds no device authority — every answer comes
/// from the service doing the disk work on its behalf.
fn request(op: u64, arg: u64) -> u64 {
    if ipc_send(EP_SLOT, (op << 56) | arg, NO_CAP) != 0 {
        return u64::MAX;
    }
    let mut r = 0u64;
    if ipc_recv(REPLY_EP_SLOT, &mut r, NO_CAP) != 0 {
        return u64::MAX;
    }
    r
}

/// A user address that is mapped in no process: above `HEAP_MAX` (0x2000_0000)
/// and far below the PCI MMIO window (0xc000_0000). Used to provoke a fault.
const UNMAPPED_VA: u64 = 0x5000_0000;

/// Exit code the kernel records for a process it killed after a CPU exception
/// (`process::EXIT_FAULT`). Outside the range a program can pass to `exit()`,
/// so a parent can tell "crashed" from "exited with this code".
const EXIT_FAULT: u64 = 0x100;

/// Does the environment block handed to us by `SPAWN_ENV` contain `needle`?
/// Lets the parent pick a child's role without a second boot module.
fn env_has(needle: &[u8]) -> bool {
    let mut info = [0u64; 2];
    if getenvp(&mut info) != 0 || info[1] == 0 {
        return false;
    }
    let base = info[0] as *const u8;
    let len = info[1] as usize;
    if needle.is_empty() || needle.len() > len {
        return false;
    }
    for start in 0..=(len - needle.len()) {
        let mut hit = true;
        for j in 0..needle.len() {
            if unsafe { core::ptr::read_volatile(base.add(start + j)) } != needle[j] {
                hit = false;
                break;
            }
        }
        if hit {
            return true;
        }
    }
    false
}

/// A child that starts with nothing and is handed authority by its parent: it
/// waits for a `Frame` capability to appear in its CSpace, maps it and reads
/// what the parent left there. `seed_caps` gives a newcomer only the shared
/// endpoint pair — everything beyond that has to be delegated on purpose, and
/// `CAP_GRANT` is the delegation that needs no handshake with the child.
///
/// The retry loop is not decoration: Xernel preempts, so a freshly spawned
/// child can run before its parent gets to `cap_grant`. A spawn-suspended /
/// resume pair would remove the race; until then, waiting is the honest form.
/// Never returns.
fn granted_child() -> ! {
    print("[Grant-Kind] warte auf delegierte Frame-Cap in Slot ");
    print_u64(GRANTED_FRAME_SLOT);
    print("\n");
    let mut va = 0u64;
    let mut mapped = false;
    for _ in 0..200 {
        if map_frame(GRANTED_FRAME_SLOT, &mut va) == 0 {
            mapped = true;
            break;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    if !mapped {
        print("[Grant-Kind] keine Frame-Cap erhalten — ohne Delegation kein Zugriff\n");
        exit(1);
    }
    print("[Grant-Kind] Frame gemappt ab 0x");
    print_hex(va, 8);
    print(", Inhalt: \"");
    let base = va as *const u8;
    for i in 0..96 {
        let c = unsafe { core::ptr::read_volatile(base.add(i)) };
        if c == 0 {
            break;
        }
        write(&[c]);
    }
    print("\"\n");
    exit(0);
}

/// A process that deliberately dereferences an unmapped address. The kernel has
/// to kill exactly this process (#PF from ring 3) and keep every other process
/// running — that is what address-space isolation is *for*, and it is only a
/// claim until something actually crashes. Never returns.
fn crash_child() -> ! {
    print("[Crash-Kind] lese absichtlich von 0x");
    print_hex(UNMAPPED_VA, 8);
    print(" (nicht gemappt) — der Kernel muss NUR mich toeten\n");
    // read_volatile so the compiler cannot reason the load away.
    let v = unsafe { core::ptr::read_volatile(UNMAPPED_VA as *const u8) };
    print("[Crash-Kind] UNERREICHBAR — gelesen: ");
    print_u64(v as u64);
    print("\n");
    exit(0);
}

/// The spawned client (pid != 0): it holds ONLY endpoint capabilities, no device
/// authority — so it cannot touch the disk. It reads the filesystem entirely by
/// asking the file-service over IPC: it learns the file count, reconstructs each
/// name and size, then pulls one file's contents back byte by byte. The visible
/// proof that a client gets filesystem service without any hardware capability.
/// Never returns.
fn combined_client() -> ! {
    // Role selection: every process runs this same image, so the parent picks a
    // child's job through the environment block.
    if env_has(b"XERNEL_ROLE=crash") {
        crash_child();
    }
    if env_has(b"XERNEL_ROLE=granted") {
        granted_child();
    }
    if env_has(b"XERNEL_ROLE=leaker") {
        leaker_child(false);
    }
    if env_has(b"XERNEL_ROLE=sharer") {
        leaker_child(true);
    }
    if env_has(b"XERNEL_ROLE=reader") {
        reader_child();
    }
    if env_has(b"XERNEL_ROLE=holder") {
        holder_child();
    }

    // Kernel objects cost Untyped; a client without budget cannot mint them.
    print("[Client] endpoint_new ohne Untyped-Budget: ");
    if syscall3(SYS_ENDPOINT_NEW, 20, 0, 0) == u64::MAX {
        print("VERWEIGERT (korrekt)\n");
    } else {
        print("erlaubt (?!)\n");
    }

    // Prove we have no device authority.
    print("[Client] eigene Geraete-Autoritaet? Port 0xc000: ");
    if syscall3(SYS_PORT_IN, 0xc000, 4, 0) == u64::MAX {
        print("VERWEIGERT (korrekt — nur Endpoint-Caps)\n");
    } else {
        print("erlaubt (?!)\n");
    }

    // Retrieve environment (set by parent via SPAWN_ENV).
    let mut env_info = [0u64; 2];
    if getenvp(&mut env_info) == 0 && env_info[1] != 0 {
        print("[Client] ENV: ");
        print_u64(env_info[1]);
        print(" Bytes ab 0x");
        print_hex(env_info[0], 8);
        print("\n");
        // Walk and print the env strings.
        let base = env_info[0] as *const u8;
        let len = env_info[1] as usize;
        let mut i = 0;
        while i < len {
            let mut end = i;
            while end < len {
                let ch = unsafe { core::ptr::read_volatile(base.add(end)) };
                if ch == 0 {
                    break;
                }
                end += 1;
            }
            if end > i {
                print("   ");
                // Print the string byte by byte
                for j in i..end {
                    let ch = unsafe { core::ptr::read_volatile(base.add(j)) };
                    write(&[ch]);
                }
                print("\n");
            }
            i = end + 1; // skip null terminator
            if i < len {
                let ch = unsafe { core::ptr::read_volatile(base.add(i - 1)) };
                // Double-null = end of env block
                if i >= 2 {
                    let prev = unsafe { core::ptr::read_volatile(base.add(i - 2)) };
                    let _ = ch;
                    if prev == 0 && i >= 2 {
                        break;
                    }
                }
            }
        }
    } else {
        print("[Client] Kein ENV gesetzt\n");
    }

    // Wait until both services are ready.
    print("[Client] warte auf Service-Bereitschaft...\n");
    let mut bits = 0u64;
    while (bits & (READY_BIT | NET_READY_BIT)) != (READY_BIT | NET_READY_BIT) {
        bits |= wait_notif(NOTIF_SLOT);
    }
    print("[Client] Services bereit (Signal-Bits 0x");
    print_hex(bits, 1);
    print(")\n");

    // 1. File Service Test
    let n = request(OP_NFILES, 0);
    print("[Client] Datei-Service meldet ");
    print_u64(n);
    print(" Dateien via IPC:\n");
    for i in 0..n {
        print("   ");
        for pos in 0..(NAME_LEN as u64) {
            let c = request(OP_NAMECH, (i << 8) | pos) as u8;
            if c == 0 {
                break;
            }
            write(&[c]);
        }
        print("  (");
        print_u64(request(OP_FSIZE, i));
        print(" B)\n");
    }

    // 1b. Deployment-Demo — SPAWN_ENV + GET_STATUS + GETENVP
    print("[Client] Deployment-Demo: SPAWN_ENV + GET_STATUS + GETENVP\n");
    // Build an environment block: two null-terminated strings + trailing null.
    let env1 = b"XERNEL_DATA_DIR=/data\0";
    let env2 = b"RUST_LOG=info\0";
    // We need the env data in OUR address space to pass it to spawn_env.
    // Use a stack buffer and copy.
    let mut env_buf = [0u8; 128];
    let mut off = 0usize;
    for b in env1.iter() {
        env_buf[off] = *b;
        off += 1;
    }
    for b in env2.iter() {
        env_buf[off] = *b;
        off += 1;
    }
    env_buf[off] = 0; // trailing null
    off += 1;
    let child_slot = PROC_SLOT_BASE;
    let child_pid = spawn_env(0, env_buf.as_ptr(), off as u64, child_slot);
    if child_pid == u64::MAX {
        print("   spawn_env: FEHLER\n");
    } else {
        print("   spawn_env: pid ");
        print_u64(child_pid);
        print(" erzeugt\n");
        // Check status of the child — it should be running (0).
        let st = get_status(child_slot);
        print("   get_status(Cap-Slot ");
        print_u64(child_slot);
        print(") = ");
        print_u64(st);
        if st == 0 {
            print(" (running)\n");
        } else {
            print(" (unexpected)\n");
        }
        // Ohne Process-Cap gibt es keine Autoritaet ueber einen Prozess — auch
        // nicht die, seinen Zustand zu erfragen. Ein leerer Slot wird abgewiesen.
        let st_bad = get_status(PROC_SLOT_BASE + 9);
        print("   get_status(leerer Slot) = ");
        if st_bad == u64::MAX {
            print("Fehler (korrekt — keine Process-Cap)\n");
        } else {
            print_u64(st_bad);
            print(" (?! haette abgewiesen werden muessen)\n");
        }
        // Log-Streaming: the child writes via SYS_WRITE (captured in ring buffer),
        // we read it here via SYS_LOG_READ. Give the child a moment to produce
        // output, then drain its log.
        // (The child is already running and will print env + authority check.)
        // Poll a few times with a short busy-wait to let the child run.
        for _ in 0..4 {
            syscall3(SYS_YIELD, 0, 0, 0);
        }
        let mut log_buf = [0u8; 512];
        let n = log_read(child_slot, &mut log_buf, 512);
        if n > 0 {
            print("   log_read(pid ");
            print_u64(child_pid);
            print("): ");
            print_u64(n);
            print(" Bytes\n");
            print("   ┌──────────────────────────────────\n");
            // Print the log line by line, prefixed with │
            print("   │ ");
            for i in 0..n as usize {
                let c = log_buf[i];
                if c == b'\n' {
                    print("\n   │ ");
                } else if c >= 0x20 && c < 0x7f {
                    write(&[c]);
                } else {
                    write(&[b'.']);
                }
            }
            print("\n   └──────────────────────────────────\n");
        } else {
            print("   log_read(pid ");
            print_u64(child_pid);
            print("): kein Output (noch leer)\n");
        }
        // The deployment child waits for a service forever; end it, or it
        // stays blocked past the test (since 0.38 the kernel calls that a
        // deadlock instead of "all processes exited").
        kill(child_slot, 15);
        let _ = wait_pid(child_slot);

        // Kill + Wait_PID Demo — spawn a short-lived child, kill it, verify exit code.
        print("[Client] Kill + Wait_PID Demo\n");
        let kill_slot = PROC_SLOT_BASE + 1;
        let kill_child = spawn(0, kill_slot);
        if kill_child == u64::MAX {
            print("   spawn für Kill-Test: FEHLER\n");
        } else {
            print("   kill_child pid=");
            print_u64(kill_child);
            print(" erzeugt\n");
            // Let the child start (it enters combined_client and checks authority).
            syscall3(SYS_YIELD, 0, 0, 0);
            syscall3(SYS_YIELD, 0, 0, 0);
            // Kill it with SIGTERM (15).
            let kr = kill(kill_slot, 15);
            print("   kill(pid=");
            print_u64(kill_child);
            print(", SIGTERM) = ");
            print_u64(kr);
            if kr == 0 {
                print(" (ok)\n");
            } else {
                print(" (fehlgeschlagen)\n");
            }
            // Reap: wait_pid returns the exit code.
            let ec = wait_pid(kill_slot);
            print("   wait_pid(pid=");
            print_u64(kill_child);
            print(") = ");
            print_u64(ec);
            if ec == 15 {
                print(" (SIGTERM — korrekt)\n");
            } else {
                print(" (unerwartet)\n");
            }
            // Verify: status should now be "exited" (1).
            let st = get_status(kill_slot);
            print("   get_status(nach Kill) = ");
            print_u64(st);
            if st == 1 {
                print(" (exited — korrekt)\n");
            } else {
                print(" (unerwartet)\n");
            }
        }

        // Fault-Isolation-Demo — ein Kind stuerzt ab, der Rest laeuft weiter.
        print("[Client] Fault-Isolation-Demo: Kind faellt auf ungemappte Adresse\n");
        let crash_env = b"XERNEL_ROLE=crash\0\0";
        let crash_slot = PROC_SLOT_BASE + 2;
        let crash_pid = spawn_env(0, crash_env.as_ptr(), crash_env.len() as u64, crash_slot);
        if crash_pid == u64::MAX {
            print("   spawn_env fuer Crash-Test: FEHLER\n");
        } else {
            print("   crash_child pid=");
            print_u64(crash_pid);
            print(" erzeugt\n");
            // wait_pid parks us until the child is gone — either it faulted and
            // the kernel reaped it, or nothing works and we never get here.
            let ec = wait_pid(crash_slot);
            print("   wait_pid(pid=");
            print_u64(crash_pid);
            print(") = ");
            print_u64(ec);
            if ec == EXIT_FAULT {
                print(" (EXIT_FAULT — vom Kernel getoetet, korrekt)\n");
            } else {
                print(" (unerwartet — erwartet war 256)\n");
            }
            print("   Ich lebe noch: der Kernel hat nur das Kind verloren.\n");
        }

        // Bad-Pointer-Demo — ein ungemappter Zeiger IN einem Syscall. Frueher
        // ist der Kernel dabei in Ring 0 gefaultet (Totalausfall durch einen
        // schlechten Zeiger); jetzt muss er den Aufruf schlicht abweisen.
        print("[Client] Bad-Pointer-Demo: write(fd=1, ptr=0x");
        print_hex(UNMAPPED_VA, 8);
        print(", len=16) = ");
        let r = syscall3(SYS_WRITE, 1, UNMAPPED_VA, 16);
        if r == u64::MAX {
            print("Fehler (korrekt — ungemappt abgewiesen)\n");
        } else {
            print_u64(r);
            print(" (?! haette abgewiesen werden muessen)\n");
        }
        // Same for a syscall that WRITES into a user buffer.
        print("[Client] Bad-Pointer-Demo: getenvp(out=0x");
        print_hex(UNMAPPED_VA, 8);
        print(") = ");
        let r = syscall3(SYS_GETENVP, UNMAPPED_VA, 0, 0);
        if r == u64::MAX {
            print("Fehler (korrekt — ungemappt abgewiesen)\n");
        } else {
            print_u64(r);
            print(" (?! haette abgewiesen werden muessen)\n");
        }
    }

    // 2. Network Service Test — two concurrent sockets.
    print("[Client] Netzwerk-Service: Multi-Connection-Test via IPC\n");
    // Ask the service for one shared frame per socket and map it.
    let mut shm_va = [0u64; SOCK_MAX];
    let mut frames_ok = true;
    for sock in 0..2 {
        if ipc_send(EP_SLOT, (OP_NET_GET_FRAME << 56) | (sock << SOCK_SHIFT), NO_CAP) == 0 {
            let mut fsize = 0u64;
            let slot = SHM_FRAME_SLOT + sock as u64;
            if ipc_recv(REPLY_EP_SLOT, &mut fsize, slot) == 0 && fsize != u64::MAX {
                if syscall3(
                    SYS_MAP_FRAME,
                    slot,
                    core::ptr::addr_of_mut!(shm_va[sock as usize]) as u64,
                    0,
                ) != 0
                {
                    frames_ok = false;
                }
            } else {
                frames_ok = false;
            }
        } else {
            frames_ok = false;
        }
    }
    if frames_ok {
        // IP 10.0.2.100 (ECHO_IP), Port 9
        let ip_val = u64::from(ECHO_IP[0]) << 24
            | (u64::from(ECHO_IP[1]) << 16)
            | (u64::from(ECHO_IP[2]) << 8)
            | u64::from(ECHO_IP[3]);
        // Open BOTH connections first — the ready-set test needs them live at
        // the same time.
        for sock in 0..2 {
            let arg = ((sock as u64) << SOCK_SHIFT) | ip_val | (9u64 << 32);
            if request(OP_NET_CONNECT, arg) == 0 {
                print("[Client] Socket ");
                print_u64(sock as u64);
                print(" TCP verbunden!\n");
            } else {
                print("[Client] Socket ");
                print_u64(sock as u64);
                print(" Connect fehlgeschlagen\n");
            }
        }

        // 3. Ready-Set test: send on BOTH sockets, then wait ONCE and learn
        // which of them are readable — the select/epoll equivalent.
        print("[Client] Ready-Set-Test: sende auf Socket 0 und 1, dann EIN WAIT\n");
        let msgs: [&[u8]; 2] = [b"HELLO FROM SOCKET 0\n", b"HELLO FROM SOCKET 1\n"];
        for sock in 0..2 {
            let dest = unsafe {
                core::slice::from_raw_parts_mut(shm_va[sock as usize] as *mut u8, PAGE_BYTES)
            };
            dest[..msgs[sock].len()].copy_from_slice(msgs[sock]);
            let n = request(OP_NET_SEND, ((sock as u64) << SOCK_SHIFT) | msgs[sock].len() as u64);
            if n == msgs[sock].len() as u64 {
                print("[Client] Socket ");
                print_u64(sock as u64);
                print(" Nachricht gesendet\n");
            }
        }
        let mut remaining = 0x3u64; // sockets 0 and 1
        for _round in 0..4 {
            if remaining == 0 {
                break;
            }
            let mask = request(OP_NET_GET_READY, 0);
            if mask == 0 {
                break;
            }
            // The service raised the same mask on the shared notification — a
            // WAIT returns exactly which sockets are readable.
            let bits = wait_notif(NOTIF_SLOT);
            print("[Client] Ready-Set per WAIT: 0x");
            print_hex(bits >> NET_SOCK_BIT, 1);
            print(" (Maske 0x");
            print_hex(mask, 1);
            print(")\n");
            for sock in 0..2 {
                if (mask & (1 << sock)) == 0 {
                    continue;
                }
                let recv_len = request(
                    OP_NET_RECV,
                    ((sock as u64) << SOCK_SHIFT) | (PAGE_BYTES as u64),
                );
                if recv_len != u64::MAX && recv_len > 0 {
                    print("[Client] Socket ");
                    print_u64(sock as u64);
                    print(" Echo: \"");
                    let reply = unsafe {
                        core::slice::from_raw_parts(
                            shm_va[sock as usize] as *const u8,
                            recv_len as usize,
                        )
                    };
                    write(reply);
                    print("\"\n");
                    remaining &= !(1 << sock);
                }
            }
        }
        for sock in 0..2 {
            request(OP_NET_CLOSE, (sock as u64) << SOCK_SHIFT);
        }
    }

    // Tell the service to stop.
    ipc_send(EP_SLOT, OP_BYE << 56, NO_CAP);
    print("[Client] fertig\n");
    exit(0);
}

fn print(s: &str) {
    write(s.as_bytes());
}

/// Print a u64 in base 10 without any allocation.
fn print_u64(mut n: u64) {
    let mut buf = [0u8; 20];
    if n == 0 {
        write(b"0");
        return;
    }
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    write(&buf[i..]);
}

fn sbrk(delta: i64) -> u64 {
    syscall3(SYS_SBRK, delta as u64, 0, 0)
}

/// Request `n` bytes of heap, write a byte pattern across it, read it back, and
/// report whether it survived — an end-to-end check of the SYS_SBRK path.
fn heap_check(n: usize) {
    let base = sbrk(n as i64);
    if base == u64::MAX {
        print(" heap: sbrk FAILED\n");
        return;
    }
    let p = base as *mut u8;
    let mut ok = true;
    // SAFETY: the kernel just mapped [base, base+n) as user read/write memory.
    unsafe {
        for i in 0..n {
            p.add(i).write_volatile((i & 0xff) as u8);
        }
        for i in 0..n {
            if p.add(i).read_volatile() != (i & 0xff) as u8 {
                ok = false;
                break;
            }
        }
    }
    if ok {
        print(" heap      : ");
        print_u64(n as u64 / 1024);
        print(" KiB ok\n");
    } else {
        print(" heap      : VERIFY FAILED\n");
    }
}

fn getpid() -> u64 {
    syscall3(SYS_GETPID, 0, 0, 0)
}

#[allow(dead_code)] // Wrapper der Vollstaendigkeit halber; die Demos rufen
// SYS_YIELD direkt auf.
fn yield_now() {
    syscall3(SYS_YIELD, 0, 0, 0);
}

fn exit(code: u64) -> ! {
    syscall3(SYS_EXIT, code, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

/// Query the framebuffer and, if present, paint a colour gradient across it —
/// a visible proof that user-space graphics work. Reports the resolution.
fn fb_demo() {
    let mut info = [0u64; 5];
    if syscall3(SYS_FB_INFO, info.as_mut_ptr() as u64, 0, 0) == u64::MAX {
        print(" fb        : none\n");
        return;
    }
    let [addr, width, height, pitch, _bpp] = info;
    let stride = (pitch / 4) as usize; // 32 bpp -> pixels per row
    let fb = addr as *mut u32;
    let (w, h) = (width as usize, height as usize);
    // SAFETY: the kernel mapped [addr, addr + height*pitch) as user-writable
    // device memory for this framebuffer.
    unsafe {
        for y in 0..h {
            for x in 0..w {
                let red = (x * 255 / w) as u32;
                let green = (y * 255 / h) as u32;
                let blue = 0x40u32;
                fb.add(y * stride + x)
                    .write_volatile((red << 16) | (green << 8) | blue);
            }
        }
    }
    print(" fb        : ");
    print_u64(width);
    print("x");
    print_u64(height);
    print(" ok\n");
}

/// Cross-check the calibrated clock against the tick counter: over a span of
/// whole ticks, CLOCK_NS must advance by about ticks × TICK_NS. A clock that is
/// merely monotonic but runs at the wrong rate would pass every C-side check;
/// this one would catch it. Returns whether the clock is trustworthy.
fn clock_check() -> bool {
    let tick_ns = syscall3(SYS_SYSINFO, 4, 0, 0);
    let cpus = syscall3(SYS_SYSINFO, 3, 0, 0);
    print(" Uhr-Check: Tick = ");
    print_u64(tick_ns / 1000);
    print(" us, CPUs vorhanden: ");
    print_u64(cpus);
    print("\n");
    if tick_ns == u64::MAX || tick_ns == 0 {
        print("   Uhr nicht kalibriert — FEHLER\n");
        return false;
    }
    // Align to a tick edge, then measure 20 ticks.
    let t0 = syscall3(SYS_GET_TICKS, 0, 0, 0);
    while syscall3(SYS_GET_TICKS, 0, 0, 0) == t0 {}
    let start_t = syscall3(SYS_GET_TICKS, 0, 0, 0);
    let start_ns = syscall3(SYS_CLOCK_NS, 0, 0, 0);
    while syscall3(SYS_GET_TICKS, 0, 0, 0) < start_t + 20 {}
    let end_ns = syscall3(SYS_CLOCK_NS, 0, 0, 0);
    let end_t = syscall3(SYS_GET_TICKS, 0, 0, 0);
    let expect = (end_t - start_t) * tick_ns;
    let got = end_ns - start_ns;
    print("   ");
    print_u64(end_t - start_t);
    print(" Ticks: CLOCK_NS +");
    print_u64(got / 1000);
    print(" us, erwartet ~");
    print_u64(expect / 1000);
    print(" us");
    // Allow one tick of slack on either side (the edges are polled).
    let ok = got + tick_ns >= expect && got <= expect + tick_ns;
    print(if ok { " — ok\n" } else { " — FEHLER\n" });
    ok && cpus == 2 // xtask boots QEMU with -smp 2
}

/// Root's slots for the fault-channel demo.
const FAULT_EP_SLOT: u64 = PROC_SLOT_BASE + 4;
const FAULT_CHILD_SLOT: u64 = PROC_SLOT_BASE + 5;
const FAULT_RECV_SLOT: u64 = PROC_SLOT_BASE + 6;

/// Fault channel: a supervisor learns WHY a child died, not just that it did.
/// The child is spawned suspended, so the handler is in place before its first
/// instruction; the kernel's report arrives on a freshly created endpoint and
/// carries a `Process` cap that FAULT_INFO turns into address, ip and vector.
fn fault_demo() -> bool {
    print(" Fehlerkanal-Demo: Kind angehalten starten, Handler setzen, Absturz melden lassen\n");
    if syscall3(SYS_ENDPOINT_NEW, FAULT_EP_SLOT, 0, 0) != 0 {
        print("   endpoint_new: FEHLER\n");
        return false;
    }
    let env = b"XERNEL_ROLE=crash\0\0";
    let pid = spawn_env(SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, FAULT_CHILD_SLOT);
    if pid == u64::MAX {
        print("   spawn_env(suspended): FEHLER\n");
        return false;
    }
    let set = syscall3(SYS_FAULT_SET, FAULT_CHILD_SLOT, FAULT_EP_SLOT, 0);
    let res = syscall3(SYS_RESUME, FAULT_CHILD_SLOT, 0, 0);
    let res_again = syscall3(SYS_RESUME, FAULT_CHILD_SLOT, 0, 0);
    let mut word = 0u64;
    let got = ipc_recv(FAULT_EP_SLOT, &mut word, FAULT_RECV_SLOT);
    let mut info = [0u64; 5];
    let inf = syscall3(SYS_FAULT_INFO, FAULT_RECV_SLOT, info.as_mut_ptr() as u64, 0);
    let ec = wait_pid(FAULT_CHILD_SLOT);
    print("   Meldung: Wort 0x");
    print_hex(word, 16);
    print(", Art ");
    print_u64((word >> 40) & 0xff);
    print(", pid ");
    print_u64(word & ((1 << 40) - 1));
    print("\n   FAULT_INFO: Adresse 0x");
    print_hex(info[1], 8);
    print(", ip 0x");
    print_hex(info[2], 8);
    print(", Vektor ");
    print_u64(info[4]);
    print(", Exit-Code ");
    print_u64(ec);
    print("\n");
    // A process that exited normally has no fault record.
    let none = syscall3(SYS_FAULT_INFO, GRANT_PROC_SLOT, info.as_mut_ptr() as u64, 0);
    let ok = set == 0
        && res == 0
        && res_again == u64::MAX
        && got == 0
        && word & (0xFFFF << 48) == FAULT_TAG
        && (word >> 40) & 0xff == FAULT_KIND_PAGE
        && word & ((1 << 40) - 1) == pid
        && inf == 0
        && info[0] == FAULT_KIND_PAGE
        && info[1] == UNMAPPED_VA
        && (0x40_0000..0x80_0000).contains(&info[2])
        && info[4] == PAGE_FAULT_VECTOR
        && ec == EXIT_FAULT
        && none == u64::MAX;
    print(if ok { "   Fehlerkanal — ok\n" } else { "   Fehlerkanal — FEHLER\n" });
    ok
}

/// Root's slot for the `Process` cap of the C test program.
const LIBC_PROC_SLOT: u64 = PROC_SLOT_BASE + 3;

// Root's slots for the system services (name service + file server).
const NAMES_EP_SLOT: u64 = 23;
const NAMES_PROC_SLOT: u64 = 24;
const NAMES_ROOT_SLOT: u64 = 25; // badge 1: the root's own cap
const NAMES_VFS_SLOT: u64 = 26; // badge 2: for the file server
const NAMES_LIBC_SLOT: u64 = 27; // badge 3: for libctest
const VFS_PROC_SLOT: u64 = 28;
const BUDGET_TMP_SLOT: u64 = 29;
const LOOKUP_SLOT: u64 = 30;
const MINT_TMP_SLOT: u64 = 31;
const CRASHD_PROC_SLOT: u64 = 32;
const APP_PROC_SLOT: u64 = 33;
const BLK_PROC_SLOT: u64 = 39;
const BLK_PORT_SLOT: u64 = 40;
/// The block driver's slot for its derived IoPort cap.
const CHILD_PORT_SLOT: u64 = 8;
/// Registers of one legacy virtio device (what the driver may touch).
const VIRTIO_REG_SPAN: u64 = 0x40;
/// Queues, a DMA buffer and session frames for the block driver.
const BLK_BUDGET: u64 = 56 * 1024;
const BLK_NAMES_BADGE: u64 = 5;
const SYS_IOPORT_DERIVE: u64 = 60;
/// Budget for the crash service (one endpoint) and for each app.
const CRASHD_BUDGET: u64 = 4096;
const APP_BUDGET: u64 = 4096;
/// Name-service badges for later children: 4 = crashd, 16+ = apps.
const CRASHD_NAMES_BADGE: u64 = 4;
const APP_NAMES_BADGE: u64 = 16;
/// Budget the file server gets for its endpoint and session frames.
const VFS_BUDGET: u64 = 96 * 1024;
/// Child slots by convention: 6 = name service cap, 7 = budget.
const CHILD_NAMES_SLOT: u64 = 6;
const CHILD_BUDGET_SLOT: u64 = 7;
const UNTYPED_SLOT: u64 = 2;

const SYS_CALL: u64 = 42;
const SYS_UNTYPED_SPLIT: u64 = 45;
const SYS_IMAGE_FIND: u64 = 46;
const NAMES_OP_REGISTER: u64 = 1;
const NAMES_OP_LOOKUP: u64 = 2;
const NAMES_OP_UNREGISTER: u64 = 3;

/// `xabi::ipc::Msg`.
#[repr(C)]
struct Msg {
    word: u64,
    badge: u64,
    len: u64,
    data: [u8; 104],
}

fn image(name: &[u8]) -> u64 {
    syscall3(SYS_IMAGE_FIND, name.as_ptr() as u64, name.len() as u64, 0)
}

/// One name-service call; returns the reply word as i64 (0 / -errno).
fn names_call(op: u64, name: &[u8], cap_slot: u64, recv_slot: u64) -> i64 {
    let mut m = Msg { word: op, badge: 0, len: name.len() as u64, data: [0; 104] };
    m.data[..name.len()].copy_from_slice(name);
    let r = syscall4(SYS_CALL, NAMES_ROOT_SLOT, core::ptr::addr_of_mut!(m) as u64, cap_slot, recv_slot);
    if r == u64::MAX {
        return i64::MIN;
    }
    m.word as i64
}

fn slot_empty(slot: u64) -> bool {
    let mut out = [0u64; 3];
    syscall3(SYS_CAP_IDENTIFY, slot, out.as_mut_ptr() as u64, 0) == u64::MAX
}

/// Spawn image `img` suspended with `env`, give it a name-service cap with
/// `badge` (slot 6) and `budget` bytes of Untyped (slot 7, moved), start it.
fn start_child(img: u64, env: &[u8], proc_slot: u64, badge: u64, budget: u64) -> bool {
    let ok = spawn_env(img | SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, proc_slot) != u64::MAX
        && syscall3(SYS_CAP_MINT, NAMES_EP_SLOT, MINT_TMP_SLOT, badge) == 0
        && cap_grant(proc_slot, MINT_TMP_SLOT, CHILD_NAMES_SLOT) == 0
        && syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, BUDGET_TMP_SLOT, budget) == 0
        && cap_grant(proc_slot, BUDGET_TMP_SLOT, CHILD_BUDGET_SLOT) == 0;
    let _ = syscall3(SYS_CAP_DELETE, MINT_TMP_SLOT, 0, 0);
    ok && syscall3(SYS_RESUME, proc_slot, 0, 0) == 0
}

/// Wait (yielding) until `name` is published.
fn await_name(name: &[u8]) -> bool {
    for _ in 0..1000 {
        if names_call(NAMES_OP_LOOKUP, name, NO_CAP, NO_CAP) == 0 {
            return true;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    false
}

/// Start the name service and the file server as their own images. Images are
/// found by NAME (IMAGE_FIND), budget is SPLIT and MOVED, never copied; the
/// file server publishes itself — the root wires nothing but the name service.
fn services_start() -> bool {
    let names_img = image(b"names.elf");
    let vfs_img = image(b"vfs.elf");
    print(" Dienste: names.elf = Image ");
    print_u64(names_img);
    print(", vfs.elf = Image ");
    print_u64(vfs_img);
    print(" (per IMAGE_FIND)\n");
    if names_img == u64::MAX || vfs_img == u64::MAX {
        return false;
    }
    let names_up = syscall3(SYS_ENDPOINT_NEW, NAMES_EP_SLOT, 0, 0) == 0
        && spawn(names_img | SPAWN_SUSPENDED, NAMES_PROC_SLOT) != u64::MAX
        && cap_grant(NAMES_PROC_SLOT, NAMES_EP_SLOT, 6) == 0
        && syscall3(SYS_RESUME, NAMES_PROC_SLOT, 0, 0) == 0
        && syscall3(SYS_CAP_MINT, NAMES_EP_SLOT, NAMES_ROOT_SLOT, 1) == 0
        && syscall3(SYS_CAP_MINT, NAMES_EP_SLOT, NAMES_VFS_SLOT, 2) == 0
        && syscall3(SYS_CAP_MINT, NAMES_EP_SLOT, NAMES_LIBC_SLOT, 3) == 0;
    if !names_up {
        print("   Namensdienst-Start: FEHLER\n");
        return false;
    }
    if !blk_start() {
        return false;
    }
    let vfs_up = spawn(vfs_img | SPAWN_SUSPENDED, VFS_PROC_SLOT) != u64::MAX
        && cap_grant(VFS_PROC_SLOT, NAMES_VFS_SLOT, CHILD_NAMES_SLOT) == 0
        && syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, BUDGET_TMP_SLOT, VFS_BUDGET) == 0
        && cap_grant(VFS_PROC_SLOT, BUDGET_TMP_SLOT, CHILD_BUDGET_SLOT) == 0
        && syscall3(SYS_RESUME, VFS_PROC_SLOT, 0, 0) == 0;
    if !vfs_up {
        print("   VFS-Start: FEHLER\n");
        return false;
    }
    // Budget moves: the split-off part must be gone from the root.
    let budget_moved = slot_empty(BUDGET_TMP_SLOT);
    // Wait until the file server has published itself.
    let mut found = false;
    for _ in 0..1000 {
        if names_call(NAMES_OP_LOOKUP, b"vfs", NO_CAP, LOOKUP_SLOT) == 0 {
            found = true;
            break;
        }
        syscall3(SYS_YIELD, 0, 0, 0);
    }
    // The rules, checked from outside:
    let untyped_send = ipc_send(EP_SLOT, 0, UNTYPED_SLOT);
    let missing = names_call(NAMES_OP_LOOKUP, b"gibtsnicht", NO_CAP, NO_CAP);
    let dup = names_call(NAMES_OP_REGISTER, b"vfs", NOTIF_SLOT, NO_CAP);
    let steal = names_call(NAMES_OP_UNREGISTER, b"vfs", NO_CAP, NO_CAP);
    print("   Budget verschoben (nicht kopiert): ");
    print(if budget_moved { "ja" } else { "NEIN" });
    print(", SEND von Untyped: ");
    print(if untyped_send == u64::MAX { "verweigert" } else { "ERLAUBT" });
    print("\n   lookup(\"vfs\"): ");
    print(if found { "gefunden" } else { "FEHLT" });
    print(", lookup(\"gibtsnicht\") = -");
    print_u64(missing.unsigned_abs());
    print(", register(\"vfs\") doppelt = -");
    print_u64(dup.unsigned_abs());
    print(", fremdes unregister = -");
    print_u64(steal.unsigned_abs());
    print("\n");
    let ok = budget_moved && untyped_send == u64::MAX && found && missing == -2 && dup == -17 && steal == -1;
    print(if ok { "   Namensdienst — ok\n" } else { "   Namensdienst — FEHLER\n" });
    // The crash-report service (a C program); it needs the file server.
    let crashd_img = image(b"crashd.elf");
    let crashd_ok = crashd_img != u64::MAX
        && start_child(crashd_img, b"XERNEL_NAMES=6\0\0", CRASHD_PROC_SLOT, CRASHD_NAMES_BADGE, CRASHD_BUDGET)
        && await_name(b"crashd");
    print(if crashd_ok { "   crashd — gestartet\n" } else { "   crashd — FEHLER\n" });
    ok && crashd_ok
}

/// Start the virtio-blk driver for the DATA disk (the second virtio-blk
/// device; the first is the root's own demo disk). It gets the ports of its
/// device and nothing else — derived from the root's IoPort cap.
fn blk_start() -> bool {
    let img = image(b"virtio.elf");
    let dev = pci_find_virtio_nth(0x1001, 1);
    print(" Blocktreiber: virtio.elf = Image ");
    print_u64(img);
    print(", Daten-Platte an PCI-Platz ");
    print_u64(dev);
    print("\n");
    if img == u64::MAX || dev == 0xFF {
        print("   Blocktreiber: Image oder Daten-Platte FEHLT\n");
        return false;
    }
    let io = u64::from(pci_read(0, dev, 0, 0x10) & 0xFFFC);
    let mut env = *b"XERNEL_PCI_DEV=00\0\0";
    env[15] = b'0' + (dev / 10) as u8;
    env[16] = b'0' + (dev % 10) as u8;
    let narrow = syscall4(SYS_IOPORT_DERIVE, 0, BLK_PORT_SLOT, io, VIRTIO_REG_SPAN) == 0;
    // Deriving only ever narrows: one port more than the narrow cap holds
    // must be refused (the negative case).
    let widened = syscall4(SYS_IOPORT_DERIVE, BLK_PORT_SLOT, MINT_TMP_SLOT, io, VIRTIO_REG_SPAN + 1) != u64::MAX;
    let _ = syscall3(SYS_CAP_DELETE, MINT_TMP_SLOT, 0, 0);
    let ok = narrow
        && !widened
        && spawn_env(img | SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, BLK_PROC_SLOT) != u64::MAX
        && cap_grant(BLK_PROC_SLOT, BLK_PORT_SLOT, CHILD_PORT_SLOT) == 0
        && syscall3(SYS_CAP_MINT, NAMES_EP_SLOT, MINT_TMP_SLOT, BLK_NAMES_BADGE) == 0
        && cap_grant(BLK_PROC_SLOT, MINT_TMP_SLOT, CHILD_NAMES_SLOT) == 0
        && syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, BUDGET_TMP_SLOT, BLK_BUDGET) == 0
        && cap_grant(BLK_PROC_SLOT, BUDGET_TMP_SLOT, CHILD_BUDGET_SLOT) == 0
        && syscall3(SYS_RESUME, BLK_PROC_SLOT, 0, 0) == 0;
    let _ = syscall3(SYS_CAP_DELETE, MINT_TMP_SLOT, 0, 0);
    let _ = syscall3(SYS_CAP_DELETE, BLK_PORT_SLOT, 0, 0);
    let up = ok && await_name(b"blk");
    print(if up {
        "   Blocktreiber — gestartet (nur die Ports seines Geraets; breitere Ableitung verweigert)\n"
    } else {
        "   Blocktreiber — FEHLER\n"
    });
    up
}

/// Run every `appN.elf` (put on the ISO by `xtask run --app`) under the full
/// system. Each gets a name-service cap and a little budget, like libctest.
/// Returns whether all of them exited with 0.
fn run_apps() -> bool {
    let mut all_ok = true;
    let mut name = *b"app00.elf";
    for i in 0..100u8 {
        // "app0.elf" … "app99.elf" without an allocator.
        let n = if i < 10 {
            name[3] = b'0' + i;
            name[4..].copy_from_slice(b".elf\0");
            8
        } else {
            name[3] = b'0' + i / 10;
            name[4] = b'0' + i % 10;
            name[5..].copy_from_slice(b".elf");
            9
        };
        let img = image(&name[..n]);
        if img == u64::MAX {
            break;
        }
        print(" app ");
        print_u64(u64::from(i));
        print(" (Image ");
        print_u64(img);
        print(") starten\n");
        if !start_child(img, b"XERNEL_NAMES=6\0\0", APP_PROC_SLOT, APP_NAMES_BADGE + u64::from(i), APP_BUDGET) {
            print("   app-Start: FEHLER\n");
            all_ok = false;
            break;
        }
        let ec = wait_pid(APP_PROC_SLOT);
        print("app beendet, Exit-Code ");
        print_u64(ec);
        print("\n");
        all_ok &= ec == 0;
        let _ = syscall3(SYS_CAP_DELETE, APP_PROC_SLOT, 0, 0);
    }
    all_ok
}

/// xlibc demo: start a C program that gets nothing but a cap to the name
/// service; it finds the file server on its own.
fn libc_demo() -> bool {
    let img = image(b"libctest.elf");
    print(" xlibc-Demo: libctest.elf (Image ");
    print_u64(img);
    print(") mit Namensdienst-Cap + 4 KiB Budget starten\n");
    let env = b"XLIBC_GREETING=hallo aus init\0XERNEL_NAMES=6\0\0";
    let pid = spawn_env(img | SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, LIBC_PROC_SLOT);
    // A little budget of its own (moved, not copied): enough for endpoints.
    if pid == u64::MAX
        || cap_grant(LIBC_PROC_SLOT, NAMES_LIBC_SLOT, CHILD_NAMES_SLOT) != 0
        || syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, BUDGET_TMP_SLOT, 4096) != 0
        || cap_grant(LIBC_PROC_SLOT, BUDGET_TMP_SLOT, CHILD_BUDGET_SLOT) != 0
        || syscall3(SYS_RESUME, LIBC_PROC_SLOT, 0, 0) != 0
    {
        print("   libctest-Start: FEHLER\n");
        return false;
    }
    let ec = wait_pid(LIBC_PROC_SLOT);
    print("   libctest (pid ");
    print_u64(pid);
    print(") beendet, Exit-Code ");
    print_u64(ec);
    match ec {
        0 => print(" — xlibc-Test BESTANDEN\n"),
        EXIT_FAULT => print(" — xlibc-Test ABGESTUERZT (CPU-Exception)\n"),
        _ => print(" — xlibc-Test FEHLGESCHLAGEN\n"),
    }
    ec == 0
}

/// Stop both services (SIGTERM) and check they are gone. Servers hold no
/// unsaved state yet (ramdisk, in-memory table), so termination is the stop.
fn services_stop() -> bool {
    let mut ok = true;
    for slot in [CRASHD_PROC_SLOT, VFS_PROC_SLOT, BLK_PROC_SLOT, NAMES_PROC_SLOT] {
        if syscall3(SYS_GET_STATUS, slot, 0, 0) == 0 {
            ok &= syscall3(SYS_KILL, slot, 15, 0) == 0;
        }
        ok &= wait_pid(slot) != u64::MAX;
    }
    print(" Dienste beendet\n");
    ok
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // The kernel boots only ONE copy of this binary: the root (pid 0).
    let pid = getpid();

    print("\n[init pid ");
    print_u64(pid);
    print("] hello — eigener Adressraum, eigener Heap\n");

    if pid != 0 {
        combined_client(); // never returns
    }

    heap_check(8192);

    print("  __  __                    _ \n");
    print(" |  \\/  | ___ _ __ _ __  ___| |\n");
    print(" | |\\/| |/ _ \\ '__| '_ \\/ -_) |   Xernel OS\n");
    print(" |_|  |_|\\___/_|  |_| |_\\___|_|\n");

    fb_demo();
    pci_scan();
    let bdev = pci_find_virtio(0x1001); // virtio-blk
    let mut service_blk = None;
    if bdev != 0xFF {
        iomap_demo(bdev);
        service_blk = blk_init(bdev);
    }

    let ndev = pci_find_virtio(0x1000); // virtio-net
    let mut service_net = None;
    if ndev != 0xFF {
        service_net = net_init(ndev);
    }

    dma_demo();
    cap_list();
    let caps_ok = cap_demo();

    // Exit status of the root = verdict of the boot test (see kernel exit path).
    let mut root_status = if caps_ok { 0 } else { 1 };

    // Become the combined service host.
    if let (Some(mut blk), Some(mut net)) = (service_blk, service_net) {
        if fs_setup(&mut blk) {
            let client = spawn(0, PROC_SLOT_BASE);
            if client == u64::MAX {
                root_status = 1;
                print(" spawn: FEHLER\n");
            } else {
                print(" spawn: Combined-Client erzeugt, pid ");
                print_u64(client);
                print("\n");
            }
            // Cap-Grant-Demo — ein Kind bekommt Autoritaet, die seed_caps ihm
            // nicht gibt. Das ist die Antwort auf "ein gespawntes Programm
            // startet ohne Rechte": der Elternprozess legt sie ihm hinein.
            print(" Cap-Grant-Demo: Frame-Cap an ein frisches Kind delegieren\n");
            let mut grant_va = 0u64;
            if frame_alloc(1, GRANT_SRC_SLOT, &mut grant_va) == 0 {
                let msg = b"vom Elternprozess delegiert, nicht selbst beschafft";
                for (i, &b) in msg.iter().enumerate() {
                    // SAFETY: frame_alloc mapped a full page at grant_va.
                    unsafe { core::ptr::write_volatile((grant_va as *mut u8).add(i), b) };
                }
                // SAFETY: same page, one byte past the message.
                unsafe { core::ptr::write_volatile((grant_va as *mut u8).add(msg.len()), 0u8) };

                let genv = b"XERNEL_ROLE=granted\0\0";
                let gpid = spawn_env(0, genv.as_ptr(), genv.len() as u64, GRANT_PROC_SLOT);
                if gpid == u64::MAX {
                    root_status = 1;
                    print("   spawn_env fuer Grant-Test: FEHLER\n");
                } else {
                    let r = cap_grant(GRANT_PROC_SLOT, GRANT_SRC_SLOT, GRANTED_FRAME_SLOT);
                    print("   cap_grant(Frame -> pid ");
                    print_u64(gpid);
                    print(", Slot ");
                    print_u64(GRANTED_FRAME_SLOT);
                    print(") = ");
                    if r == 0 {
                        print("ok\n");
                    } else {
                        root_status = 1;
                        print("FEHLER\n");
                    }
                    let ec = wait_pid(GRANT_PROC_SLOT);
                    print("   Grant-Kind beendet, Exit-Code ");
                    print_u64(ec);
                    if ec == 0 {
                        print(" (hat die delegierte Cap benutzt)\n");
                    } else {
                        root_status = 1;
                        print(" (unerwartet)\n");
                    }
                }
            } else {
                root_status = 1;
                print("   frame_alloc fuer Grant-Test: FEHLER\n");
            }

            if !clock_check() {
                root_status = 1;
            }
            if !fault_demo() {
                root_status = 1;
            }
            if !cleanup_check() {
                root_status = 1;
            }
            // Always stop a started server, even if the test failed — a
            // server left running would hang the boot test instead of failing it.
            let up = services_start();
            let libc_ok = up && libc_demo();
            let apps_ok = up && run_apps();
            let down = services_stop();
            if !(up && libc_ok && apps_ok && down) {
                root_status = 1;
            }

            // Signal readiness for both services.
            notify(NOTIF_SLOT, READY_BIT | NET_READY_BIT);
            print(" Service-Host: Bereitschaft signalisiert (notify)\n");
            combined_service(&mut blk, &mut net);
        }
    } else {
        // Without disk and NIC none of the services (and nothing after
        // them) runs: that is a failed boot, not a quiet success.
        print(" Hardware fehlt — Service-Host kann nicht starten\n");
        root_status = 1;
    }

    exit(root_status);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

// --- Aufraeumen (0.40): was ein Prozess hatte, kommt nach seinem Tod zurueck ---

const SYS_NOTIFICATION_NEW: u64 = 54;
const CLEAN_PROC_SLOT: u64 = 34;
const CLEAN_EP_SLOT: u64 = 35;
const CLEAN_FRAME_SLOT: u64 = 36;
const CLEAN_BUDGET_SLOT: u64 = 37;
const CLEAN_STALE_SLOT: u64 = 38;
const SYS_EP_STATUS: u64 = 59;
/// More rounds than there are endpoint slots (256): without slot reuse the
/// children would run out of endpoints part-way.
const CLEAN_ROUNDS: u64 = 300;
/// Budget each child gets; it spends 4416 of it (endpoint 256, notification
/// 64, one frame 4096).
const CLEAN_BUDGET: u64 = 8192;
/// Child slots.
const CHILD_EP_OWN: u64 = 20;
const CHILD_NOTIF_OWN: u64 = 21;
const CHILD_FRAME_OWN: u64 = 22;
const CHILD_SHARE_EP: u64 = 8;
const CHILD_READ_FRAME: u64 = 6;

/// A child that takes one of everything: an endpoint, a notification, a
/// shared frame (with a message carrying its cap left queued on its own
/// endpoint), private heap pages. With `share` it also sends the frame cap
/// to the parent's endpoint in slot 8. Exits 0 if all of it worked.
fn leaker_child(share: bool) -> ! {
    let mut va = 0u64;
    let mut ok = syscall3(SYS_ENDPOINT_NEW, CHILD_EP_OWN, 0, 0) == 0
        && syscall3(SYS_NOTIFICATION_NEW, CHILD_NOTIF_OWN, 0, 0) == 0
        && frame_alloc(1, CHILD_FRAME_OWN, &mut va) == 0;
    if ok {
        for (i, &b) in b"lebt\0".iter().enumerate() {
            // SAFETY: frame_alloc mapped a full page at `va`.
            unsafe { core::ptr::write_volatile((va as *mut u8).add(i), b) };
        }
        ok = ipc_send(CHILD_EP_OWN, 1, CHILD_FRAME_OWN) == 0;
    }
    if ok && share {
        // The frame for the parent — and a cap to our own endpoint, which
        // dies with us: the parent checks that this stale cap never reaches
        // whatever lives in the slot next.
        ok = ipc_send(CHILD_SHARE_EP, 2, CHILD_FRAME_OWN) == 0 && ipc_send(CHILD_SHARE_EP, 3, CHILD_EP_OWN) == 0;
    }
    let heap = sbrk(3 * 4096);
    if heap == u64::MAX {
        ok = false;
    } else {
        for page in 0..3 {
            // SAFETY: sbrk mapped these three pages.
            unsafe { core::ptr::write_volatile((heap + page * 4096) as *mut u64, page) };
        }
    }
    exit(if ok { 0 } else { 1 });
}

/// Creates an endpoint (taking a freed slot), reports ready over slot 8, and
/// waits on it. Nobody holds a cap to it but us: anything arriving can only
/// be a stale cap reaching the wrong object — exit 7 then.
fn holder_child() -> ! {
    if syscall3(SYS_ENDPOINT_NEW, CHILD_EP_OWN, 0, 0) != 0 || ipc_send(CHILD_SHARE_EP, 4, NO_CAP) != 0 {
        exit(1);
    }
    let mut w = 0u64;
    ipc_recv(CHILD_EP_OWN, &mut w, NO_CAP);
    exit(7);
}

/// Maps the frame granted into slot 6 and checks it reads "lebt".
fn reader_child() -> ! {
    let mut va = 0u64;
    if map_frame(CHILD_READ_FRAME, &mut va) != 0 {
        exit(1);
    }
    let mut got = [0u8; 4];
    for (i, b) in got.iter_mut().enumerate() {
        // SAFETY: map_frame mapped a full page at `va`.
        *b = unsafe { core::ptr::read_volatile((va as *const u8).add(i)) };
    }
    exit(if &got == b"lebt" { 0 } else { 2 });
}

fn sysinfo(which: u64) -> u64 {
    syscall3(SYS_SYSINFO, which, 0, 0)
}

/// The root's whole Untyped budget (summed over all its Untyped caps).
fn budget_total() -> u64 {
    let mut sum = 0;
    for slot in 0..64 {
        let mut out = [0u64; 3];
        if syscall3(SYS_CAP_IDENTIFY, slot, out.as_mut_ptr() as u64, 0) == 0 && out[0] == 1 {
            sum += out[1];
        }
    }
    sum
}

/// RAM in use, endpoints, notifications, frame objects, live processes, the
/// root's budget, kernel heap.
fn snapshot() -> [u64; 7] {
    [sysinfo(1), sysinfo(6), sysinfo(7), sysinfo(8), sysinfo(9), budget_total(), sysinfo(10)]
}

/// Run init as a child in role `env` with `budget` bytes and the given
/// `(our slot, its slot)` grants; wait for it, drop its Process cap. Its exit
/// code (u64::MAX if it could not be started).
fn run_child(env: &[u8], budget: u64, grants: &[(u64, u64)]) -> u64 {
    if spawn_env(SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, CLEAN_PROC_SLOT) == u64::MAX {
        return u64::MAX;
    }
    let mut ok = true;
    if budget > 0 {
        ok = syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, CLEAN_BUDGET_SLOT, budget) == 0
            && cap_grant(CLEAN_PROC_SLOT, CLEAN_BUDGET_SLOT, CHILD_BUDGET_SLOT) == 0;
    }
    for &(from, to) in grants {
        ok = ok && cap_grant(CLEAN_PROC_SLOT, from, to) == 0;
    }
    if !ok {
        kill(CLEAN_PROC_SLOT, 9);
    } else {
        syscall3(SYS_RESUME, CLEAN_PROC_SLOT, 0, 0);
    }
    let code = wait_pid(CLEAN_PROC_SLOT);
    syscall3(SYS_CAP_DELETE, CLEAN_PROC_SLOT, 0, 0);
    if ok { code } else { u64::MAX }
}

fn print_row(label: &str, before: u64, after: u64) {
    print("     ");
    print(label);
    print(": ");
    print_u64(before);
    print(" -> ");
    print_u64(after);
    print(if before == after { "\n" } else { "  (VERAENDERT)\n" });
}

/// What a process takes must come back when it ends — memory, kernel
/// objects, budget, kernel bookkeeping — and shared memory must live exactly
/// as long as someone still holds it.
fn cleanup_check() -> bool {
    print(" Aufraeum-Check: ");
    print_u64(CLEAN_ROUNDS);
    print(" Kinder, jedes mit Endpoint, Notification, Frame, Heap\n");
    // The root's own endpoint for the sharing part: made before the baseline,
    // it lives as long as the root does.
    if syscall3(SYS_ENDPOINT_NEW, CLEAN_EP_SLOT, 0, 0) != 0 {
        print("   endpoint_new: FEHLER\n");
        return false;
    }
    // One warm-up child: the record of the most recent child lives until the
    // next spawn reaps it, so the baseline must already contain one.
    let mut failed = u64::from(run_child(b"XERNEL_ROLE=leaker\0\0", CLEAN_BUDGET, &[]) != 0);
    let before = snapshot();
    for _ in 0..CLEAN_ROUNDS {
        if run_child(b"XERNEL_ROLE=leaker\0\0", CLEAN_BUDGET, &[]) != 0 {
            failed += 1;
        }
    }
    let after = snapshot();
    print("   Kinder mit Fehler: ");
    print_u64(failed);
    print("\n");
    let labels = ["RAM belegt (Bytes)", "Endpoints", "Notifications", "Frame-Objekte", "lebende Prozesse", "Budget (Bytes)"];
    for (i, l) in labels.iter().enumerate() {
        print_row(l, before[i], after[i]);
    }
    print_row("Kernel-Heap (Bytes)", before[6], after[6]);
    let loop_ok = failed == 0 && after == before;

    // Shared memory outlives its creator while a cap to it is in flight, is
    // readable by a third process, and goes once the last holder lets go.
    let sharer = run_child(b"XERNEL_ROLE=sharer\0\0", CLEAN_BUDGET, &[(CLEAN_EP_SLOT, CHILD_SHARE_EP)]);
    let mut word = 0u64;
    let got = sharer == 0 && ipc_recv(CLEAN_EP_SLOT, &mut word, CLEAN_FRAME_SLOT) == 0 && word == 2;
    let alive = sysinfo(8) == before[3] + 1;
    let reader = if got { run_child(b"XERNEL_ROLE=reader\0\0", 0, &[(CLEAN_FRAME_SLOT, CHILD_READ_FRAME)]) } else { u64::MAX };
    let held = sysinfo(8) == before[3] + 1;
    syscall3(SYS_CAP_DELETE, CLEAN_FRAME_SLOT, 0, 0);
    // The sharer's endpoint died with it; a new child takes its slot. The old
    // cap must read as dead and must not deliver into the new endpoint.
    let mut w3 = 0u64;
    let stale_got = got && ipc_recv(CLEAN_EP_SLOT, &mut w3, CLEAN_STALE_SLOT) == 0 && w3 == 3;
    // A live child takes the freed slot and waits on its new endpoint.
    let env = b"XERNEL_ROLE=holder\0\0";
    let started = spawn_env(SPAWN_SUSPENDED, env.as_ptr(), env.len() as u64, CLEAN_PROC_SLOT) != u64::MAX
        && syscall3(SYS_UNTYPED_SPLIT, UNTYPED_SLOT, CLEAN_BUDGET_SLOT, CLEAN_BUDGET) == 0
        && cap_grant(CLEAN_PROC_SLOT, CLEAN_BUDGET_SLOT, CHILD_BUDGET_SLOT) == 0
        && cap_grant(CLEAN_PROC_SLOT, CLEAN_EP_SLOT, CHILD_SHARE_EP) == 0
        && syscall3(SYS_RESUME, CLEAN_PROC_SLOT, 0, 0) == 0;
    let mut w4 = 0u64;
    let ready = started && ipc_recv(CLEAN_EP_SLOT, &mut w4, NO_CAP) == 0 && w4 == 4;
    let stale_dead = syscall3(SYS_EP_STATUS, CLEAN_STALE_SLOT, 0, 0) == 1;
    let stale_refused = ipc_send(CLEAN_STALE_SLOT, 99, NO_CAP) == u64::MAX;
    // Had the stale send reached the holder, it would have exited with 7 by
    // now; alive, it is killed (9).
    syscall3(SYS_YIELD, 0, 0, 0);
    kill(CLEAN_PROC_SLOT, 9);
    let holder = wait_pid(CLEAN_PROC_SLOT);
    syscall3(SYS_CAP_DELETE, CLEAN_PROC_SLOT, 0, 0);
    syscall3(SYS_CAP_DELETE, CLEAN_STALE_SLOT, 0, 0);
    let stale_ok = stale_got && ready && stale_dead && stale_refused && holder == 9;
    let last = snapshot();
    print("   geteilter Frame: Erzeuger tot, Cap unterwegs -> ");
    print(if got && alive { "lebt" } else { "FEHLER" });
    print(", dritter Prozess liest: ");
    print(if reader == 0 { "\"lebt\"" } else { "FEHLER" });
    print(", nach letzter Cap -> ");
    print(if held && last[3] == before[3] { "freigegeben\n" } else { "FEHLER\n" });
    print("   alte Endpoint-Cap nach Wiederverwendung des Platzes: ");
    print(if stale_ok { "tot, Senden verweigert\n" } else { "FEHLER\n" });
    for (i, l) in labels.iter().enumerate() {
        if last[i] != before[i] {
            print_row(l, before[i], last[i]);
        }
    }
    let share_ok = got && alive && reader == 0 && held && stale_ok && last[..6] == before[..6];
    print("   Aufraeumen — ");
    print(if loop_ok && share_ok { "ok\n" } else { "FEHLER\n" });
    loop_ok && share_ok
}
