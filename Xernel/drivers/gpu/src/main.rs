#![no_std]
#![no_main]

//! virtio-gpu driver (2D) — the screen as a user-space service.
//!
//! It owns exactly one virtio-gpu device (modern virtio-pci, the only
//! interface that device has) and serves its first scanout as `"gpu"` over
//! the protocol in `xstd::gpu`. Its authority is what its parent handed it:
//!
//! - slot 6: name-service cap, slot 7: Untyped budget (queue, command
//!   buffer, the frame buffer);
//! - slot 8: an `IoMem` cap covering **only this device's register window**
//!   (derived with `IOMEM_DERIVE`);
//! - environment `XERNEL_PCI_DEV=<n>`: which PCI slot on bus 0 is ours.
//!
//! The frame buffer is one shared `Frame`: clients draw into it, the device
//! reads it directly (its physical address from `FRAME_PHYS`); a flush only
//! tells the device which rectangle changed. Commands complete by polling
//! the used ring; there are no interrupt caps yet.

use xdriver::irq::{Status, Waiter};
use xdriver::virtio::{Queue, Transport};
use xstd::gpu;
use xstd::hw;
use xstd::ipc::{self, Msg};
use xstd::vfs::err;
use xstd::{env, io, names, process, shm};

const NAMES: u64 = 6;
const SERVICE_EP: u64 = 9;
const SCRATCH: u64 = 10;
const REPLY: u64 = 11;
const FB_SLOT: u64 = 12;
/// Notification and `IrqHandler` cap of the device interrupt (0.53).
const IRQ_NOTIF: u64 = 13;
const IRQ_HANDLER: u64 = 14;
const CLIENT_SLOTS: u64 = 16;
const MAX_CLIENTS: usize = 4;

const VIRTIO_GPU: u32 = 0x1050_1af4;

// Control commands and responses (virtio 1.2, 5.7.6).
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
/// B8G8R8X8: bytes B, G, R, unused — a little-endian `0x00RRGGBB`.
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE: u32 = 1;
/// Largest frame buffer (FRAME_ALLOC's limit, 8 MiB).
const MAX_FB_BYTES: u64 = 8 << 20;

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

fn fail(why: &str) -> ! {
    log("[gpu] ");
    log(why);
    log(" — Ende\n");
    process::exit(1)
}

/// "Interrupt <line> (n genommen)" or "ohne Interrupt (Abfrage)", newline.
fn interrupt_note(line: &mut io::Line, w: &Waiter) {
    match w.line {
        Some(l) => {
            line.str("Interrupt ").num(u64::from(l)).str(" (").num(w.interrupts).str(" genommen)\n");
        }
        None => {
            line.str("ohne Interrupt (Abfrage)\n");
        }
    }
}

/// The control queue and one page for a command and its response.
struct Gpu {
    q: Queue,
    w: Waiter,
    buf: (u64, u64),
    width: u32,
    height: u32,
}

const RESP_OFF: u64 = 2048;

impl Gpu {
    /// Write the command `words` (header type first, the rest of the 24-byte
    /// header zero, then `body`), run it, return the response type.
    fn cmd(&mut self, ty: u32, body: &[u32], resp_len: u32) -> u32 {
        let words = 6 + body.len();
        // SAFETY: the command page is ours and large enough (< 2 KiB used).
        unsafe {
            let p = self.buf.0 as *mut u32;
            for i in 0..6 {
                p.add(i).write_volatile(0);
            }
            p.write_volatile(ty);
            for (i, &w) in body.iter().enumerate() {
                p.add(6 + i).write_volatile(w);
            }
            ((self.buf.0 + RESP_OFF) as *mut u32).write_volatile(0);
        }
        let chain = [(self.buf.1, 4 * words as u32, false), (self.buf.1 + RESP_OFF, resp_len, true)];
        if self.q.submit_wait(&chain, &mut self.w).is_none() {
            return 0;
        }
        // SAFETY: the device has written the response.
        unsafe { ((self.buf.0 + RESP_OFF) as *const u32).read_volatile() }
    }

    fn resp_word(&self, i: u64) -> u32 {
        // SAFETY: inside the response area of our page.
        unsafe { ((self.buf.0 + RESP_OFF + 4 * i) as *const u32).read_volatile() }
    }

    /// Copy the rectangle from the frame buffer to the host resource and
    /// show it.
    fn flush(&mut self, x: u32, y: u32, w: u32, h: u32) -> bool {
        let off = (u64::from(y) * u64::from(self.width) + u64::from(x)) * 4;
        let rect = [x, y, w, h];
        let t = [rect[0], rect[1], rect[2], rect[3], off as u32, (off >> 32) as u32, RESOURCE, 0];
        let f = [rect[0], rect[1], rect[2], rect[3], RESOURCE, 0];
        self.cmd(CMD_TRANSFER_TO_HOST_2D, &t, 24) == RESP_OK_NODATA && self.cmd(CMD_RESOURCE_FLUSH, &f, 24) == RESP_OK_NODATA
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

fn answer(word: i64, cap: u64) {
    let _ = ipc::reply(REPLY, &Msg::new(word as u64), cap);
}

fn rect(m: &Msg) -> [u32; 4] {
    let mut r = [0u32; 4];
    for (i, v) in r.iter_mut().enumerate() {
        let mut b = [0u8; 4];
        b.copy_from_slice(&m.data[4 * i..4 * i + 4]);
        *v = u32::from_le_bytes(b);
    }
    r
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let Some(pci) = env::get(b"XERNEL_PCI_DEV").and_then(parse).filter(|&d| d < 32) else {
        fail("XERNEL_PCI_DEV fehlt");
    };
    if hw::pci_read(0, pci, 0, 0) != VIRTIO_GPU {
        fail("kein virtio-gpu an diesem PCI-Platz");
    }
    // Memory decoding and bus mastering: firmware does not always leave
    // them on (for modern virtio QEMU does not switch bus mastering on by
    // itself, as it does for legacy devices). Allowed because our IoMem cap
    // covers this device's BAR.
    let Ok(cmd_before) = hw::pci_command(0, pci, 0, hw::PCI_CMD_MEM | hw::PCI_CMD_BUS_MASTER) else {
        fail("PCI_COMMAND verweigert");
    };
    let t = match Transport::open(pci) {
        Ok(t) => t,
        Err(why) => fail(why),
    };
    // Least privilege, checked from inside: the page after our window must
    // be refused — our cap covers this device and nothing else.
    if hw::iomap(t.window.0 + t.window.1, 4096).is_ok() {
        fail("FEHLER: Speicher ausserhalb meines Geraets ist erreichbar");
    }
    if t.negotiate(0).is_none() {
        fail("Geraet lehnt die Merkmale ab");
    }
    let Some(q) = t.queue(0, 16) else {
        fail("keine Steuer-Warteschlange");
    };
    // Wait for the device on its interrupt (polling if there is none).
    let w = Waiter::attach(pci, Status::Mmio(t.isr), IRQ_NOTIF, IRQ_HANDLER);
    q.set_interrupts(w.line.is_some());
    t.driver_ok();
    let Ok(buf) = hw::dma_alloc(4096) else {
        fail("kein Speicher fuer Befehle");
    };
    let mut g = Gpu { q, w, buf, width: 0, height: 0 };

    // The first enabled scanout decides the size (QEMU: 1280x800 unless
    // xres/yres say otherwise).
    if g.cmd(CMD_GET_DISPLAY_INFO, &[], 24 + 16 * 24) != RESP_OK_DISPLAY_INFO {
        fail("GET_DISPLAY_INFO fehlgeschlagen");
    }
    let (w, h, enabled) = (g.resp_word(8), g.resp_word(9), g.resp_word(10));
    if enabled == 0 || w == 0 || h == 0 {
        fail("kein aktiver Bildschirm");
    }
    if u64::from(w) * u64::from(h) * 4 > MAX_FB_BYTES {
        fail("Bildschirm zu gross fuer einen Bildspeicher (8 MiB)");
    }
    g.width = w;
    g.height = h;
    let bytes = u64::from(w) * u64::from(h) * 4;
    let Ok(fb) = shm::alloc(bytes.div_ceil(4096), FB_SLOT) else {
        fail("Budget reicht nicht fuer den Bildspeicher");
    };
    let Ok(fb_phys) = hw::frame_phys(FB_SLOT) else {
        fail("FRAME_PHYS verweigert");
    };
    let ok = g.cmd(CMD_RESOURCE_CREATE_2D, &[RESOURCE, FORMAT_B8G8R8X8, w, h], 24) == RESP_OK_NODATA
        && g.cmd(CMD_RESOURCE_ATTACH_BACKING, &[RESOURCE, 1, fb_phys as u32, (fb_phys >> 32) as u32, bytes as u32, 0], 24)
            == RESP_OK_NODATA
        && g.cmd(CMD_SET_SCANOUT, &[0, 0, w, h, 0, RESOURCE], 24) == RESP_OK_NODATA
        && g.flush(0, 0, w, h);
    if !ok {
        fail("Bildspeicher laesst sich nicht anzeigen");
    }
    let _ = fb;

    if ipc::endpoint_new(SERVICE_EP).is_err() || names::register(NAMES, b"gpu", SERVICE_EP).is_err() {
        fail("Anmeldung beim Namensdienst fehlgeschlagen");
    }
    // One write, so the line does not interleave with other processes.
    let mut line = io::Line::new();
    line.str("[gpu] bereit als \"gpu\": PCI-Platz ");
    line.num(pci);
    line.str(", ");
    line.num(u64::from(w));
    line.str("x");
    line.num(u64::from(h));
    line.str(", Bus-Master ");
    line.str(if cmd_before as u64 & hw::PCI_CMD_BUS_MASTER == 0 { "eingeschaltet (war aus" } else { "an (war schon an" });
    line.str(", Befehlsregister vorher ");
    line.num(u64::from(cmd_before));
    line.str(")");
    line.str(", fremder Speicher verweigert, ");
    interrupt_note(&mut line, &g.w);
    line.print();

    let mut clients = [false; MAX_CLIENTS];
    let mut m = Msg::new(0);
    loop {
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        if ipc::recv_msg(SERVICE_EP, &mut m, SCRATCH, REPLY).is_err() {
            process::exit(1);
        }
        let b = m.badge as usize;
        if b == 0 {
            if m.word != gpu::OP_SESSION {
                answer(-err::EPERM, ipc::NO_CAP);
                continue;
            }
            let free = (gpu::FIRST_CLIENT_BADGE as usize..MAX_CLIENTS).find(|&b| !clients[b]);
            let Some(b) = free else {
                answer(-err::EMFILE, ipc::NO_CAP);
                continue;
            };
            let slot = CLIENT_SLOTS + b as u64;
            if ipc::mint(SERVICE_EP, slot, b as u64).is_err() {
                answer(-err::EIO, ipc::NO_CAP);
                continue;
            }
            clients[b] = true;
            answer(b as i64, slot);
            continue;
        }
        if b >= MAX_CLIENTS || !clients[b] {
            answer(-err::EPERM, ipc::NO_CAP);
            continue;
        }
        match m.word {
            gpu::OP_INFO => answer(((u64::from(w) << 32) | u64::from(h)) as i64, ipc::NO_CAP),
            gpu::OP_ATTACH_FRAME => answer(0, FB_SLOT),
            gpu::OP_FLUSH => {
                let [x, y, rw, rh] = rect(&m);
                let inside = rw > 0
                    && rh > 0
                    && x.checked_add(rw).is_some_and(|e| e <= w)
                    && y.checked_add(rh).is_some_and(|e| e <= h);
                let r = if !inside {
                    -err::EINVAL
                } else if g.flush(x, y, rw, rh) {
                    0
                } else {
                    -err::EIO
                };
                answer(r, ipc::NO_CAP);
            }
            _ => answer(-err::ENOSYS, ipc::NO_CAP),
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log("[gpu] interner Fehler (panic)\n");
    process::exit(134)
}
