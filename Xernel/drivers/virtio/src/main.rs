#![no_std]
#![no_main]

//! virtio-blk driver — the first device driver that is its own program.
//!
//! It owns exactly one virtio-blk device (legacy I/O interface) and serves it
//! as `"blk"` over the protocol in `xstd::blk`. Its authority is what its
//! parent handed it, nothing more:
//!
//! - slot 6: name-service cap, slot 7: Untyped budget (queues, DMA buffer,
//!   session frames);
//! - slot 8: an `IoPort` cap covering **only this device's registers**
//!   (derived with `IOPORT_DERIVE`) — it cannot touch any other device;
//! - environment `XERNEL_PCI_DEV=<n>`: which PCI slot on bus 0 is ours.
//!
//! Requests complete by polling the used ring (yielding in between); there
//! are no interrupt caps yet.

use xdriver::irq::{Status, Waiter};
use xstd::blk::{self, FRAME_BYTES, SECTOR};
use xstd::hw;
use xstd::ipc::{self, Msg};
use xstd::vfs::err;
use xstd::{env, io, names, process, shm};

const NAMES: u64 = 6;
const SERVICE_EP: u64 = 9;
const SCRATCH: u64 = 10;
const REPLY: u64 = 11;
const CLIENT_SLOTS: u64 = 16;
const MAX_CLIENTS: usize = 4;
/// Notification and `IrqHandler` cap of the device interrupt (0.53).
const IRQ_NOTIF: u64 = 12;
const IRQ_HANDLER: u64 = 13;
/// Legacy ISR status register (read to clear; lowers the line).
const VIO_ISR: u16 = 0x13;

// Legacy virtio-pci register block (offsets into the I/O BAR).
const VIO_DEVICE_FEATURES: u16 = 0x00;
const VIO_GUEST_FEATURES: u16 = 0x04;
const VIO_QUEUE_PFN: u16 = 0x08;
const VIO_QUEUE_SIZE: u16 = 0x0C;
const VIO_QUEUE_SELECT: u16 = 0x0E;
const VIO_QUEUE_NOTIFY: u16 = 0x10;
const VIO_STATUS: u16 = 0x12;
const VIO_CONFIG: u16 = 0x14;
/// Registers this driver uses: header plus the 8-byte capacity.
const REG_SPAN: u16 = 0x40;

const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;
const ST_FAILED: u32 = 128;
/// VIRTIO_BLK_F_FLUSH: the device has a volatile write cache and understands
/// flush requests.
const F_FLUSH: u32 = 1 << 9;

const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

struct Dev {
    io: u16,
    q: u64,
    n: u16,
    avail: u64,
    used: u64,
    hdr: (u64, u64),
    data: (u64, u64),
    status: (u64, u64),
    seq: u16,
    sectors: u64,
    flush: bool,
    w: Waiter,
}

fn out(port: u16, size: u64, v: u32) -> Option<()> {
    hw::port_out(port, size, v).ok()
}

fn inp(port: u16, size: u64) -> Option<u32> {
    hw::port_in(port, size).ok()
}

impl Dev {
    fn init(io: u16, pci: u64) -> Option<Self> {
        out(io + VIO_STATUS, 1, 0)?;
        out(io + VIO_STATUS, 1, ST_ACK)?;
        out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER)?;
        let feats = inp(io + VIO_DEVICE_FEATURES, 4)?;
        let flush = feats & F_FLUSH != 0;
        out(io + VIO_GUEST_FEATURES, 4, feats & F_FLUSH)?;
        let sectors = u64::from(inp(io + VIO_CONFIG, 4)?) | (u64::from(inp(io + VIO_CONFIG + 4, 4)?) << 32);
        out(io + VIO_QUEUE_SELECT, 2, 0)?;
        let n = inp(io + VIO_QUEUE_SIZE, 2)? as u16;
        if n < 3 {
            let _ = out(io + VIO_STATUS, 1, ST_FAILED);
            return None;
        }
        // Legacy vring: descriptors | avail | pad to 4 KiB | used.
        let desc = 16 * u64::from(n);
        let used_off = (desc + 6 + 2 * u64::from(n) + 4095) & !4095;
        let total = used_off + 6 + 8 * u64::from(n);
        let (q, q_phys) = hw::dma_alloc(total).ok()?;
        let (b, b_phys) = hw::dma_alloc(4096).ok()?;
        let (d, d_phys) = hw::dma_alloc(FRAME_BYTES as u64).ok()?;
        out(io + VIO_QUEUE_PFN, 4, (q_phys >> 12) as u32)?;
        // Sleep on the device's interrupt (since 0.53). Without one, tell
        // the device not to interrupt (VRING_AVAIL_F_NO_INTERRUPT): a polled
        // device must not hold a shared line up.
        let w = Waiter::attach(pci, Status::Port(io + VIO_ISR), IRQ_NOTIF, IRQ_HANDLER);
        // SAFETY: avail.flags in our fresh queue memory.
        unsafe { ((q + desc) as *mut u16).write_volatile(u16::from(w.line.is_none())) };
        out(io + VIO_STATUS, 1, ST_ACK | ST_DRIVER | ST_DRIVER_OK)?;
        Some(Self {
            io,
            q,
            n,
            avail: q + desc,
            used: q + used_off,
            hdr: (b, b_phys),
            status: (b + 64, b_phys + 64),
            data: (d, d_phys),
            seq: 0,
            sectors,
            flush,
            w,
        })
    }

    fn desc(&self, i: u64, addr: u64, len: u32, flags: u16, next: u16) {
        let p = self.q + 16 * i;
        // SAFETY: descriptor `i < n` lies in our mapped queue memory.
        unsafe {
            (p as *mut u64).write_volatile(addr);
            ((p + 8) as *mut u32).write_volatile(len);
            ((p + 12) as *mut u16).write_volatile(flags);
            ((p + 14) as *mut u16).write_volatile(next);
        }
    }

    /// One request: type, sector, and `bytes` of data (0 for a flush).
    fn request(&mut self, ty: u32, sector: u64, bytes: u32) -> bool {
        // SAFETY: header, status and descriptors live in our DMA memory.
        unsafe {
            (self.hdr.0 as *mut u32).write_volatile(ty);
            ((self.hdr.0 + 4) as *mut u32).write_volatile(0);
            ((self.hdr.0 + 8) as *mut u64).write_volatile(sector);
            (self.status.0 as *mut u8).write_volatile(0xFF);
        }
        if bytes == 0 {
            self.desc(0, self.hdr.1, 16, DESC_NEXT, 2);
        } else {
            self.desc(0, self.hdr.1, 16, DESC_NEXT, 1);
            let w = if ty == T_IN { DESC_WRITE } else { 0 };
            self.desc(1, self.data.1, bytes, DESC_NEXT | w, 2);
        }
        self.desc(2, self.status.1, 1, DESC_WRITE, 0);
        // SAFETY: avail ring in our queue memory.
        unsafe {
            let slot = u64::from(self.seq % self.n);
            ((self.avail + 4 + 2 * slot) as *mut u16).write_volatile(0);
            self.seq = self.seq.wrapping_add(1);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            ((self.avail + 2) as *mut u16).write_volatile(self.seq);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        }
        if out(self.io + VIO_QUEUE_NOTIFY, 2, 0).is_none() {
            return false;
        }
        let used_idx = (self.used + 2) as *const u16;
        let deadline = xdriver::virtio::now_ns() + 5_000_000_000;
        loop {
            // SAFETY: used ring index in our queue memory.
            if unsafe { used_idx.read_volatile() } == self.seq {
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                // SAFETY: the device has written the status byte.
                return unsafe { (self.status.0 as *const u8).read_volatile() } == 0;
            }
            let now = xdriver::virtio::now_ns();
            if now >= deadline {
                break;
            }
            self.w.wait(deadline - now);
        }
        log("[blk] Zeitueberschreitung\n");
        false
    }
}

struct Client {
    frame: u64,
}

fn frame_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64
}

fn badge_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64 + 1
}

fn answer(word: i64, cap: u64) {
    let _ = ipc::reply(REPLY, &Msg::new(word as u64), cap);
}

fn args(m: &Msg) -> (u64, u64) {
    let mut a = [0u8; 8];
    let mut b = [0u8; 8];
    a.copy_from_slice(&m.data[..8]);
    b.copy_from_slice(&m.data[8..16]);
    (u64::from_le_bytes(a), u64::from_le_bytes(b))
}

fn serve(dev: &mut Dev, frame: u64, m: &Msg) -> i64 {
    let (sector, count) = args(m);
    match m.word {
        blk::OP_INFO => dev.sectors as i64,
        blk::OP_FLUSH => {
            if !dev.flush || dev.request(T_FLUSH, 0, 0) {
                0
            } else {
                -err::EIO
            }
        }
        blk::OP_READ | blk::OP_WRITE => {
            if count == 0 || count > blk::FRAME_SECTORS || sector.checked_add(count).is_none_or(|e| e > dev.sectors) {
                return -err::EINVAL;
            }
            let bytes = count as usize * SECTOR;
            // SAFETY: both buffers are FRAME_BYTES long and mapped for good.
            let (shared, dma) = unsafe {
                (
                    core::slice::from_raw_parts_mut(frame as *mut u8, FRAME_BYTES),
                    core::slice::from_raw_parts_mut(dev.data.0 as *mut u8, FRAME_BYTES),
                )
            };
            if m.word == blk::OP_WRITE {
                dma[..bytes].copy_from_slice(&shared[..bytes]);
                if dev.request(T_OUT, sector, bytes as u32) {
                    0
                } else {
                    -err::EIO
                }
            } else if dev.request(T_IN, sector, bytes as u32) {
                shared[..bytes].copy_from_slice(&dma[..bytes]);
                0
            } else {
                -err::EIO
            }
        }
        _ => -err::ENOSYS,
    }
}

fn parse(v: &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for &c in v {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
    }
    (!v.is_empty()).then_some(n)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let Some(pci) = env::get(b"XERNEL_PCI_DEV").and_then(parse).filter(|&d| d < 32) else {
        log("[blk] XERNEL_PCI_DEV fehlt — Ende\n");
        process::exit(1);
    };
    let id = hw::pci_read(0, pci, 0, 0);
    let bar0 = hw::pci_read(0, pci, 0, 0x10);
    if id != 0x1001_1af4 || bar0 & 1 == 0 {
        log("[blk] kein virtio-blk (legacy I/O) an diesem PCI-Platz — Ende\n");
        process::exit(1);
    }
    let io = (bar0 & 0xFFFC) as u16;
    // Least privilege, checked from inside: one port past our registers must
    // be refused — our cap covers this device and nothing else.
    if hw::port_in(io.wrapping_add(REG_SPAN), 1).is_ok() {
        log("[blk] FEHLER: Port ausserhalb meines Geraets ist erreichbar\n");
        process::exit(1);
    }
    let Some(mut dev) = Dev::init(io, pci) else {
        log("[blk] Geraet laesst sich nicht initialisieren — Ende\n");
        process::exit(1);
    };
    if ipc::endpoint_new(SERVICE_EP).is_err() || names::register(NAMES, b"blk", SERVICE_EP).is_err() {
        log("[blk] Anmeldung beim Namensdienst fehlgeschlagen — Ende\n");
        process::exit(1);
    }
    // One write, so the line does not interleave with other processes.
    let mut line = io::Line::new();
    line.str("[blk] bereit als \"blk\": PCI-Platz ").num(pci).str(", ").num(dev.sectors);
    line.str(" Sektoren, Flush ").str(if dev.flush { "ja" } else { "nein (kein Schreib-Cache)" });
    line.str(", fremde Ports verweigert, ");
    match dev.w.line {
        Some(l) => line.str("Interrupt ").num(u64::from(l)).str("\n"),
        None => line.str("ohne Interrupt (Abfrage)\n"),
    };
    line.print();

    let mut clients: [Client; MAX_CLIENTS] = core::array::from_fn(|_| Client { frame: 0 });
    let mut m = Msg::new(0);
    loop {
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        if ipc::recv_msg(SERVICE_EP, &mut m, SCRATCH, REPLY).is_err() {
            process::exit(1);
        }
        let b = m.badge as usize;
        if b == 0 {
            if m.word != blk::OP_SESSION {
                answer(-err::EPERM, ipc::NO_CAP);
                continue;
            }
            let free = (blk::FIRST_CLIENT_BADGE as usize..MAX_CLIENTS).find(|&b| clients[b].frame == 0);
            let Some(b) = free else {
                answer(-err::EMFILE, ipc::NO_CAP);
                continue;
            };
            if ipc::mint(SERVICE_EP, badge_slot(b), b as u64).is_err() {
                answer(-err::EIO, ipc::NO_CAP);
                continue;
            }
            match shm::alloc(blk::FRAME_PAGES, frame_slot(b)) {
                Ok(va) => {
                    clients[b].frame = va;
                    answer(b as i64, badge_slot(b));
                }
                Err(_) => {
                    let _ = ipc::cap_delete(badge_slot(b));
                    answer(-err::ENOMEM, ipc::NO_CAP);
                }
            }
            continue;
        }
        if b >= MAX_CLIENTS || clients[b].frame == 0 {
            answer(-err::EPERM, ipc::NO_CAP);
            continue;
        }
        if m.word == blk::OP_ATTACH_FRAME {
            answer(0, frame_slot(b));
            continue;
        }
        let r = serve(&mut dev, clients[b].frame, &m);
        answer(r, ipc::NO_CAP);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log("[blk] interner Fehler (panic)\n");
    process::exit(134)
}
