#![no_std]
#![no_main]

//! virtio-sound driver — PCM output as a user-space service.
//!
//! It owns exactly one virtio-sound device (modern virtio-pci) and serves
//! its first output stream as `"snd"` over the protocol in `xstd::snd`.
//! Its authority is what its parent handed it:
//!
//! - slot 6: name-service cap, slot 7: Untyped budget (queues, the period
//!   ring, session frames);
//! - slot 8: an `IoMem` cap covering **only this device's register window**
//!   (derived with `IOMEM_DERIVE`);
//! - environment `XERNEL_PCI_DEV=<n>`: which PCI slot on bus 0 is ours.
//!
//! Playback: the stream is set to S16 stereo (mono if that is all there
//! is) at 48 or 44.1 kHz. Samples go into a ring of [`PERIODS`] buffers of
//! [`PERIOD`] bytes; each full period is handed to the device on the TX
//! queue, which gives it back once it has been played. While periods are
//! out, the next ones are filled — no gaps as long as the client keeps
//! writing. The driver sleeps on the device's interrupt until a period
//! comes back (since 0.53; polling where no interrupt can be attached).

use xdriver::irq::{Status, Waiter};
use xdriver::virtio::{Queue, Transport};
use xstd::hw;
use xstd::ipc::{self, Msg};
use xstd::snd::{self, FRAME_BYTES};
use xstd::vfs::err;
use xstd::{env, io, names, process, shm, time};

const NAMES: u64 = 6;
const SERVICE_EP: u64 = 9;
const SCRATCH: u64 = 10;
const REPLY: u64 = 11;
const CLIENT_SLOTS: u64 = 16;
const MAX_CLIENTS: usize = 4;
/// Notification and `IrqHandler` cap of the device interrupt (0.53).
const IRQ_NOTIF: u64 = 12;
const IRQ_HANDLER: u64 = 13;

const VIRTIO_SND: u32 = 0x1059_1af4;

// Queues (virtio 1.2, 5.14.2).
const Q_CONTROL: u16 = 0;
const Q_TX: u16 = 2;

// Request codes and status (5.14.6).
const R_PCM_INFO: u32 = 0x0100;
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_START: u32 = 0x0104;
const R_PCM_STOP: u32 = 0x0105;
const S_OK: u32 = 0x8000;
const D_OUTPUT: u8 = 0;
const FMT_S16: u8 = 5;
const RATE_44100: u8 = 6;
const RATE_48000: u8 = 7;
/// One `virtio_snd_pcm_info`.
const INFO_SIZE: u32 = 32;
const MAX_STREAMS: u32 = 16;

/// Bytes per period (~21 ms of 48 kHz stereo) and periods in the ring.
const PERIOD: usize = 4096;
const PERIODS: usize = 8;

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

fn fail(why: &str) -> ! {
    log("[snd] ");
    log(why);
    log(" — Ende\n");
    process::exit(1)
}

fn now_ms() -> u64 {
    time::monotonic_ns().unwrap_or(0) / 1_000_000
}

struct Snd {
    ctl: Queue,
    tx: Queue,
    w: Waiter,
    /// Control request (offset 0) and response (offset 2048).
    cmd: (u64, u64),
    /// Per period: the xfer header (stream id) at 16*k, the status at
    /// 1024 + 16*k.
    xfer: (u64, u64),
    ring: (u64, u64),
    stream: u32,
    /// Bytes per second, to bound how long a drain may take.
    bytes_per_s: u64,
    /// Head of the chain carrying period k, while the device has it.
    out: [Option<u16>; PERIODS],
    /// The period being filled and how far.
    next: usize,
    fill: usize,
    running: bool,
}

const RESP_OFF: u64 = 2048;

impl Snd {
    /// One control request (`words`), its response written to the second
    /// half of the page. Returns the status word.
    fn ctl(&mut self, words: &[u32], resp_len: u32) -> u32 {
        // SAFETY: the command page is ours; requests are a few words.
        unsafe {
            let p = self.cmd.0 as *mut u32;
            for (i, &w) in words.iter().enumerate() {
                p.add(i).write_volatile(w);
            }
            ((self.cmd.0 + RESP_OFF) as *mut u32).write_volatile(0);
        }
        let chain = [(self.cmd.1, 4 * words.len() as u32, false), (self.cmd.1 + RESP_OFF, resp_len, true)];
        if self.ctl.submit_wait(&chain, &mut self.w).is_none() {
            return 0;
        }
        // SAFETY: the device has written the response.
        unsafe { ((self.cmd.0 + RESP_OFF) as *const u32).read_volatile() }
    }

    fn resp_byte(&self, off: u64) -> u8 {
        // SAFETY: inside the response half of our page.
        unsafe { ((self.cmd.0 + RESP_OFF + off) as *const u8).read_volatile() }
    }

    fn resp_u64(&self, off: u64) -> u64 {
        (0..8).fold(0, |v, i| v | u64::from(self.resp_byte(off + i)) << (8 * i))
    }

    /// Take back every period the device has played.
    fn reap(&mut self) {
        while let Some((head, _)) = self.tx.poll() {
            if let Some(k) = self.out.iter().position(|&h| h == Some(head)) {
                self.out[k] = None;
            }
        }
    }

    /// Hand the period being filled to the device and move on.
    fn submit_current(&mut self) -> bool {
        let k = self.next;
        let len = self.fill as u32;
        let (hdr, st) = (self.xfer.1 + 16 * k as u64, self.xfer.1 + 1024 + 16 * k as u64);
        // SAFETY: header k lies in our xfer page.
        unsafe { ((self.xfer.0 + 16 * k as u64) as *mut u32).write_volatile(self.stream) };
        let chain = [(hdr, 4, false), (self.ring.1 + (k * PERIOD) as u64, len, false), (st, 8, true)];
        let Some(head) = self.tx.submit(&chain) else {
            return false;
        };
        self.out[k] = Some(head);
        self.next = (k + 1) % PERIODS;
        self.fill = 0;
        // Start once two periods are out (or on drain): enough to bridge
        // the time until the next write.
        if !self.running && self.out.iter().filter(|o| o.is_some()).count() >= 2 {
            self.start();
        }
        true
    }

    fn start(&mut self) {
        if !self.running && self.ctl(&[R_PCM_START, self.stream], 4) == S_OK {
            self.running = true;
        }
    }

    /// Wait until period `next` is free again; false on timeout.
    fn wait_free(&mut self) -> bool {
        let deadline = now_ms() + 2000;
        loop {
            self.reap();
            if self.out[self.next].is_none() {
                return true;
            }
            let now = now_ms();
            if now > deadline {
                return false;
            }
            self.w.wait((deadline - now) * 1_000_000);
        }
    }

    fn write(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            if self.fill == 0 && !self.wait_free() {
                return false;
            }
            let k = self.next;
            let n = data.len().min(PERIOD - self.fill);
            // SAFETY: period k of the ring, bytes [fill, fill + n).
            let dst = unsafe { core::slice::from_raw_parts_mut((self.ring.0 + (k * PERIOD + self.fill) as u64) as *mut u8, n) };
            dst.copy_from_slice(&data[..n]);
            self.fill += n;
            data = &data[n..];
            if self.fill == PERIOD && !self.submit_current() {
                return false;
            }
        }
        true
    }

    /// Play out what is queued, then stop the stream.
    fn drain(&mut self) -> bool {
        if self.fill > 0 && !self.submit_current() {
            return false;
        }
        if self.out.iter().any(Option::is_some) {
            self.start();
        }
        let queued = (PERIODS * PERIOD) as u64;
        let deadline = now_ms() + 2000 + queued * 1000 / self.bytes_per_s.max(1);
        loop {
            self.reap();
            if self.out.iter().all(Option::is_none) {
                break;
            }
            let now = now_ms();
            if now > deadline {
                return false;
            }
            self.w.wait((deadline - now) * 1_000_000);
        }
        if self.running {
            self.running = false;
            return self.ctl(&[R_PCM_STOP, self.stream], 4) == S_OK;
        }
        true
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

fn arg(m: &Msg) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&m.data[..8]);
    u64::from_le_bytes(a)
}

fn frame_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64
}

fn badge_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64 + 1
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let Some(pci) = env::get(b"XERNEL_PCI_DEV").and_then(parse).filter(|&d| d < 32) else {
        fail("XERNEL_PCI_DEV fehlt");
    };
    if hw::pci_read(0, pci, 0, 0) != VIRTIO_SND {
        fail("kein virtio-sound an diesem PCI-Platz");
    }
    if hw::pci_command(0, pci, 0, hw::PCI_CMD_MEM | hw::PCI_CMD_BUS_MASTER).is_err() {
        fail("PCI_COMMAND verweigert");
    }
    let t = match Transport::open(pci) {
        Ok(t) => t,
        Err(why) => fail(why),
    };
    // Least privilege, checked from inside: the page after our window must
    // be refused.
    if hw::iomap(t.window.0 + t.window.1, 4096).is_ok() {
        fail("FEHLER: Speicher ausserhalb meines Geraets ist erreichbar");
    }
    if t.negotiate(0).is_none() {
        fail("Geraet lehnt die Merkmale ab");
    }
    let (Some(ctl), Some(tx)) = (t.queue(Q_CONTROL, 8), t.queue(Q_TX, 32)) else {
        fail("Warteschlangen fehlen");
    };
    // Sleep on the device's interrupt while periods play (polling if
    // there is none).
    let w = Waiter::attach(pci, Status::Mmio(t.isr), IRQ_NOTIF, IRQ_HANDLER);
    ctl.set_interrupts(w.line.is_some());
    tx.set_interrupts(w.line.is_some());
    t.driver_ok();
    // SAFETY: the device configuration: jacks, streams, chmaps (u32 each).
    let streams = unsafe { ((t.device_cfg + 4) as *const u32).read_volatile() }.min(MAX_STREAMS);
    let (Ok(cmd), Ok(xfer), Ok(ring)) = (hw::dma_alloc(4096), hw::dma_alloc(4096), hw::dma_alloc((PERIODS * PERIOD) as u64)) else {
        fail("kein Speicher fuer Puffer");
    };
    let mut s = Snd { ctl, tx, w, cmd, xfer, ring, stream: 0, bytes_per_s: 0, out: [None; PERIODS], next: 0, fill: 0, running: false };

    // The first output stream that can do S16 at 48 or 44.1 kHz.
    if streams == 0 || s.ctl(&[R_PCM_INFO, 0, streams, INFO_SIZE], 4 + streams * INFO_SIZE) != S_OK {
        fail("PCM_INFO fehlgeschlagen");
    }
    let mut chosen = None;
    for i in 0..u64::from(streams) {
        let at = 4 + i * u64::from(INFO_SIZE);
        let (formats, rates) = (s.resp_u64(at + 8), s.resp_u64(at + 16));
        let (dir, ch_min, ch_max) = (s.resp_byte(at + 24), s.resp_byte(at + 25), s.resp_byte(at + 26));
        if dir != D_OUTPUT || formats & (1 << FMT_S16) == 0 {
            continue;
        }
        let rate = if rates & (1 << RATE_48000) != 0 {
            (RATE_48000, 48_000u32)
        } else if rates & (1 << RATE_44100) != 0 {
            (RATE_44100, 44_100u32)
        } else {
            continue;
        };
        let channels = if (ch_min..=ch_max).contains(&2) { 2 } else { ch_min.max(1) };
        chosen = Some((i as u32, rate, channels));
        break;
    }
    let Some((stream, (rate_code, rate), channels)) = chosen else {
        fail("kein Ausgabe-Stream mit S16 bei 48/44,1 kHz");
    };
    s.stream = stream;
    s.bytes_per_s = u64::from(rate) * u64::from(channels) * 2;
    let params = [
        R_PCM_SET_PARAMS,
        stream,
        (PERIODS * PERIOD) as u32,
        PERIOD as u32,
        0,
        u32::from(channels) | u32::from(FMT_S16) << 8 | u32::from(rate_code) << 16,
    ];
    if s.ctl(&params, 4) != S_OK || s.ctl(&[R_PCM_PREPARE, stream], 4) != S_OK {
        fail("Stream laesst sich nicht einrichten");
    }

    if ipc::endpoint_new(SERVICE_EP).is_err() || names::register(NAMES, b"snd", SERVICE_EP).is_err() {
        fail("Anmeldung beim Namensdienst fehlgeschlagen");
    }
    let mut line = io::Line::new();
    line.str("[snd] bereit als \"snd\": PCI-Platz ").num(pci).str(", Stream ").num(u64::from(stream));
    line.str(" von ").num(u64::from(streams)).str(", S16 ").num(u64::from(channels)).str(" Kanaele ");
    line.num(u64::from(rate)).str(" Hz, ").num(PERIODS as u64).str(" Perioden zu ").num(PERIOD as u64);
    line.str(" Bytes, fremder Speicher verweigert, ");
    match s.w.line {
        Some(l) => line.str("Interrupt ").num(u64::from(l)).str("\n"),
        None => line.str("ohne Interrupt (Abfrage)\n"),
    };
    line.print();

    let info = (u64::from(rate) << 16) | (u64::from(channels) << 8) | 16;
    let mut clients: [u64; MAX_CLIENTS] = [0; MAX_CLIENTS];
    let mut m = Msg::new(0);
    loop {
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        if ipc::recv_msg(SERVICE_EP, &mut m, SCRATCH, REPLY).is_err() {
            process::exit(1);
        }
        let b = m.badge as usize;
        if b == 0 {
            if m.word != snd::OP_SESSION {
                answer(-err::EPERM, ipc::NO_CAP);
                continue;
            }
            let free = (snd::FIRST_CLIENT_BADGE as usize..MAX_CLIENTS).find(|&b| clients[b] == 0);
            let Some(b) = free else {
                answer(-err::EMFILE, ipc::NO_CAP);
                continue;
            };
            if ipc::mint(SERVICE_EP, badge_slot(b), b as u64).is_err() {
                answer(-err::EIO, ipc::NO_CAP);
                continue;
            }
            match shm::alloc(snd::FRAME_PAGES, frame_slot(b)) {
                Ok(va) => {
                    clients[b] = va;
                    answer(b as i64, badge_slot(b));
                }
                Err(_) => {
                    let _ = ipc::cap_delete(badge_slot(b));
                    answer(-err::ENOMEM, ipc::NO_CAP);
                }
            }
            continue;
        }
        if b >= MAX_CLIENTS || clients[b] == 0 {
            answer(-err::EPERM, ipc::NO_CAP);
            continue;
        }
        let r = match m.word {
            snd::OP_INFO => info as i64,
            snd::OP_ATTACH_FRAME => {
                answer(0, frame_slot(b));
                continue;
            }
            snd::OP_WRITE => {
                let len = arg(&m);
                if len > FRAME_BYTES as u64 || len % (2 * u64::from(channels)) != 0 {
                    -err::EINVAL
                } else {
                    // SAFETY: the session frame is mapped for good and
                    // FRAME_BYTES long.
                    let data = unsafe { core::slice::from_raw_parts(clients[b] as *const u8, len as usize) };
                    if s.write(data) {
                        len as i64
                    } else {
                        -err::EIO
                    }
                }
            }
            snd::OP_DRAIN => {
                if s.drain() {
                    // How the driver waited: on interrupts, not by polling.
                    let mut l = io::Line::new();
                    l.str("[snd] Ausgabe beendet: ").num(s.w.interrupts).str(" Interrupts, ");
                    l.num(s.w.idle).str(" Wartezeiten ohne Interrupt\n").print();
                    0
                } else {
                    -err::EIO
                }
            }
            _ => -err::ENOSYS,
        };
        answer(r, ipc::NO_CAP);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log("[snd] interner Fehler (panic)\n");
    process::exit(134)
}
