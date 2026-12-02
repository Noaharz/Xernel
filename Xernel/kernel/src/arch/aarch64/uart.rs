//! PL011 UART — the serial console of the QEMU `virt` machine (and of most
//! Arm boards). Firmware has already set the baud rate; we only push bytes and
//! poll for received ones.

use super::mmu;

/// Physical base of the PL011 on QEMU `virt`.
const UART_PHYS: u64 = 0x0900_0000;

const DR: u64 = 0x00;
const FR: u64 = 0x18;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;

fn reg(offset: u64) -> *mut u32 {
    (mmu::device_va(UART_PHYS) + offset) as *mut u32
}

pub fn write_byte(b: u8) {
    if !mmu::devices_mapped() {
        return; // too early: the device window is not mapped yet
    }
    // SAFETY: the PL011 registers lie inside the device window mapped by
    // `mmu::init` (device memory, nGnRnE).
    unsafe {
        while reg(FR).read_volatile() & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        reg(DR).write_volatile(u32::from(b));
    }
}

pub fn write_str(s: &str) {
    for b in s.bytes() {
        if b == b'\n' {
            write_byte(b'\r');
        }
        write_byte(b);
    }
}

/// One received byte, if any (non-blocking).
pub fn read_byte() -> Option<u8> {
    if !mmu::devices_mapped() {
        return None;
    }
    // SAFETY: see `write_byte`.
    unsafe {
        if reg(FR).read_volatile() & FR_RXFE != 0 {
            None
        } else {
            Some((reg(DR).read_volatile() & 0xff) as u8)
        }
    }
}
