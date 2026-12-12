//! RISC-V (rv64gc) HAL — placeholder.
//!
//! Implemented from phase 2 onwards.

pub fn init() {}

pub fn serial_write(_s: &str) {}

pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `wfi` halts the hart until the next pending interrupt.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack, preserves_flags)); }
    }
}

pub fn exit(_success: bool) -> ! {
    halt_forever()
}

pub fn hhdm_offset() -> u64 {
    0
}

pub fn usable_regions() -> impl Iterator<Item = (u64, u64)> {
    core::iter::empty()
}

pub fn paging_selftest() -> bool {
    true
}

pub fn init_module() -> Option<&'static [u8]> {
    None
}

pub fn module_count() -> usize {
    0
}

pub fn module_by_index(_index: usize) -> Option<&'static [u8]> {
    None
}

pub fn module_name(_index: usize) -> Option<&'static str> {
    None
}

pub fn cmdline() -> &'static str {
    ""
}

pub fn keyboard_read(_buf: &mut [u8]) -> usize {
    0
}

pub fn keyboard_read_nb(_buf: &mut [u8]) -> usize {
    0
}

pub fn framebuffer_info() -> Option<[u64; 5]> {
    None
}

pub fn vspace_new() -> Option<u64> {
    None
}
pub fn vspace_map(_space: u64, _virt: u64, _phys: u64, _writable: bool, _executable: bool) -> bool {
    false
}
pub fn vspace_alloc_map(_space: u64, _virt: u64, _writable: bool, _executable: bool) -> bool {
    false
}
pub unsafe fn vspace_switch(_space: u64) {}
pub fn vspace_current() -> u64 {
    0
}
pub fn vspace_selftest() -> bool {
    true
}
pub fn set_kernel_stack(_top: u64) {}
/// # Safety
/// Stub.
pub unsafe fn vspace_destroy(_space: u64) -> u64 {
    0
}
pub fn sync_icache(_phys: u64, _len: u64) {}
/// No PCI yet: empty windows.
pub const PCI_IO_WINDOW: (u16, u16) = (0, 0);
pub const PCI_MMIO_WINDOW: (u64, u64) = (0, 0);
pub fn pci_config_read(_bus: u8, _dev: u8, _func: u8, _offset: u8) -> u32 {
    0xFFFF_FFFF
}
pub fn pci_config_write(_bus: u8, _dev: u8, _func: u8, _offset: u8, _value: u32) {}

pub const IRQ_LINES: usize = 0;

pub fn irq_pci_line(_bus: u8, _dev: u8, _func: u8) -> Option<usize> {
    None
}

pub fn irq_set_masked(_line: usize, _masked: bool) {}

pub fn irq_number(_line: usize) -> u32 {
    0
}
pub fn map_user_device(_virt: u64, _phys: u64) -> bool {
    false
}
pub fn port_in(_port: u16, _size: u8) -> u32 {
    0xFFFF_FFFF
}
pub fn port_out(_port: u16, _size: u8, _value: u32) {}

pub fn keyboard_selftest() -> bool {
    true
}

pub fn enable_interrupts() {}

pub fn timer_ticks() -> u64 {
    0
}

pub fn start_secondary_cpus() -> u64 {
    0
}

pub fn cpu_id() -> usize {
    0
}

pub fn send_wake_ipi(_index: usize) {}

pub fn vspace_kernel() -> u64 {
    0
}

pub fn boot_unix_time() -> Option<i64> {
    None
}

/// Not implemented on this architecture yet: no calibrated clock.
pub fn clock_ns() -> u64 {
    0
}

pub fn tick_ns() -> u64 {
    0
}

pub fn clock_resolution_ns() -> u64 {
    0
}

pub fn cpu_count() -> u64 {
    1
}

pub fn cpu_name(_out: &mut [u8; 48]) -> usize {
    0
}

pub fn init_thread_stack(_stack: &mut [u64], _entry: extern "C" fn() -> !) -> u64 {
    unimplemented!("riscv64 context switching")
}

pub unsafe fn switch_context(_save_rsp: *mut u64, _next_rsp: u64) {
    unimplemented!("riscv64 context switching")
}

pub fn init_syscalls() {}

pub fn map_user(_virt: u64, _phys: u64, _writable: bool, _executable: bool) -> bool {
    false
}

pub fn user_phys(_virt: u64) -> Option<u64> {
    None
}

pub fn user_range_ok(_virt: u64, _len: u64, _writable: bool) -> bool {
    false
}

pub fn vspace_phys(_space: u64, _virt: u64) -> Option<u64> {
    None
}

pub fn unmap_user(_virt: u64) -> bool {
    false
}

pub unsafe fn enter_user(_entry: u64, _user_stack_top: u64) -> ! {
    unimplemented!("riscv64 user mode")
}

pub unsafe fn enter_user_arg(_entry: u64, _stack: u64, _arg: u64) -> ! {
    unimplemented!("{} user mode", "this architecture")
}

pub fn set_tls(_base: u64) {}

pub fn idle_once() {}
