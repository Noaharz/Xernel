#![no_std]
#![no_main]

//! Network server: virtio-net driver + Ethernet/ARP/IPv4/ICMP/UDP(DHCP)/TCP,
//! served as `"net"` over the socket protocol in `xstd::net`.
//!
//! Authority, all handed in by the parent: slot 6 name service, slot 7
//! budget, slot 8 an `IoPort` cap for **this NIC's registers only**, and
//! `XERNEL_PCI_DEV=<n>` naming the device.
//!
//! One loop does everything: take received frames off the RX ring, run the
//! TCP timers (ARP retries, SYN and data retransmission, receive timeouts),
//! then wait up to a millisecond for a request. Requests that must wait for
//! the network keep their reply cap in a per-socket slot and are answered
//! when the event happens — the server never blocks on one client.
//! No interrupts yet: the NIC is polled.

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use xstd::hw;
use xstd::ipc::{self, Msg};
use xstd::net::{self, err as nerr, FRAME_BYTES};
use xstd::vfs::err;
use xstd::{env, io, names, process, shm, time};

#[global_allocator]
static HEAP: xstd::heap::Heap = xstd::heap::Heap;

const NAMES: u64 = 6;
const SERVICE_EP: u64 = 9;
const SCRATCH: u64 = 10;
const REPLY: u64 = 11;
/// Kept reply caps of waiting calls: one per socket.
const PEND_SLOTS: u64 = 12;
const MAX_SOCKS: usize = 16;
const CLIENT_SLOTS: u64 = 32;
const MAX_CLIENTS: usize = 8;

const VIO_DEVICE_FEATURES: u16 = 0x00;
const VIO_GUEST_FEATURES: u16 = 0x04;
const VIO_QUEUE_PFN: u16 = 0x08;
const VIO_QUEUE_SIZE: u16 = 0x0C;
const VIO_QUEUE_SELECT: u16 = 0x0E;
const VIO_QUEUE_NOTIFY: u16 = 0x10;
const VIO_STATUS: u16 = 0x12;
const VIO_CONFIG: u16 = 0x14;
const REG_SPAN: u16 = 0x40;
const DESC_WRITE: u16 = 2;
const HDR: usize = 10; // legacy virtio_net_hdr
const BUF: u64 = 2048;
const NRX: u16 = 8;

const MSS: usize = 1460;
const RX_CAP: usize = 64 * 1024;
const RTO_MS: u64 = 400;
const MAX_TRIES: u32 = 8;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

fn log_u64(mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let _ = io::write(io::STDOUT, &buf[i..]);
}

fn log_ip(ip: [u8; 4]) {
    for (i, b) in ip.iter().enumerate() {
        if i > 0 {
            log(".");
        }
        log_u64(u64::from(*b));
    }
}

fn now_ms() -> u64 {
    time::monotonic_ns().unwrap_or(0) / 1_000_000
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum = 0u32;
    for p in parts {
        let mut i = 0;
        while i + 1 < p.len() {
            sum += u32::from(u16::from_be_bytes([p[i], p[i + 1]]));
            i += 2;
        }
        if i < p.len() {
            sum += u32::from(p[i]) << 8;
        }
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

// ------------------------------------------------------------------- the NIC

struct Vq {
    desc: u64,
    avail: u64,
    used: u64,
    n: u16,
    next_avail: u16,
    seen_used: u16,
}

impl Vq {
    fn setup(io: u16, idx: u16) -> Option<Self> {
        hw::port_out(io + VIO_QUEUE_SELECT, 2, u32::from(idx)).ok()?;
        let n = hw::port_in(io + VIO_QUEUE_SIZE, 2).ok()? as u16;
        if n < NRX {
            return None;
        }
        let d = 16 * u64::from(n);
        let used_off = (d + 6 + 2 * u64::from(n) + 4095) & !4095;
        let (va, pa) = hw::dma_alloc(used_off + 6 + 8 * u64::from(n)).ok()?;
        hw::port_out(io + VIO_QUEUE_PFN, 4, (pa >> 12) as u32).ok()?;
        Some(Self { desc: va, avail: va + d, used: va + used_off, n, next_avail: 0, seen_used: 0 })
    }

    fn set_desc(&self, i: u16, addr: u64, len: u32, flags: u16) {
        let p = self.desc + 16 * u64::from(i);
        // SAFETY: descriptor i < n in our queue memory.
        unsafe {
            (p as *mut u64).write_volatile(addr);
            ((p + 8) as *mut u32).write_volatile(len);
            ((p + 12) as *mut u16).write_volatile(flags);
            ((p + 14) as *mut u16).write_volatile(0);
        }
    }

    fn publish(&mut self, head: u16) {
        // SAFETY: avail ring in our queue memory.
        unsafe {
            let slot = u64::from(self.next_avail % self.n);
            ((self.avail + 4 + 2 * slot) as *mut u16).write_volatile(head);
            self.next_avail = self.next_avail.wrapping_add(1);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            ((self.avail + 2) as *mut u16).write_volatile(self.next_avail);
        }
    }

    fn used_idx(&self) -> u16 {
        // SAFETY: used ring header in our queue memory.
        let v = unsafe { ((self.used + 2) as *const u16).read_volatile() };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        v
    }

    /// Next completed `(descriptor id, length)`, if any.
    fn pop(&mut self) -> Option<(u16, u32)> {
        if self.used_idx() == self.seen_used {
            return None;
        }
        let e = self.used + 4 + 8 * u64::from(self.seen_used % self.n);
        self.seen_used = self.seen_used.wrapping_add(1);
        // SAFETY: used element in our queue memory.
        unsafe { Some(((e as *const u32).read_volatile() as u16, ((e + 4) as *const u32).read_volatile())) }
    }
}

struct Nic {
    io: u16,
    mac: [u8; 6],
    rx: Vq,
    tx: Vq,
    rx_buf: (u64, u64),
    tx_buf: (u64, u64),
}

impl Nic {
    fn init(io: u16) -> Option<Self> {
        let out = |off: u16, size: u64, v: u32| hw::port_out(io + off, size, v).ok();
        out(VIO_STATUS, 1, 0)?;
        out(VIO_STATUS, 1, 1)?;
        out(VIO_STATUS, 1, 3)?;
        let _ = hw::port_in(io + VIO_DEVICE_FEATURES, 4).ok()?;
        out(VIO_GUEST_FEATURES, 4, 0)?; // no offloads: plain 10-byte header
        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = hw::port_in(io + VIO_CONFIG + i as u16, 1).ok()? as u8;
        }
        let rx = Vq::setup(io, 0)?;
        let tx = Vq::setup(io, 1)?;
        let rx_buf = hw::dma_alloc(BUF * u64::from(NRX)).ok()?;
        let tx_buf = hw::dma_alloc(BUF).ok()?;
        out(VIO_STATUS, 1, 7)?;
        let mut nic = Self { io, mac, rx, tx, rx_buf, tx_buf };
        for i in 0..NRX {
            nic.rx.set_desc(i, rx_buf.1 + BUF * u64::from(i), BUF as u32, DESC_WRITE);
            nic.rx.publish(i);
        }
        out(VIO_QUEUE_NOTIFY, 2, 0)?;
        Some(nic)
    }

    /// Hand one received frame (without the virtio header) to `f`, then give
    /// the buffer back to the device. Returns false when nothing was waiting.
    fn recv(&mut self, f: &mut impl FnMut(&[u8])) -> bool {
        let Some((id, len)) = self.rx.pop() else {
            return false;
        };
        let id = id % NRX;
        let len = (len as usize).min(BUF as usize);
        if len > HDR {
            // SAFETY: the device filled `len` bytes of buffer `id`.
            let frame = unsafe { core::slice::from_raw_parts((self.rx_buf.0 + BUF * u64::from(id) + HDR as u64) as *const u8, len - HDR) };
            f(frame);
        }
        self.rx.publish(id);
        let _ = hw::port_out(self.io + VIO_QUEUE_NOTIFY, 2, 0);
        true
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        let len = frame.len().min(BUF as usize - HDR);
        // SAFETY: tx buffer is BUF bytes of our DMA memory.
        unsafe {
            core::ptr::write_bytes(self.tx_buf.0 as *mut u8, 0, HDR);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), (self.tx_buf.0 + HDR as u64) as *mut u8, len);
        }
        self.tx.set_desc(0, self.tx_buf.1, (HDR + len) as u32, 0);
        self.tx.publish(0);
        if hw::port_out(self.io + VIO_QUEUE_NOTIFY, 2, 1).is_err() {
            return false;
        }
        for _ in 0..1_000_000u32 {
            if self.tx.pop().is_some() {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }
}

// --------------------------------------------------------------- the stack

#[derive(Clone, Copy, PartialEq, Eq)]
enum St {
    Free,
    Fresh,
    Arp,
    SynSent,
    Est,
    FinWait,
    Closed,
}

#[derive(Clone, Copy)]
struct Pend {
    op: u64,
    deadline: u64,
    max: usize,
    len: usize,
}

struct Sock {
    st: St,
    owner: usize,
    lport: u16,
    rip: [u8; 4],
    rport: u16,
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    peer_wnd: u32,
    /// Bytes sent or to be sent, not yet acknowledged (from `snd_una`).
    unacked: Vec<u8>,
    rx: VecDeque<u8>,
    /// Segments that arrived ahead of a hole, by sequence number.
    ooo: Vec<(u32, Vec<u8>)>,
    fin_in: bool,
    fin_out: bool,
    fin_acked: bool,
    dupacks: u32,
    error: i64,
    timer: u64,
    tries: u32,
    pend: Option<Pend>,
}

impl Sock {
    fn new() -> Self {
        Self {
            st: St::Free,
            owner: 0,
            lport: 0,
            rip: [0; 4],
            rport: 0,
            snd_una: 0,
            snd_nxt: 0,
            rcv_nxt: 0,
            peer_wnd: 0,
            unacked: Vec::new(),
            rx: VecDeque::new(),
            ooo: Vec::new(),
            fin_in: false,
            fin_out: false,
            fin_acked: false,
            dupacks: 0,
            error: 0,
            timer: 0,
            tries: 0,
            pend: None,
        }
    }
}

struct Stack {
    nic: Nic,
    ip: [u8; 4],
    mask: [u8; 4],
    gw: [u8; 4],
    arp: Vec<([u8; 4], [u8; 6])>,
    ip_id: u16,
    next_port: u16,
    socks: Vec<Sock>,
    frames: [u64; MAX_CLIENTS],
    /// The last DHCP reply seen (only used while configuring).
    dhcp: Option<Vec<u8>>,
    /// Fault injection for tests (`XERNEL_NET_DROP=n`): lose every n-th TCP
    /// segment carrying data, in each direction. 0 = off.
    drop_every: u32,
    tx_data: u32,
    rx_data: u32,
    retransmits: u64,
}

fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

impl Stack {
    fn mac_of(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        self.arp.iter().find(|e| e.0 == ip).map(|e| e.1)
    }

    fn next_hop(&self, ip: [u8; 4]) -> [u8; 4] {
        let same = (0..4).all(|i| ip[i] & self.mask[i] == self.ip[i] & self.mask[i]);
        if same {
            ip
        } else {
            self.gw
        }
    }

    fn learn(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        if let Some(e) = self.arp.iter_mut().find(|e| e.0 == ip) {
            e.1 = mac;
        } else {
            self.arp.push((ip, mac));
        }
    }

    fn eth(&mut self, dst: [u8; 6], ty: u16, payload: &[u8]) -> bool {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&self.nic.mac);
        f.extend_from_slice(&ty.to_be_bytes());
        f.extend_from_slice(payload);
        self.nic.send(&f)
    }

    fn arp_send(&mut self, op: u16, tmac: [u8; 6], tip: [u8; 4], dst: [u8; 6]) {
        let mut a = vec![0u8, 1, 8, 0, 6, 4];
        a.extend_from_slice(&op.to_be_bytes());
        a.extend_from_slice(&self.nic.mac);
        a.extend_from_slice(&self.ip);
        a.extend_from_slice(&tmac);
        a.extend_from_slice(&tip);
        self.eth(dst, 0x0806, &a);
    }

    fn ip_send_to(&mut self, mac: [u8; 6], src: [u8; 4], dst: [u8; 4], proto: u8, payload: &[u8]) -> bool {
        let total = 20 + payload.len();
        let mut p = vec![0u8; 20];
        p[0] = 0x45;
        p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        self.ip_id = self.ip_id.wrapping_add(1);
        p[4..6].copy_from_slice(&self.ip_id.to_be_bytes());
        p[6] = 0x40; // don't fragment
        p[8] = 64;
        p[9] = proto;
        p[12..16].copy_from_slice(&src);
        p[16..20].copy_from_slice(&dst);
        let c = checksum(&[&p]);
        p[10..12].copy_from_slice(&c.to_be_bytes());
        p.extend_from_slice(payload);
        self.eth(mac, 0x0800, &p)
    }

    fn ip_send(&mut self, dst: [u8; 4], proto: u8, payload: &[u8]) -> bool {
        match self.mac_of(self.next_hop(dst)) {
            Some(mac) => self.ip_send_to(mac, self.ip, dst, proto, payload),
            None => false,
        }
    }

    fn tcp_segment(&mut self, i: usize, flags: u8, seq: u32, data: &[u8]) {
        let s = &self.socks[i];
        let wnd = (RX_CAP - s.rx.len()).min(0xFFFF) as u16;
        let mut t = vec![0u8; 20];
        t[0..2].copy_from_slice(&s.lport.to_be_bytes());
        t[2..4].copy_from_slice(&s.rport.to_be_bytes());
        t[4..8].copy_from_slice(&seq.to_be_bytes());
        t[8..12].copy_from_slice(&s.rcv_nxt.to_be_bytes());
        t[12] = 5 << 4;
        t[13] = flags | if flags & TCP_SYN == 0 { TCP_ACK } else { 0 };
        t[14..16].copy_from_slice(&wnd.to_be_bytes());
        t.extend_from_slice(data);
        let rip = s.rip;
        if !data.is_empty() && self.drop_every != 0 {
            self.tx_data += 1;
            if self.tx_data % self.drop_every == 0 {
                return; // "lost on the wire"
            }
        }
        let pseudo = [&self.ip[..], &rip[..], &[0, 6], &(t.len() as u16).to_be_bytes()[..]].concat();
        let c = checksum(&[&pseudo, &t]);
        t[16..18].copy_from_slice(&c.to_be_bytes());
        self.ip_send(rip, 6, &t);
    }

    /// Send what the window allows from `snd_nxt` on.
    fn push(&mut self, i: usize) {
        loop {
            let s = &self.socks[i];
            let off = s.snd_nxt.wrapping_sub(s.snd_una) as usize;
            let in_flight = off;
            let wnd = (s.peer_wnd as usize).clamp(MSS, 8 * MSS);
            if off >= s.unacked.len() || in_flight >= wnd {
                break;
            }
            let n = (s.unacked.len() - off).min(MSS).min(wnd - in_flight);
            let data = s.unacked[off..off + n].to_vec();
            let seq = s.snd_nxt;
            self.tcp_segment(i, TCP_PSH, seq, &data);
            self.socks[i].snd_nxt = seq.wrapping_add(n as u32);
        }
        if self.socks[i].fin_out && !self.socks[i].fin_acked && self.socks[i].snd_nxt.wrapping_sub(self.socks[i].snd_una) as usize == self.socks[i].unacked.len() {
            let seq = self.socks[i].snd_nxt;
            self.tcp_segment(i, TCP_FIN, seq, &[]);
            self.socks[i].snd_nxt = seq.wrapping_add(1);
        }
    }

    /// Resend only the oldest unacknowledged segment (RFC 6298 on timeout,
    /// RFC 5681 fast retransmit on three duplicate ACKs).
    fn retransmit_first(&mut self, i: usize) {
        let s = &self.socks[i];
        let seq = s.snd_una;
        if s.unacked.is_empty() {
            if s.fin_out && !s.fin_acked {
                self.tcp_segment(i, TCP_FIN, seq, &[]);
            }
        } else {
            let data = s.unacked[..s.unacked.len().min(MSS)].to_vec();
            self.tcp_segment(i, TCP_PSH, seq, &data);
        }
        self.retransmits += 1;
    }

    fn start_syn(&mut self, i: usize) {
        let iss = (now_ms() as u32).wrapping_mul(2_654_435_761) ^ u32::from(self.socks[i].lport);
        let s = &mut self.socks[i];
        s.snd_una = iss;
        s.snd_nxt = iss.wrapping_add(1);
        s.st = St::SynSent;
        s.tries = 0;
        s.timer = now_ms() + RTO_MS * 2;
        self.tcp_segment(i, TCP_SYN, iss, &[]);
    }

    /// Answer the waiting call on socket `i` (if any) with `word`.
    fn complete(&mut self, i: usize, word: i64) {
        if self.socks[i].pend.take().is_some() {
            let _ = ipc::reply(PEND_SLOTS + i as u64, &Msg::new(word as u64), ipc::NO_CAP);
            let _ = ipc::cap_delete(PEND_SLOTS + i as u64);
        }
    }

    fn fail(&mut self, i: usize, e: i64) {
        self.socks[i].error = e;
        self.socks[i].st = St::Closed;
        self.complete(i, -e);
    }

    /// Try to satisfy a waiting RECV on socket `i`.
    fn try_recv(&mut self, i: usize) {
        let Some(p) = self.socks[i].pend else {
            return;
        };
        if p.op != net::OP_RECV {
            return;
        }
        let s = &mut self.socks[i];
        if !s.rx.is_empty() {
            let n = p.max.min(s.rx.len()).min(FRAME_BYTES);
            let frame = self.frames[s.owner];
            // SAFETY: the owner's frame is FRAME_BYTES long and mapped.
            let out = unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, FRAME_BYTES) };
            for (k, b) in s.rx.drain(..n).enumerate() {
                out[k] = b;
            }
            self.complete(i, n as i64);
            // The window opened: tell the peer.
            let seq = self.socks[i].snd_nxt;
            self.tcp_segment(i, 0, seq, &[]);
        } else if s.fin_in {
            self.complete(i, 0);
        } else if s.error != 0 {
            let e = s.error;
            self.complete(i, -e);
        }
    }

    fn tcp_input(&mut self, src: [u8; 4], t: &[u8]) {
        if t.len() < 20 {
            return;
        }
        let (sport, dport) = (be16(t, 0), be16(t, 2));
        let (seq, ack) = (be32(t, 4), be32(t, 8));
        let off = usize::from(t[12] >> 4) * 4;
        let flags = t[13];
        let wnd = u32::from(be16(t, 14));
        if off < 20 || off > t.len() {
            return;
        }
        let data = &t[off..];
        if !data.is_empty() && self.drop_every != 0 {
            self.rx_data += 1;
            if self.rx_data % self.drop_every == 0 {
                return;
            }
        }
        let Some(i) = self.socks.iter().position(|s| {
            !matches!(s.st, St::Free | St::Fresh | St::Arp) && s.lport == dport && s.rport == sport && s.rip == src
        }) else {
            return;
        };
        if flags & TCP_RST != 0 {
            let e = if self.socks[i].st == St::SynSent { nerr::ECONNREFUSED } else { nerr::ECONNRESET };
            if self.socks[i].st == St::FinWait {
                self.socks[i].st = St::Free;
            } else {
                self.fail(i, e);
            }
            return;
        }
        if self.socks[i].st == St::SynSent {
            if flags & (TCP_SYN | TCP_ACK) == TCP_SYN | TCP_ACK && ack == self.socks[i].snd_nxt {
                let s = &mut self.socks[i];
                s.rcv_nxt = seq.wrapping_add(1);
                s.snd_una = ack;
                s.peer_wnd = wnd;
                s.st = St::Est;
                s.tries = 0;
                self.tcp_segment(i, 0, ack, &[]);
                self.complete(i, 0);
            }
            return;
        }
        let s = &mut self.socks[i];
        if flags & TCP_ACK != 0 && seq_lt(s.snd_una, ack) && !seq_lt(s.snd_nxt, ack) {
            let n = ack.wrapping_sub(s.snd_una) as usize;
            if s.fin_out && n > s.unacked.len() {
                s.fin_acked = true;
            }
            let drop = n.min(s.unacked.len());
            s.unacked.drain(..drop);
            s.snd_una = ack;
            s.tries = 0;
            s.dupacks = 0;
            s.timer = now_ms() + RTO_MS;
            s.peer_wnd = wnd;
            if s.unacked.is_empty() {
                if let Some(p) = s.pend.filter(|p| p.op == net::OP_SEND) {
                    self.complete(i, p.len as i64);
                }
            }
        } else if flags & TCP_ACK != 0 {
            s.peer_wnd = wnd;
            if ack == s.snd_una && s.snd_una != s.snd_nxt && data.is_empty() {
                s.dupacks += 1;
                if s.dupacks == 3 {
                    self.retransmit_first(i);
                }
            }
        }
        let s = &mut self.socks[i];
        let mut ack_needed = false;
        if !data.is_empty() {
            ack_needed = true;
            if seq == s.rcv_nxt && !s.fin_in {
                let take = data.len().min(RX_CAP - s.rx.len());
                s.rx.extend(&data[..take]);
                s.rcv_nxt = s.rcv_nxt.wrapping_add(take as u32);
                // The hole may be filled: take whatever now lines up.
                while let Some(k) = s.ooo.iter().position(|(q, d)| !seq_lt(s.rcv_nxt, *q) && seq_lt(s.rcv_nxt, q.wrapping_add(d.len() as u32))) {
                    let (q, d) = s.ooo.swap_remove(k);
                    let skip = s.rcv_nxt.wrapping_sub(q) as usize;
                    let take = (d.len() - skip).min(RX_CAP - s.rx.len());
                    s.rx.extend(&d[skip..skip + take]);
                    s.rcv_nxt = s.rcv_nxt.wrapping_add(take as u32);
                }
                let nxt = s.rcv_nxt;
                s.ooo.retain(|(q, d)| seq_lt(nxt, q.wrapping_add(d.len() as u32)));
            } else if seq_lt(s.rcv_nxt, seq)
                && (seq.wrapping_sub(s.rcv_nxt) as usize) + data.len() <= RX_CAP - s.rx.len()
                && s.ooo.len() < 64
                && !s.ooo.iter().any(|(q, _)| *q == seq)
            {
                s.ooo.push((seq, data.to_vec()));
            }
        }
        if flags & TCP_FIN != 0 && seq.wrapping_add(data.len() as u32) == s.rcv_nxt && !s.fin_in {
            s.rcv_nxt = s.rcv_nxt.wrapping_add(1);
            s.fin_in = true;
            ack_needed = true;
        }
        if ack_needed {
            let seq = self.socks[i].snd_nxt;
            self.tcp_segment(i, 0, seq, &[]);
        }
        self.try_recv(i);
        self.push(i);
        let s = &self.socks[i];
        if s.st == St::FinWait && s.fin_in && s.snd_una == s.snd_nxt {
            self.socks[i].st = St::Free;
        }
    }

    fn frame_input(&mut self, f: &[u8]) {
        if f.len() < 14 {
            return;
        }
        let ty = be16(f, 12);
        let p = &f[14..];
        if ty == 0x0806 && p.len() >= 28 {
            let op = be16(p, 6);
            let mut smac = [0u8; 6];
            smac.copy_from_slice(&p[8..14]);
            let sip = [p[14], p[15], p[16], p[17]];
            let tip = [p[24], p[25], p[26], p[27]];
            if sip != [0; 4] {
                self.learn(sip, smac);
            }
            if op == 1 && tip == self.ip && self.ip != [0; 4] {
                self.arp_send(2, smac, sip, smac);
            }
            if op == 2 {
                // Connects waiting for this address can go on.
                for i in 0..self.socks.len() {
                    if self.socks[i].st == St::Arp && self.mac_of(self.next_hop(self.socks[i].rip)).is_some() {
                        self.start_syn(i);
                    }
                }
            }
            return;
        }
        if ty != 0x0800 || p.len() < 20 || p[0] >> 4 != 4 {
            return;
        }
        let ihl = usize::from(p[0] & 15) * 4;
        let total = usize::from(be16(p, 2)).min(p.len());
        if ihl < 20 || total < ihl {
            return;
        }
        let (proto, src, dst) = (p[9], [p[12], p[13], p[14], p[15]], [p[16], p[17], p[18], p[19]]);
        let body = &p[ihl..total];
        match proto {
            17 if body.len() >= 8 && be16(body, 2) == 68 => self.dhcp = Some(body[8..].to_vec()),
            _ if dst != self.ip => {}
            1 if body.len() >= 8 && body[0] == 8 => {
                // Echo request to us: answer it (we are a host on the net).
                let mut r = body.to_vec();
                r[0] = 0;
                r[2] = 0;
                r[3] = 0;
                let c = checksum(&[&r]);
                r[2..4].copy_from_slice(&c.to_be_bytes());
                self.ip_send(src, 1, &r);
            }
            6 => self.tcp_input(src, body),
            _ => {}
        }
    }

    fn poll(&mut self) {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        while self.nic.recv(&mut |f: &[u8]| frames.push(f.to_vec())) {
            if frames.len() >= 64 {
                break;
            }
        }
        for f in frames {
            self.frame_input(&f);
        }
    }

    fn timers(&mut self) {
        let now = now_ms();
        for i in 0..self.socks.len() {
            let s = &self.socks[i];
            let (state, tries, timer, pend, rip) = (s.st, s.tries, s.timer, s.pend, s.rip);
            let in_flight = s.snd_una != s.snd_nxt;
            if let Some(p) = pend {
                if p.op == net::OP_RECV && now >= p.deadline {
                    self.complete(i, -err::EAGAIN);
                    continue;
                }
            }
            if now < timer {
                continue;
            }
            match state {
                St::Arp if tries >= 3 => self.fail(i, nerr::EHOSTUNREACH),
                St::Arp => {
                    let hop = self.next_hop(rip);
                    self.socks[i].tries += 1;
                    self.socks[i].timer = now + RTO_MS;
                    self.arp_send(1, [0; 6], hop, [0xFF; 6]);
                }
                St::SynSent if tries >= 4 => self.fail(i, nerr::ETIMEDOUT),
                St::SynSent => {
                    self.socks[i].tries += 1;
                    self.socks[i].timer = now + RTO_MS * 2;
                    let iss = self.socks[i].snd_una;
                    self.tcp_segment(i, TCP_SYN, iss, &[]);
                }
                St::FinWait if tries >= MAX_TRIES => self.socks[i].st = St::Free,
                St::Est if in_flight && tries >= MAX_TRIES => self.fail(i, nerr::ETIMEDOUT),
                St::Est | St::FinWait if in_flight => {
                    // Resend the oldest segment, back off exponentially.
                    let s = &mut self.socks[i];
                    s.tries += 1;
                    s.timer = now + (RTO_MS << s.tries.min(4));
                    self.retransmit_first(i);
                    log("[net] Zeitueberschreitung, Neuuebertragung (Socket ");
                    log_u64(i as u64);
                    log(", bisher ");
                    log_u64(self.retransmits);
                    log(")\n");
                }
                // Our FIN is acknowledged; the peer's never came.
                St::FinWait if now >= timer + 3000 => self.socks[i].st = St::Free,
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ DHCP

    fn dhcp_msg(&self, kind: u8, xid: u32, offer: Option<([u8; 4], [u8; 4])>) -> Vec<u8> {
        let mut b = vec![0u8; 240];
        b[0] = 1;
        b[1] = 1;
        b[2] = 6;
        b[4..8].copy_from_slice(&xid.to_be_bytes());
        b[10] = 0x80; // broadcast reply: we have no address yet
        b[28..34].copy_from_slice(&self.nic.mac);
        b[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
        b.extend_from_slice(&[53, 1, kind]);
        if let Some((ip, server)) = offer {
            b.extend_from_slice(&[50, 4]);
            b.extend_from_slice(&ip);
            b.extend_from_slice(&[54, 4]);
            b.extend_from_slice(&server);
        }
        b.push(255);
        let mut u = vec![0u8; 8];
        u[0..2].copy_from_slice(&68u16.to_be_bytes());
        u[2..4].copy_from_slice(&67u16.to_be_bytes());
        u[4..6].copy_from_slice(&((8 + b.len()) as u16).to_be_bytes());
        u.extend_from_slice(&b);
        u
    }

    /// Wait up to `ms` for a DHCP reply of `kind` with our `xid`.
    fn dhcp_wait(&mut self, xid: u32, kind: u8, ms: u64) -> Option<Vec<u8>> {
        let end = now_ms() + ms;
        while now_ms() < end {
            self.dhcp = None;
            self.poll();
            if let Some(b) = self.dhcp.take() {
                if b.len() >= 240 && b[0] == 2 && be32(&b, 4) == xid && dhcp_opt(&b, 53).is_some_and(|o| o == [kind]) {
                    return Some(b);
                }
            }
            process::yield_now();
        }
        None
    }

    /// DISCOVER -> OFFER -> REQUEST -> ACK; adopt address, mask and router.
    fn dhcp(&mut self) -> bool {
        for attempt in 0..3u32 {
            let xid = 0x5845_524e ^ attempt; // "XERN"
            let d = self.dhcp_msg(1, xid, None);
            self.ip_send_to([0xFF; 6], [0; 4], [255; 4], 17, &d);
            let Some(offer) = self.dhcp_wait(xid, 2, 1500) else {
                continue;
            };
            let yiaddr = [offer[16], offer[17], offer[18], offer[19]];
            let Some(server) = dhcp_opt(&offer, 54).filter(|o| o.len() == 4) else {
                continue;
            };
            let server = [server[0], server[1], server[2], server[3]];
            let r = self.dhcp_msg(3, xid, Some((yiaddr, server)));
            self.ip_send_to([0xFF; 6], [0; 4], [255; 4], 17, &r);
            let Some(ack) = self.dhcp_wait(xid, 5, 1500) else {
                continue;
            };
            self.ip = [ack[16], ack[17], ack[18], ack[19]];
            if let Some(m) = dhcp_opt(&ack, 1).filter(|o| o.len() == 4) {
                self.mask.copy_from_slice(m);
            }
            if let Some(g) = dhcp_opt(&ack, 3).filter(|o| o.len() >= 4) {
                self.gw.copy_from_slice(&g[..4]);
            }
            return true;
        }
        false
    }
}

fn dhcp_opt(b: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 240;
    while i + 1 < b.len() {
        match b[i] {
            0 => i += 1,
            255 => return None,
            c => {
                let l = usize::from(b[i + 1]);
                if i + 2 + l > b.len() {
                    return None;
                }
                if c == code {
                    return Some(&b[i + 2..i + 2 + l]);
                }
                i += 2 + l;
            }
        }
    }
    None
}

// ------------------------------------------------------------- the service

fn answer(word: i64, cap: u64) {
    let _ = ipc::reply(REPLY, &Msg::new(word as u64), cap);
}

fn frame_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64
}

fn badge_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64 + 1
}

/// Park the current call's reply cap on socket `i`; answered by `complete`.
fn defer(st: &mut Stack, i: usize, p: Pend) -> Option<i64> {
    if ipc::cap_move(REPLY, PEND_SLOTS + i as u64).is_err() {
        return Some(-err::EIO);
    }
    st.socks[i].pend = Some(p);
    None
}

/// One request on a session; `None` = answered later.
fn request(st: &mut Stack, b: usize, m: &Msg) -> Option<i64> {
    let (a, x, y) = net::unpack(&m.data[..24]);
    if m.word == net::OP_SOCKET {
        let Some(i) = st.socks.iter().position(|s| s.st == St::Free && s.pend.is_none()) else {
            return Some(-err::EMFILE);
        };
        st.next_port = if st.next_port >= 65000 { 49152 } else { st.next_port + 1 };
        let mut s = Sock::new();
        s.st = St::Fresh;
        s.owner = b;
        s.lport = st.next_port;
        st.socks[i] = s;
        return Some(i as i64);
    }
    if m.word == net::OP_INFO {
        return Some(i64::from(u32::from_be_bytes(st.ip)));
    }
    let i = a as usize;
    if i >= MAX_SOCKS || st.socks[i].owner != b || matches!(st.socks[i].st, St::Free | St::FinWait) {
        return Some(-err::EBADF);
    }
    if st.socks[i].pend.is_some() {
        return Some(-err::EBUSY);
    }
    let now = now_ms();
    match m.word {
        net::OP_CONNECT => {
            if st.socks[i].st != St::Fresh {
                return Some(-nerr::EISCONN);
            }
            let ip = (x as u32).to_be_bytes();
            st.socks[i].rip = ip;
            st.socks[i].rport = y as u16;
            let r = defer(st, i, Pend { op: net::OP_CONNECT, deadline: u64::MAX, max: 0, len: 0 });
            if r.is_some() {
                return r;
            }
            let hop = st.next_hop(ip);
            if st.mac_of(hop).is_some() {
                st.start_syn(i);
            } else {
                st.socks[i].st = St::Arp;
                st.socks[i].tries = 0;
                st.socks[i].timer = now; // the timer sends the first request
            }
            None
        }
        net::OP_SEND => {
            let s = &st.socks[i];
            if s.st != St::Est || s.fin_out {
                return Some(-if s.error != 0 { s.error } else { nerr::ENOTCONN });
            }
            let len = (x as usize).min(FRAME_BYTES);
            if len == 0 {
                return Some(0);
            }
            // SAFETY: the session frame is FRAME_BYTES long and mapped.
            let data = unsafe { core::slice::from_raw_parts(st.frames[b] as *const u8, len) };
            let s = &mut st.socks[i];
            let idle = s.unacked.is_empty();
            s.unacked.extend_from_slice(data);
            if idle {
                s.tries = 0;
                s.timer = now + RTO_MS;
            }
            let r = defer(st, i, Pend { op: net::OP_SEND, deadline: u64::MAX, max: 0, len });
            if r.is_some() {
                return r;
            }
            st.push(i);
            None
        }
        net::OP_RECV => {
            let s = &st.socks[i];
            if !matches!(s.st, St::Est | St::Closed) && s.rx.is_empty() {
                return Some(-nerr::ENOTCONN);
            }
            let deadline = if y == 0 { u64::MAX } else { now.saturating_add(y) };
            let r = defer(st, i, Pend { op: net::OP_RECV, deadline, max: x as usize, len: 0 });
            if r.is_some() {
                return r;
            }
            st.try_recv(i);
            if st.socks[i].pend.is_some() && st.socks[i].st == St::Closed {
                let e = st.socks[i].error;
                st.complete(i, if e != 0 { -e } else { 0 });
            }
            None
        }
        net::OP_CLOSE => {
            if st.socks[i].st == St::Est {
                st.socks[i].fin_out = true;
                st.socks[i].st = St::FinWait;
                st.socks[i].timer = now + RTO_MS;
                st.push(i);
            } else {
                st.socks[i].st = St::Free;
            }
            Some(0)
        }
        _ => Some(-err::ENOSYS),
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
        log("[net] XERNEL_PCI_DEV fehlt — Ende\n");
        process::exit(1);
    };
    let bar0 = hw::pci_read(0, pci, 0, 0x10);
    if hw::pci_read(0, pci, 0, 0) != 0x1000_1af4 || bar0 & 1 == 0 {
        log("[net] kein virtio-net (legacy I/O) an diesem PCI-Platz — Ende\n");
        process::exit(1);
    }
    let io = (bar0 & 0xFFFC) as u16;
    if hw::port_in(io.wrapping_add(REG_SPAN), 1).is_ok() {
        log("[net] FEHLER: Port ausserhalb meines Geraets ist erreichbar\n");
        process::exit(1);
    }
    let Some(nic) = Nic::init(io) else {
        log("[net] Netzwerkkarte laesst sich nicht initialisieren — Ende\n");
        process::exit(1);
    };
    let mut st = Stack {
        nic,
        ip: [0; 4],
        mask: [255, 255, 255, 0],
        gw: [0; 4],
        arp: Vec::new(),
        ip_id: 0,
        next_port: 49152,
        socks: (0..MAX_SOCKS).map(|_| Sock::new()).collect(),
        frames: [0; MAX_CLIENTS],
        dhcp: None,
        drop_every: env::get(b"XERNEL_NET_DROP").and_then(parse).map_or(0, |n| n as u32),
        tx_data: 0,
        rx_data: 0,
        retransmits: 0,
    };
    if !st.dhcp() {
        log("[net] DHCP: keine Adresse bekommen — Ende\n");
        process::exit(1);
    }
    if ipc::endpoint_new(SERVICE_EP).is_err() || names::register(NAMES, b"net", SERVICE_EP).is_err() {
        log("[net] Anmeldung beim Namensdienst fehlgeschlagen — Ende\n");
        process::exit(1);
    }
    log("[net] bereit als \"net\": IP ");
    log_ip(st.ip);
    log(" per DHCP, Gateway ");
    log_ip(st.gw);
    log(", nur eigene Ports");
    if st.drop_every != 0 {
        log(", Fehlerinjektion: jedes ");
        log_u64(u64::from(st.drop_every));
        log(". Datensegment geht verloren");
    }
    log("\n");

    let mut m = Msg::new(0);
    loop {
        st.poll();
        st.timers();
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        match ipc::recv_timeout(SERVICE_EP, &mut m, SCRATCH, REPLY, Some(1_000_000)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => process::exit(1),
        }
        let b = m.badge as usize;
        if b == 0 {
            if m.word != net::OP_SESSION {
                answer(-err::EPERM, ipc::NO_CAP);
                continue;
            }
            let Some(b) = (net::FIRST_CLIENT_BADGE as usize..MAX_CLIENTS).find(|&b| st.frames[b] == 0) else {
                answer(-err::EMFILE, ipc::NO_CAP);
                continue;
            };
            if ipc::mint(SERVICE_EP, badge_slot(b), b as u64).is_err() {
                answer(-err::EIO, ipc::NO_CAP);
                continue;
            }
            match shm::alloc(net::FRAME_PAGES, frame_slot(b)) {
                Ok(va) => {
                    st.frames[b] = va;
                    answer(b as i64, badge_slot(b));
                }
                Err(_) => {
                    let _ = ipc::cap_delete(badge_slot(b));
                    answer(-err::ENOMEM, ipc::NO_CAP);
                }
            }
            continue;
        }
        if b >= MAX_CLIENTS || st.frames[b] == 0 {
            answer(-err::EPERM, ipc::NO_CAP);
            continue;
        }
        if m.word == net::OP_ATTACH_FRAME {
            answer(0, frame_slot(b));
            continue;
        }
        if let Some(w) = request(&mut st, b, &m) {
            answer(w, ipc::NO_CAP);
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log("[net] interner Fehler (panic)\n");
    process::exit(134)
}
