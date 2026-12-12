//! PS/2 keyboard driver.
//!
//! The 8042 PS/2 controller raises IRQ 1 on each key event. We route that line
//! through the IO-APIC to a LAPIC interrupt vector; the handler reads the raw
//! scancode from port 0x60, translates make-codes (scancode set 1) to ASCII,
//! and pushes the result into a ring buffer. [`read`] drains that buffer,
//! blocking (via `sti; hlt`) until at least one byte is available.
//!
//! Scope: US layout, lowercase only — no shift/caps/ctrl handling yet. Enough
//! for a first interactive shell; modifiers are a later refinement.

use spin::Mutex;
use x86_64::instructions::interrupts;
use x86_64::instructions::port::Port;
use x86_64::structures::idt::InterruptStackFrame;


/// LAPIC vector the keyboard IRQ is delivered on.
pub const KEYBOARD_VECTOR: u8 = 0x21;

/// The keyboard's GSI (ISA IRQ 1).
const KEYBOARD_GSI: u32 = 1;

const RING_CAP: usize = 256;

struct Ring {
    data: [u8; RING_CAP],
    head: usize,
    tail: usize,
}

impl Ring {
    const fn new() -> Self {
        Self {
            data: [0; RING_CAP],
            head: 0,
            tail: 0,
        }
    }
    /// Push a byte; silently drops it if the buffer is full.
    fn push(&mut self, b: u8) {
        let next = (self.tail + 1) % RING_CAP;
        if next != self.head {
            self.data[self.tail] = b;
            self.tail = next;
        }
    }
    fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            return None;
        }
        let b = self.data[self.head];
        self.head = (self.head + 1) % RING_CAP;
        Some(b)
    }
}

static BUFFER: Mutex<Ring> = Mutex::new(Ring::new());

/// Scancode set 1 make-code -> ASCII (US layout, lowercase). 0 = no character.
#[rustfmt::skip]
const SC1: [u8; 0x3A] = [
    0,    0,    b'1', b'2', b'3', b'4', b'5', b'6',
    b'7', b'8', b'9', b'0', b'-', b'=', 0x08, b'\t',
    b'q', b'w', b'e', b'r', b't', b'y', b'u', b'i',
    b'o', b'p', b'[', b']', b'\n', 0,   b'a', b's',
    b'd', b'f', b'g', b'h', b'j', b'k', b'l', b';',
    b'\'',b'`', 0,    b'\\',b'z', b'x', b'c', b'v',
    b'b', b'n', b'm', b',', b'.', b'/', 0,    b'*',
    0,    b' ',
];

/// Translate a raw scancode to ASCII. Returns `None` for release (break) codes
/// and keys we don't map.
fn translate(scancode: u8) -> Option<u8> {
    let sc = scancode as usize;
    if sc < SC1.len() && SC1[sc] != 0 {
        Some(SC1[sc])
    } else {
        None
    }
}

/// Unmask the keyboard line, delivering it to [`KEYBOARD_VECTOR`] on the
/// boot CPU (APIC id 0): edge, active-high. Call after `ioapic::init`.
pub fn init() {
    super::ioapic::route(KEYBOARD_GSI, u32::from(KEYBOARD_VECTOR));
}

pub extern "x86-interrupt" fn irq_handler(_frame: InterruptStackFrame) {
    // SAFETY: 0x60 is the PS/2 data port; reading it consumes one scancode.
    let scancode: u8 = unsafe { Port::new(0x60).read() };
    if let Some(ascii) = translate(scancode) {
        BUFFER.lock().push(ascii);
    }
    super::apic::eoi();
}

/// Fill `buf` with available keyboard bytes, blocking until at least one is
/// ready. Returns the number of bytes written.
pub fn read(buf: &mut [u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    loop {
        // Drain with interrupts off so the IRQ handler can't deadlock against
        // us on the buffer lock.
        let n = interrupts::without_interrupts(|| {
            let mut ring = BUFFER.lock();
            let mut n = 0;
            while n < buf.len() {
                match ring.pop() {
                    Some(b) => {
                        buf[n] = b;
                        n += 1;
                    }
                    None => break,
                }
            }
            n
        });
        if n > 0 {
            return n;
        }
        // Nothing buffered: enable interrupts and idle until the next one.
        interrupts::enable_and_hlt();
    }
}

/// Non-blocking variant of [`read`]: drains whatever is buffered (possibly
/// nothing) and returns immediately. Useful for input polling during
/// animation/idle loops.
pub fn read_nb(buf: &mut [u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    interrupts::without_interrupts(|| {
        let mut ring = BUFFER.lock();
        let mut n = 0;
        while n < buf.len() {
            match ring.pop() {
                Some(b) => {
                    buf[n] = b;
                    n += 1;
                }
                None => break,
            }
        }
        n
    })
}

/// In-kernel self-test: push synthetic scancodes through the translate + ring
/// path and confirm they come back out as the expected ASCII. Does not touch
/// real hardware or block. Returns `true` on success.
pub fn selftest() -> bool {
    // "hi\n": scancodes 0x23='h', 0x17='i', 0x1C='\n'.
    {
        let mut ring = BUFFER.lock();
        for sc in [0x23u8, 0x17, 0x1C] {
            if let Some(b) = translate(sc) {
                ring.push(b);
            }
        }
    }
    let mut out = [0u8; 8];
    let n = interrupts::without_interrupts(|| {
        let mut ring = BUFFER.lock();
        let mut n = 0;
        while let Some(b) = ring.pop() {
            out[n] = b;
            n += 1;
        }
        n
    });
    &out[..n] == b"hi\n"
}
