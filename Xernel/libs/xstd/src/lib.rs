#![no_std]

//! Xernel user-space standard crate.
//!
//! Safe, typed wrappers over the raw syscall stubs in `xabi`. This is the
//! **native** Xernel API; `xlibc` builds the POSIX/C surface on top of it, so
//! there is exactly one place where a syscall number meets its arguments.
//!
//! Every fallible call returns `Result<T, Error>`. The kernel reports failure
//! only as `u64::MAX` with no reason code, so [`Error`] is honest about that:
//! it says *that* the kernel refused, not *why*. When the ABI grows reason
//! codes, `Error` grows with it.

pub mod blk;
pub mod gpu;
pub mod snd;
pub mod heap;
pub mod names;
pub mod net;
pub mod vfs;

use xabi::nr;
use xabi::syscall::raw::{syscall3, syscall6};

/// The kernel refused a call (`rax == u64::MAX`). No reason is available yet.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Error;

pub type Result<T> = core::result::Result<T, Error>;

#[inline]
const fn check(ret: u64) -> Result<u64> {
    if ret == nr::ERR {
        Err(Error)
    } else {
        Ok(ret)
    }
}

/// Console I/O. Today fd 1 and 2 both go to the serial console; input comes
/// from the keyboard regardless of fd.
pub mod io {
    use super::{check, nr, syscall3, Result};

    pub const STDOUT: u64 = 1;
    pub const STDERR: u64 = 2;

    /// Write `buf` to console fd `fd`; returns the number of bytes written.
    pub fn write(fd: u64, buf: &[u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, readable slice.
        let r = unsafe { syscall3(nr::WRITE, fd, buf.as_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }

    /// Read keyboard input; blocks until at least one byte is available.
    pub fn read(buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::READ, 0, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }

    /// Like [`read`] but never blocks; `Ok(0)` means nothing was pending.
    pub fn read_nb(buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::READ_NB, 0, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }

    /// A log line put together first and written with ONE `write` (since
    /// 0.51): several processes print at the same time, and a line written
    /// in pieces gets torn apart by the others. Too long a line is cut.
    pub struct Line {
        buf: [u8; 256],
        n: usize,
    }

    impl Line {
        pub const fn new() -> Self {
            Self { buf: [0; 256], n: 0 }
        }

        pub fn str(&mut self, s: &str) -> &mut Self {
            self.bytes(s.as_bytes())
        }

        pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
            let k = b.len().min(self.buf.len() - self.n);
            self.buf[self.n..self.n + k].copy_from_slice(&b[..k]);
            self.n += k;
            self
        }

        /// `v` in decimal.
        pub fn num(&mut self, mut v: u64) -> &mut Self {
            let mut d = [0u8; 20];
            let mut i = d.len();
            loop {
                i -= 1;
                d[i] = b'0' + (v % 10) as u8;
                v /= 10;
                if v == 0 {
                    break;
                }
            }
            self.bytes(&d[i..])
        }

        /// An IPv4 address, dotted.
        pub fn ip(&mut self, ip: [u8; 4]) -> &mut Self {
            for (i, b) in ip.iter().enumerate() {
                if i > 0 {
                    self.str(".");
                }
                self.num(u64::from(*b));
            }
            self
        }

        /// Write the line to `STDOUT`.
        pub fn print(&self) {
            let _ = write(STDOUT, &self.buf[..self.n]);
        }
    }

    impl Default for Line {
        fn default() -> Self {
            Self::new()
        }
    }
}

/// The current process.
pub mod process {
    use super::{nr, syscall3};

    /// Terminate the calling process with `code`. Never returns.
    pub fn exit(code: u64) -> ! {
        // SAFETY: EXIT takes no pointers.
        unsafe { syscall3(nr::EXIT, code, 0, 0) };
        // The kernel never schedules an exited process again.
        loop {
            core::hint::spin_loop();
        }
    }

    pub fn getpid() -> u64 {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::GETPID, 0, 0, 0) }
    }

    /// Give the CPU to the next ready process.
    pub fn yield_now() {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::YIELD, 0, 0, 0) };
    }

    /// Timer ticks since boot (coarse; the LAPIC is not calibrated to Hz yet).
    pub fn ticks() -> u64 {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::GET_TICKS, 0, 0, 0) }
    }
}

/// Heap growth.
pub mod mem {
    use super::{check, nr, syscall3, Result};

    /// Move `bytes` of my Untyped budget in `src` into a new Untyped cap in
    /// `dst` (which `proc::grant` then MOVES to another process).
    pub fn untyped_split(src: u64, dst: u64, bytes: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::UNTYPED_SPLIT, src, dst, bytes) }).map(|_| ())
    }

    /// Move the program break by `delta` bytes and return the **old** break
    /// (Unix `sbrk` semantics). `sbrk(0)` queries the current break.
    pub fn sbrk(delta: i64) -> Result<u64> {
        // SAFETY: SBRK takes no pointers; the kernel maps new pages lazily.
        check(unsafe { syscall3(nr::SBRK, delta as u64, 0, 0) })
    }
}

/// The environment block a parent passed with `SPAWN_ENV`: a sequence of
/// NUL-terminated `KEY=VALUE` strings, ended by an empty string.
pub mod env {
    use super::{nr, syscall3};

    /// The raw block, or an empty slice if the process got no environment.
    pub fn block() -> &'static [u8] {
        let mut out = [0u64; 2];
        // SAFETY: `out` is a writable 2×u64 buffer, exactly what GETENVP fills.
        let r = unsafe { syscall3(nr::GETENVP, out.as_mut_ptr() as u64, 0, 0) };
        if r != 0 || out[0] == 0 || out[1] == 0 {
            return &[];
        }
        // SAFETY: the kernel copied the block into our heap at `out[0]` and moved
        // the break past it, so it stays mapped and untouched for our lifetime.
        unsafe { core::slice::from_raw_parts(out[0] as *const u8, out[1] as usize) }
    }

    /// Iterate over the `KEY=VALUE` entries (without their NUL).
    pub fn vars() -> impl Iterator<Item = &'static [u8]> {
        block().split(|&b| b == 0).take_while(|s| !s.is_empty())
    }

    /// The argument vector (since 0.44), or `None` if the parent sent none.
    ///
    /// The startup block is `K=V\0 … \0` (the environment, ended by an empty
    /// entry) optionally followed by `arg0\0 arg1\0 …` up to the block's end.
    /// Readers that know only the environment stop at the empty entry, so the
    /// argument section is invisible to them. Arguments may be empty strings;
    /// their count is fixed by the block length the kernel reports.
    pub fn args() -> Option<impl Iterator<Item = &'static [u8]>> {
        let b = block();
        // The empty entry: a NUL at the start or right after another NUL.
        let end = (0..b.len()).find(|&i| b[i] == 0 && (i == 0 || b[i - 1] == 0))?;
        let rest = &b[end + 1..];
        let body = rest.strip_suffix(&[0])?;
        Some(body.split(|&c| c == 0))
    }

    /// Lay out a startup block: environment entries, the empty entry, then
    /// (if any) the arguments. Bytes written to `out`, `None` if too small.
    pub fn build(env: &[&[u8]], args: &[&[u8]], out: &mut [u8]) -> Option<usize> {
        let mut at = 0;
        let mut put = |s: &[u8]| -> Option<()> {
            out.get_mut(at..at + s.len())?.copy_from_slice(s);
            *out.get_mut(at + s.len())? = 0;
            at += s.len() + 1;
            Some(())
        };
        for e in env {
            put(e)?;
        }
        put(b"")?;
        for a in args {
            put(a)?;
        }
        Some(at)
    }

    /// Value of `key`, if set.
    pub fn get(key: &[u8]) -> Option<&'static [u8]> {
        vars().find_map(|kv| {
            let rest = kv.strip_prefix(key)?;
            rest.strip_prefix(b"=")
        })
    }
}

/// Time.
pub mod time {
    use super::{check, nr, syscall3, Result};

    /// Monotonic nanoseconds since boot (calibrated; never decreases).
    pub fn monotonic_ns() -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CLOCK_NS, 0, 0, 0) })
    }

    /// Wall clock (since 0.45): nanoseconds since 1970-01-01 UTC. Fails if
    /// the machine's date is unknown.
    pub fn realtime_ns() -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::REALTIME, 0, 0, 0) })
    }

    /// Set the wall clock; needs a `Clock` capability in `clock_slot`.
    pub fn set_realtime(clock_slot: u64, ns: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::REALTIME_SET, clock_slot, ns, 0) }).map(|_| ())
    }

    /// Granularity of [`monotonic_ns`] in nanoseconds.
    pub fn resolution_ns() -> Result<u64> {
        super::sysinfo::get(nr::info::CLOCK_RES_NS)
    }
}

/// Facts about the machine and the kernel.
pub mod sysinfo {
    use super::{check, nr, syscall3, Result};

    /// Numeric fact; keys in `xabi::nr::info`.
    pub fn get(key: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SYSINFO, key, 0, 0) })
    }

    /// Text fact (keys in `xabi::nr::info_str`) copied into `buf`; returns the
    /// full length, which may exceed `buf.len()` (then the copy is truncated).
    pub fn get_str(key: u64, buf: &mut [u8]) -> Result<usize> {
        // SAFETY: (ptr, len) describe a live, writable slice.
        let r = unsafe { syscall3(nr::SYSINFO_STR, key, buf.as_mut_ptr() as u64, buf.len() as u64) };
        check(r).map(|n| n as usize)
    }
}

/// IPC: endpoints, badges, capability transfer. All slot arguments are CNode
/// slots of the calling process; `NO_CAP` means "no capability" where optional.
pub mod ipc {
    use super::{check, nr, syscall3, Result};

    pub const NO_CAP: u64 = u64::MAX;

    /// Send `word` (+ optionally the cap in `cap_slot`) on the endpoint in `ep`.
    pub fn send(ep: u64, word: u64, cap_slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SEND, ep, word, cap_slot) }).map(|_| ())
    }

    /// `send` that waits at most `timeout_ns` for room in a full queue
    /// (0: just try; since 0.46). `Ok(false)`: still full, nothing sent.
    pub fn send_timeout(ep: u64, word: u64, cap_slot: u64, timeout_ns: Option<u64>) -> Result<bool> {
        let t = timeout_ns.unwrap_or(u64::MAX);
        // SAFETY: no pointers.
        check(unsafe { super::syscall6(nr::SEND_TIMEOUT, ep, word, cap_slot, t, 0, 0) }).map(|r| r == 0)
    }

    /// Block for one message; a granted cap lands in `dst_slot` (or is dropped
    /// with `NO_CAP`). Returns the word.
    pub fn recv(ep: u64, dst_slot: u64) -> Result<u64> {
        let mut w = 0u64;
        // SAFETY: `w` is a writable u64.
        check(unsafe { syscall3(nr::RECV, ep, core::ptr::addr_of_mut!(w) as u64, dst_slot) })?;
        Ok(w)
    }

    /// Like [`recv`], but also returns the sender's badge: `(word, badge)`.
    pub fn recv_badged(ep: u64, dst_slot: u64) -> Result<(u64, u64)> {
        let mut out = [0u64; 2];
        // SAFETY: `out` is 2 writable u64.
        check(unsafe { syscall3(nr::RECV_BADGED, ep, out.as_mut_ptr() as u64, dst_slot) })?;
        Ok((out[0], out[1]))
    }

    /// Create a new endpoint (costs Untyped); its cap goes to `dst_slot`.
    pub fn endpoint_new(dst_slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::ENDPOINT_NEW, dst_slot, 0, 0) }).map(|_| ())
    }

    pub use xabi::ipc::Msg;

    /// Send `msg` (+ cap in `cap_slot`) and wait for the reply, which
    /// overwrites `msg`; a cap in the reply lands in `recv_slot`. Fails if
    /// nobody will answer (the endpoint or the receiver died).
    pub fn call(ep: u64, msg: &mut Msg, cap_slot: u64, recv_slot: u64) -> Result<()> {
        match call_timeout(ep, msg, cap_slot, recv_slot, None)? {
            Call::Answered => Ok(()),
            _ => Err(super::Error),
        }
    }

    /// How a [`call_timeout`] ended.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Call {
        /// The reply is in the message.
        Answered,
        /// No reply in time. A request no receiver had taken was withdrawn.
        TimedOut,
        /// Nobody will answer: the endpoint's owner or the receiver died.
        PeerGone,
    }

    /// [`call`] with a time limit (`None` = none).
    pub fn call_timeout(ep: u64, msg: &mut Msg, cap_slot: u64, recv_slot: u64, timeout_ns: Option<u64>) -> Result<Call> {
        let t = timeout_ns.unwrap_or(u64::MAX);
        // SAFETY: `msg` is a live, writable Msg.
        let r = unsafe { super::syscall6(nr::CALL_TIMEOUT, ep, core::ptr::from_mut(msg) as u64, cap_slot, recv_slot, t, 0) };
        match check(r)? {
            0 => Ok(Call::Answered),
            1 => Ok(Call::TimedOut),
            _ => Ok(Call::PeerGone),
        }
    }

    /// Is the endpoint in `ep` alive? It dies when the process that created
    /// it ends. `Err` if `ep` holds no endpoint.
    pub fn endpoint_alive(ep: u64) -> Result<bool> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::EP_STATUS, ep, 0, 0) }).map(|r| r == 0)
    }

    /// A `Token` cap naming me into `dst_slot` (since 0.50): give it to a
    /// server so it notices when I end, however I end.
    pub fn token_new(dst_slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::TOKEN_NEW, dst_slot, 0, 0) }).map(|_| ())
    }

    /// Does the process behind the `Token` cap in `slot` still live?
    pub fn token_alive(slot: u64) -> Result<bool> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::TOKEN_STATUS, slot, 0, 0) }).map(|r| r == 0)
    }

    /// Block for a message; a carried cap goes to `dst_slot`, and if the
    /// sender is waiting in `call`, a one-shot reply cap to `reply_slot`.
    pub fn recv_msg(ep: u64, msg: &mut Msg, dst_slot: u64, reply_slot: u64) -> Result<()> {
        // SAFETY: `msg` is a live, writable Msg.
        let r = unsafe { super::syscall6(nr::RECV_MSG, ep, core::ptr::from_mut(msg) as u64, dst_slot, reply_slot, 0, 0) };
        check(r).map(|_| ())
    }

    /// Answer the call behind the reply cap in `reply_slot` (consumed).
    pub fn reply(reply_slot: u64, msg: &Msg, cap_slot: u64) -> Result<()> {
        // SAFETY: `msg` is a live Msg.
        check(unsafe { syscall3(nr::REPLY, reply_slot, core::ptr::from_ref(msg) as u64, cap_slot) }).map(|_| ())
    }

    /// Move a cap within my own CSpace (`dst` must be free).
    pub fn cap_move(src: u64, dst: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CAP_MOVE, src, dst, 0) }).map(|_| ())
    }

    /// Does `slot` hold a capability? (`CAP_IDENTIFY` on my own CNode.)
    pub fn cap_present(slot: u64) -> bool {
        let mut out = [0u64; 3];
        // SAFETY: `out` is 3 writable u64.
        unsafe { syscall3(nr::CAP_IDENTIFY, slot, out.as_mut_ptr() as u64, 0) != nr::ERR }
    }

    /// Drop the cap in `slot` (fails if the slot is empty).
    pub fn cap_delete(slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CAP_DELETE, slot, 0, 0) }).map(|_| ())
    }

    /// Copy the unbadged endpoint cap in `src` to `dst` with `badge` (≠ 0).
    pub fn mint(src: u64, dst: u64, badge: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CAP_MINT, src, dst, badge) }).map(|_| ())
    }

    /// Like [`recv_msg`], but give up after `timeout_ns` (`None` = never,
    /// `Some(0)` = just look). `Ok(true)` = a message arrived, `Ok(false)` =
    /// timed out (nothing was taken).
    pub fn recv_timeout(ep: u64, msg: &mut Msg, dst_slot: u64, reply_slot: u64, timeout_ns: Option<u64>) -> Result<bool> {
        let t = timeout_ns.unwrap_or(u64::MAX);
        // SAFETY: `msg` is a live, writable Msg.
        let r = unsafe { super::syscall6(nr::RECV_TIMEOUT, ep, core::ptr::from_mut(msg) as u64, dst_slot, reply_slot, t, 0) };
        check(r).map(|r| r == 0)
    }

    /// From now on, every message arriving at `ep` also signals `bits` on the
    /// notification in `notif` (`notif = NO_CAP` unbinds). With one bit per
    /// endpoint, one [`notify::wait_timeout`] covers them all — `poll`.
    pub fn bind(ep: u64, notif: u64, bits: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::EP_BIND, ep, notif, bits) }).map(|_| ())
    }
}

/// Notifications: a word of readiness bits; signals accumulate, a wait takes
/// them all.
pub mod notify {
    use super::{check, nr, syscall3, Result};

    /// Create a notification (costs Untyped); its cap goes to `dst_slot`.
    pub fn create(dst_slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::NOTIFICATION_NEW, dst_slot, 0, 0) }).map(|_| ())
    }

    /// OR `bits` into the notification in `slot`.
    pub fn signal(slot: u64, bits: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SIGNAL, slot, bits, 0) }).map(|_| ())
    }

    /// Wait for bits, at most `timeout_ns` (`None` = forever). Returns the
    /// bits taken, 0 on timeout.
    pub fn wait_timeout(slot: u64, timeout_ns: Option<u64>) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::WAIT_TIMEOUT, slot, timeout_ns.unwrap_or(u64::MAX), 0) })
    }
}

/// Hardware access for user-space drivers. Every call here is gated by a
/// capability (`IoPort`, `Untyped`) except reading PCI configuration space.
pub mod hw {
    use super::{check, nr, syscall3, syscall6, Result};

    /// Read a 32-bit word of PCI configuration space (bus, device, function,
    /// register offset). Absent devices read as all ones.
    pub fn pci_read(bus: u64, dev: u64, func: u64, offset: u64) -> u32 {
        // SAFETY: no pointers.
        unsafe { syscall6(nr::PCI_READ, bus, dev, func, offset, 0, 0) as u32 }
    }

    /// Read an I/O port of width `size` (1, 2 or 4 bytes). Needs an `IoPort`
    /// cap covering it.
    pub fn port_in(port: u16, size: u64) -> Result<u32> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::PORT_IN, u64::from(port), size, 0) }).map(|v| v as u32)
    }

    /// Write an I/O port (same rules as [`port_in`]).
    pub fn port_out(port: u16, size: u64, value: u32) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::PORT_OUT, u64::from(port), size, u64::from(value)) }).map(|_| ())
    }

    /// Physically contiguous, zeroed memory for a device to DMA into, charged
    /// to the caller's `Untyped`. Returns `(virtual, physical)` address.
    pub fn dma_alloc(len: u64) -> Result<(u64, u64)> {
        let mut out = [0u64; 2];
        // SAFETY: `out` is 16 writable bytes (virtual, physical).
        check(unsafe { syscall3(nr::DMA_ALLOC, len, out.as_mut_ptr() as u64, 0) })?;
        Ok((out[0], out[1]))
    }

    /// Put a cap for ports `[base, base + count)` into `dst`, derived from the
    /// `IoPort` cap in `src` (the range must lie inside it).
    pub fn ioport_derive(src: u64, dst: u64, base: u16, count: u16) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall6(nr::IOPORT_DERIVE, src, dst, u64::from(base), u64::from(count), 0, 0) }).map(|_| ())
    }

    /// Map device memory `[phys, phys + len)` uncached into the caller; needs
    /// an `IoMem` cap covering it. Returns the virtual address of `phys`.
    pub fn iomap(phys: u64, len: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::IOMAP, phys, len, 0) })
    }

    /// Put an `IoMem` cap for `[base, base + len)` (page-aligned) into `dst`,
    /// derived from the `IoMem` cap in `src` (since 0.51).
    pub fn iomem_derive(src: u64, dst: u64, base: u64, len: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall6(nr::IOMEM_DERIVE, src, dst, base, len, 0, 0) }).map(|_| ())
    }

    /// Physical address of the frame named by the `Frame` cap in `slot`, for
    /// a device to read or write it (since 0.51). Needs device authority.
    pub fn frame_phys(slot: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::FRAME_PHYS, slot, 0, 0) })
    }

    /// PCI command register bits (since 0.51).
    pub const PCI_CMD_IO: u64 = 1;
    pub const PCI_CMD_MEM: u64 = 2;
    pub const PCI_CMD_BUS_MASTER: u64 = 4;

    /// Set I/O decoding, memory decoding and bus mastering of `bus:dev.func`
    /// to `bits`. Needs a cap for one of the device's BARs. Returns the old
    /// command register.
    pub fn pci_command(bus: u64, dev: u64, func: u64, bits: u64) -> Result<u32> {
        // SAFETY: no pointers.
        check(unsafe { syscall6(nr::PCI_COMMAND, bus, dev, func, bits, 0, 0) }).map(|v| v as u32)
    }

    /// Attach the interrupt line of PCI device `bus:dev.func` (one we hold a
    /// BAR cap for) to the notification in `notif_slot`: each interrupt
    /// signals `bits`. The `IrqHandler` cap goes to `dst_slot`. Returns the
    /// hardware line (GSI / INTID). After each interrupt the line stays
    /// masked until [`irq_ack`].
    pub fn irq_attach(bus: u64, dev: u64, func: u64, notif_slot: u64, bits: u64, dst_slot: u64) -> Result<u32> {
        // SAFETY: no pointers.
        check(unsafe { syscall6(nr::IRQ_ATTACH, bus, dev, func, notif_slot, bits, dst_slot) }).map(|v| v as u32)
    }

    /// The device behind the `IrqHandler` cap in `slot` has been served
    /// (its line is low again): unmask the line.
    pub fn irq_ack(slot: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::IRQ_ACK, slot, 0, 0) }).map(|_| ())
    }
}

/// Memory shared between processes (`Frame` capabilities).
pub mod shm {
    use super::{check, nr, syscall3, Result};

    /// Allocate `pages` zeroed pages (costs Untyped), cap into `cap_slot`;
    /// returns the address where they are mapped in this process.
    pub fn alloc(pages: u64, cap_slot: u64) -> Result<u64> {
        let mut va = 0u64;
        // SAFETY: `va` is a writable u64.
        check(unsafe { syscall3(nr::FRAME_ALLOC, pages, cap_slot, core::ptr::addr_of_mut!(va) as u64) })?;
        Ok(va)
    }

    /// Map the frame named by the cap in `cap_slot`; returns its address.
    pub fn map(cap_slot: u64) -> Result<u64> {
        let mut va = 0u64;
        // SAFETY: `va` is a writable u64.
        check(unsafe { syscall3(nr::MAP_FRAME, cap_slot, core::ptr::addr_of_mut!(va) as u64, 0) })?;
        Ok(va)
    }
}

/// Other processes, through `Process` capabilities.
pub mod proc {
    use super::{check, nr, syscall3, syscall6, Result};

    /// Spawn boot image `image` (optionally `nr::SPAWN_SUSPENDED`) with an
    /// environment block; the child's `Process` cap goes to `cap_slot`.
    pub fn spawn_env(image: u64, env: &[u8], cap_slot: u64) -> Result<u64> {
        // SAFETY: (ptr, len) describe a live slice.
        check(unsafe { syscall6(nr::SPAWN_ENV, image, env.as_ptr() as u64, env.len() as u64, cap_slot, 0, 0) })
    }

    /// Put a copy of my cap in `src` into slot `dst` of the process in `proc`.
    pub fn grant(proc: u64, src: u64, dst: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::CAP_GRANT, proc, src, dst) }).map(|_| ())
    }

    pub fn resume(proc: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::RESUME, proc, 0, 0) }).map(|_| ())
    }

    /// Spawn boot image `image` without an environment.
    pub fn spawn(image: u64, cap_slot: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SPAWN, image, cap_slot, 0) })
    }

    /// Boot-image index of the module named `name` (e.g. `b"vfs.elf"`).
    pub fn image_find(name: &[u8]) -> Result<u64> {
        // SAFETY: (ptr, len) describe a live slice.
        check(unsafe { syscall3(nr::IMAGE_FIND, name.as_ptr() as u64, name.len() as u64, 0) })
    }

    /// Terminate the process (15 = SIGTERM, 9 = SIGKILL, as exit code).
    pub fn kill(proc: u64, signal: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::KILL, proc, signal, 0) }).map(|_| ())
    }

    /// Route fatal faults of the process in `proc` (or `nr::SELF`) to `ep`.
    pub fn fault_set(proc: u64, ep: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::FAULT_SET, proc, ep, 0) }).map(|_| ())
    }

    /// `[kind, addr, ip, error_code, vector]` of the fault that killed `proc`.
    pub fn fault_info(proc: u64) -> Result<[u64; 5]> {
        let mut out = [0u64; 5];
        // SAFETY: `out` is 5 writable u64.
        check(unsafe { syscall3(nr::FAULT_INFO, proc, out.as_mut_ptr() as u64, 0) })?;
        Ok(out)
    }

    /// Block until the process exits; returns its exit code.
    pub fn wait(proc: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::WAIT_PID, proc, 0, 0) })
    }
}

/// Threads of the calling process (shared address space, caps and heap).
pub mod thread {
    use super::{check, nr, syscall3, Result};

    /// Start a thread at `entry` with `rsp = stack_top` (`% 16 == 8`, as after
    /// a `call`) and
    /// `arg` as its first argument. Returns the thread id.
    ///
    /// # Safety
    /// `entry` must be a function that never returns (it ends with
    /// [`exit`]) and `stack_top` the top of memory reserved for this thread.
    pub unsafe fn create(entry: u64, stack_top: u64, arg: u64) -> Result<u64> {
        // SAFETY: forwarded contract; the kernel validates the addresses.
        check(unsafe { syscall3(nr::THREAD_CREATE, entry, stack_top, arg) })
    }

    /// End the calling thread (not the main thread — use `process::exit`).
    pub fn exit(code: u64) -> ! {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::THREAD_EXIT, code, 0, 0) };
        // Only the main thread gets here: end the whole process instead.
        crate::process::exit(code)
    }

    /// Wait for thread `tid` of this process; its exit code.
    pub fn join(tid: u64) -> Result<u64> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::THREAD_JOIN, tid, 0, 0) })
    }

    /// Set this thread's thread pointer (x86_64: FS base).
    pub fn set_tls(base: u64) -> Result<()> {
        // SAFETY: no pointers.
        check(unsafe { syscall3(nr::SET_TLS, base, 0, 0) }).map(|_| ())
    }

    pub fn id() -> u64 {
        // SAFETY: no pointers.
        unsafe { syscall3(nr::GETTID, 0, 0, 0) }
    }
}

/// The futex primitive: sleep on a 32-bit word, wake sleepers on it.
pub mod futex {
    use core::sync::atomic::AtomicU32;

    use super::{nr, syscall3};

    #[derive(Debug, PartialEq, Eq)]
    pub enum Wait {
        Woken,
        TimedOut,
        /// The word no longer held `expected`: nothing to wait for.
        Changed,
        Error,
    }

    /// Sleep while `*word == expected`, until `wake` or `timeout_ns` (None =
    /// no limit).
    pub fn wait(word: &AtomicU32, expected: u32, timeout_ns: Option<u64>) -> Wait {
        // SAFETY: `word` is a live, aligned u32 in our address space.
        let r = unsafe { syscall3(nr::WAIT_ON, word.as_ptr() as u64, u64::from(expected), timeout_ns.unwrap_or(u64::MAX)) };
        match r {
            0 => Wait::Woken,
            1 => Wait::TimedOut,
            2 => Wait::Changed,
            _ => Wait::Error,
        }
    }

    /// Wake up to `n` threads waiting on `word`; how many were woken.
    pub fn wake(word: &AtomicU32, n: u64) -> u64 {
        // SAFETY: `word` is a live, aligned u32 in our address space.
        let r = unsafe { syscall3(nr::WAKE, word.as_ptr() as u64, n, 0) };
        if r == nr::ERR { 0 } else { r }
    }
}

/// Locks built on the futex.
pub mod sync {
    use core::sync::atomic::{AtomicU32, Ordering};

    /// A mutual-exclusion lock (Drepper's three-state futex mutex:
    /// 0 = free, 1 = held, 2 = held with waiters). Not recursive.
    pub struct RawMutex {
        state: AtomicU32,
    }

    impl RawMutex {
        pub const fn new() -> Self {
            Self { state: AtomicU32::new(0) }
        }

        pub fn try_lock(&self) -> bool {
            self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_ok()
        }

        pub fn lock(&self) {
            if self.try_lock() {
                return;
            }
            // Contended: mark "waiters" and sleep until handed the lock.
            while self.state.swap(2, Ordering::Acquire) != 0 {
                crate::futex::wait(&self.state, 2, None);
            }
        }

        pub fn unlock(&self) {
            if self.state.swap(0, Ordering::Release) == 2 {
                crate::futex::wake(&self.state, 1);
            }
        }

        /// The word the lock lives in (for C layouts that embed it).
        pub const fn word(&self) -> &AtomicU32 {
            &self.state
        }
    }

    impl Default for RawMutex {
        fn default() -> Self {
            Self::new()
        }
    }
}
