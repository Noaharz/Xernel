//! Hardware Abstraction Layer.
//!
//! Every architecture exposes the same surface, declared here. New
//! architectures must implement *exactly* this surface — anything generic that
//! creeps in here is a design smell.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::{
    boot_unix_time, start_secondary_cpus, cpu_id, send_wake_ipi, vspace_kernel, clock_ns, clock_resolution_ns, cpu_count, cpu_name, enable_interrupts, enter_user, enter_user_arg, exit, idle_once, set_tls, halt_forever, hhdm_offset, init, init_module,
    framebuffer_info, init_syscalls, init_thread_stack, keyboard_read, keyboard_read_nb,
    keyboard_selftest, map_user, map_user_device, module_by_index, module_count, module_name, cmdline, pci_config_write, IRQ_LINES, irq_pci_line, irq_set_masked, irq_number,
    paging_selftest, pci_config_read, port_in, PCI_IO_WINDOW, PCI_MMIO_WINDOW,
    port_out, serial_write, set_kernel_stack, switch_context, tick_ns, timer_ticks, unmap_user, usable_regions,
    user_phys, user_range_ok, vspace_alloc_map, vspace_current, vspace_map, vspace_new,
    vspace_destroy, vspace_phys, vspace_selftest, sync_icache,
    vspace_switch,
};
#[cfg(target_arch = "x86_64")]
pub const NAME: &str = "x86_64";

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use self::aarch64::{
    boot_unix_time, start_secondary_cpus, cpu_id, send_wake_ipi, vspace_kernel, clock_ns, clock_resolution_ns, cpu_count, cpu_name, enable_interrupts, enter_user, enter_user_arg, exit, idle_once, set_tls, halt_forever, hhdm_offset, init, init_module,
    framebuffer_info, init_syscalls, init_thread_stack, keyboard_read, keyboard_read_nb,
    keyboard_selftest, map_user, map_user_device, module_by_index, module_count, module_name, cmdline, pci_config_write, IRQ_LINES, irq_pci_line, irq_set_masked, irq_number,
    paging_selftest, pci_config_read, port_in, PCI_IO_WINDOW, PCI_MMIO_WINDOW,
    port_out, serial_write, set_kernel_stack, switch_context, tick_ns, timer_ticks, unmap_user, usable_regions,
    user_phys, user_range_ok, vspace_alloc_map, vspace_current, vspace_map, vspace_new,
    vspace_destroy, vspace_phys, vspace_selftest, sync_icache,
    vspace_switch,
};
#[cfg(target_arch = "aarch64")]
pub const NAME: &str = "aarch64";

#[cfg(target_arch = "riscv64")]
mod riscv64;
#[cfg(target_arch = "riscv64")]
pub use self::riscv64::{
    boot_unix_time, start_secondary_cpus, cpu_id, send_wake_ipi, vspace_kernel, clock_ns, clock_resolution_ns, cpu_count, cpu_name, enable_interrupts, enter_user, enter_user_arg, exit, idle_once, set_tls, halt_forever, hhdm_offset, init, init_module,
    framebuffer_info, init_syscalls, init_thread_stack, keyboard_read, keyboard_read_nb,
    keyboard_selftest, map_user, map_user_device, module_by_index, module_count, module_name, cmdline, pci_config_write, IRQ_LINES, irq_pci_line, irq_set_masked, irq_number,
    paging_selftest, pci_config_read, port_in, PCI_IO_WINDOW, PCI_MMIO_WINDOW,
    port_out, serial_write, set_kernel_stack, switch_context, tick_ns, timer_ticks, unmap_user, usable_regions,
    user_phys, user_range_ok, vspace_alloc_map, vspace_current, vspace_map, vspace_new,
    vspace_destroy, vspace_phys, vspace_selftest, sync_icache,
    vspace_switch,
};
#[cfg(target_arch = "riscv64")]
pub const NAME: &str = "riscv64";
