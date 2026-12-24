//! AArch64 HAL — QEMU `virt` (Cortex-A class, GICv3, PL011), booted by
//! Limine via UEFI.
//!
//! Exactly the surface `arch/mod.rs` declares. What is machine-specific (the
//! physical addresses of UART and GIC) is the QEMU `virt` layout today; real
//! boards will read it from the device tree.

mod gic;
mod mmu;
mod trap;
mod uart;

use limine::request::{DateAtBootRequest, ExecutableFileRequest, HhdmRequest, MemmapRequest, ModulesRequest, MpRequest};
use limine::{BaseRevision, RequestsEndMarker, RequestsStartMarker};

#[used]
#[link_section = ".requests_start_marker"]
static REQS_START: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[link_section = ".requests"]
static BASE_REVISION: BaseRevision = BaseRevision::with_revision(2);

#[used]
#[link_section = ".requests"]
static HHDM: HhdmRequest = HhdmRequest::new();

#[used]
#[link_section = ".requests"]
static MEMMAP: MemmapRequest = MemmapRequest::new();

/// Asked for the kernel command line (`CMDLINE=` in limine.cfg): boot
/// parameters, handed to user space unchanged by `SYSINFO_STR(2)`.
#[used]
#[link_section = ".requests"]
static EXEC_FILE: ExecutableFileRequest = ExecutableFileRequest::new();

#[used]
#[link_section = ".requests"]
static MODULES: ModulesRequest = ModulesRequest::new();

#[used]
#[link_section = ".requests"]
static MP: MpRequest = MpRequest::new(0);

/// The wall-clock time at boot, read by the firmware (BIOS: the CMOS RTC;
/// UEFI: `GetTime`) and handed over by Limine — no RTC driver in the kernel.
#[used]
#[link_section = ".requests"]
static DATE_AT_BOOT: DateAtBootRequest = DateAtBootRequest::new();

#[used]
#[link_section = ".requests_end_marker"]
static REQS_END: RequestsEndMarker = RequestsEndMarker::new();

pub fn init() {
    // Limine enters with SPSel = 0 (EL1 running on SP_EL0). Exceptions taken
    // to EL1 switch to SP_EL1, which nobody set up. Move onto SP_EL1 with the
    // very same value, so the stack continues seamlessly and every later
    // exception (and `eret` to EL0, which uses SP_EL0 for the user) is sane.
    // SAFETY: `sp` keeps its value across the switch; only the register
    // backing it changes.
    unsafe {
        core::arch::asm!("mov {t}, sp", "msr spsel, #1", "mov sp, {t}", t = out(reg) _, options(nomem));
        core::arch::asm!("msr tpidr_el1, xzr", options(nomem, nostack));
    }
    // The device window first: the UART lives in it.
    mmu::init(hhdm_offset());
    if !BASE_REVISION.is_supported() {
        crate::println!("[xernel] FATAL: Limine base revision 2 unsupported");
        halt_forever();
    }
    trap::init();
    BOOT_TTBR0.store(mmu::current(), core::sync::atomic::Ordering::Release);
}

pub fn serial_write(s: &str) {
    uart::write_str(s);
}

pub fn hhdm_offset() -> u64 {
    HHDM.response().expect("HHDM response missing").offset
}

pub fn usable_regions() -> impl Iterator<Item = (u64, u64)> {
    let response = MEMMAP.response().expect("memmap response missing");
    response.entries().iter().filter_map(|e| {
        (e.type_ == limine::memmap::MEMMAP_USABLE).then_some((e.base, e.base + e.length))
    })
}

pub fn paging_selftest() -> bool {
    mmu::kernel_selftest()
}

fn basename(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((_, name)) => name,
        None => path,
    }
}

/// Boot modules in a stable order: `init.elf` first, the rest by name (see
/// the x86_64 HAL for why the order is imposed, not inherited).
fn ordered() -> alloc::vec::Vec<&'static limine::file::File> {
    let Some(response) = MODULES.response() else {
        return alloc::vec::Vec::new();
    };
    let mut v: alloc::vec::Vec<&'static limine::file::File> = response.modules().iter().copied().collect();
    v.sort_unstable_by_key(|f| {
        let name = basename(f.path());
        (name != "init.elf", name)
    });
    v
}

/// The kernel command line from the boot loader, empty if none was given.
pub fn cmdline() -> &'static str {
    EXEC_FILE.response().map_or("", |r| r.executable_file().cmdline())
}

pub fn module_count() -> usize {
    ordered().len()
}

pub fn module_by_index(index: usize) -> Option<&'static [u8]> {
    ordered().get(index).map(|f| f.data())
}

pub fn module_name(index: usize) -> Option<&'static str> {
    ordered().get(index).map(|f| basename(f.path()))
}

pub fn init_module() -> Option<&'static [u8]> {
    module_by_index(0)
}

/// GIC + timer, then unmask IRQs — as on x86, boot code runs with interrupts
/// on (an IRQ at EL1 only ticks). Every exception entry masks them again, so
/// syscalls run masked; EL0 always runs unmasked (SPSR).
pub fn enable_interrupts() {
    gic::init();
    // SAFETY: vectors and GIC are ready.
    unsafe { core::arch::asm!("msr daifclr, #2", options(nomem, nostack)) };
}

pub fn timer_ticks() -> u64 {
    gic::ticks()
}

pub fn clock_ns() -> u64 {
    gic::clock_ns()
}

pub fn clock_resolution_ns() -> u64 {
    gic::resolution_ns()
}

pub fn tick_ns() -> u64 {
    gic::tick_ns()
}

/// Seconds since 1970-01-01 UTC at boot, if the bootloader knew.
pub fn boot_unix_time() -> Option<i64> {
    DATE_AT_BOOT.response().map(|r| r.timestamp).filter(|&t| t > 0)
}

/// `MPIDR` affinity of each Xernel CPU index (index 0: the bootstrap CPU).
static CPU_MPIDR: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(u64::MAX) }; crate::smp::MAX_CPUS];
/// The bootstrap CPU's `MAIR_EL1` (it claimed a device slot) and `TTBR1_EL1`:
/// each secondary takes them over before it touches the kernel half.
static BOOT_MAIR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static BOOT_TTBR1: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The boot lower half (`TTBR0_EL1` at entry): the space an idle CPU sits in
/// — it belongs to no process, so it is never torn down.
static BOOT_TTBR0: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Handle of the kernel's own address space (no user half of any process).
pub fn vspace_kernel() -> u64 {
    BOOT_TTBR0.load(core::sync::atomic::Ordering::Acquire)
}

fn mpidr() -> u64 {
    let v: u64;
    // SAFETY: reading an identification register.
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) v, options(nomem, nostack)) };
    v & 0xff_00ff_ffff
}

/// Start every secondary CPU Limine parked (up to `smp::MAX_CPUS` in all);
/// the number started. Each gets the next Xernel CPU index.
pub fn start_secondary_cpus() -> u64 {
    let Some(r) = MP.response() else {
        return 0;
    };
    let (mair, ttbr1): (u64, u64);
    // SAFETY: reading system registers.
    unsafe {
        core::arch::asm!("mrs {}, mair_el1", "mrs {}, ttbr1_el1", out(reg) mair, out(reg) ttbr1, options(nomem, nostack));
    }
    BOOT_MAIR.store(mair, core::sync::atomic::Ordering::Release);
    BOOT_TTBR1.store(ttbr1, core::sync::atomic::Ordering::Release);
    CPU_MPIDR[0].store(mpidr(), core::sync::atomic::Ordering::Release);
    let mut n = 0;
    for cpu in r.cpus() {
        if cpu.mpidr == r.bsp_mpidr {
            continue;
        }
        if n + 1 >= crate::smp::MAX_CPUS {
            break;
        }
        n += 1;
        CPU_MPIDR[n].store(cpu.mpidr & 0xff_00ff_ffff, core::sync::atomic::Ordering::Release);
        cpu.bootstrap(secondary_entry, 0);
    }
    n as u64
}

/// Where a secondary CPU starts (Limine's stack, on `SP_EL0`): move onto
/// `SP_EL1` as the bootstrap CPU did, take over its memory attributes and
/// kernel table, then set up this CPU (vectors, GIC, timer) under the kernel
/// lock, report in, and run processes.
unsafe extern "C" fn secondary_entry(_info: &limine::mp::MpInfo) -> ! {
    let me = CPU_MPIDR
        .iter()
        .position(|m| m.load(core::sync::atomic::Ordering::Acquire) == mpidr())
        .unwrap_or(0);
    let mair = BOOT_MAIR.load(core::sync::atomic::Ordering::Acquire);
    let ttbr1 = BOOT_TTBR1.load(core::sync::atomic::Ordering::Acquire);
    // SAFETY: as in `init` (SP keeps its value); MAIR/TTBR1 become the
    // bootstrap CPU's, which describe the same kernel mappings plus the
    // device window; the TLB is flushed so nothing stale survives. TPIDR_EL1
    // holds this CPU's index (`cpu_id`).
    unsafe {
        core::arch::asm!("mov {t}, sp", "msr spsel, #1", "mov sp, {t}", t = out(reg) _, options(nomem));
        core::arch::asm!(
            "msr mair_el1, {m}", "msr ttbr1_el1, {t}", "isb", "tlbi vmalle1", "dsb nsh", "isb",
            "msr tpidr_el1, {i}",
            m = in(reg) mair, t = in(reg) ttbr1, i = in(reg) me as u64, options(nostack));
    }
    crate::smp::bkl_lock();
    trap::init();
    gic::init_secondary();
    crate::smp::arrived();
    crate::smp::secondary_main()
}

/// Index of the executing CPU (0 = the bootstrap CPU), kept in `TPIDR_EL1`.
pub fn cpu_id() -> usize {
    let v: u64;
    // SAFETY: TPIDR_EL1 is a plain software register (set in `init` and
    // `secondary_entry`).
    unsafe { core::arch::asm!("mrs {}, tpidr_el1", out(reg) v, options(nomem, nostack)) };
    (v as usize).min(crate::smp::MAX_CPUS - 1)
}

/// Interrupt Xernel CPU `index` out of its idle `wfi`.
pub fn send_wake_ipi(index: usize) {
    let m = CPU_MPIDR[index].load(core::sync::atomic::Ordering::Acquire);
    if m != u64::MAX {
        gic::send_wake_sgi(m);
    }
}

pub fn cpu_count() -> u64 {
    MP.response().map_or(1, |r| r.cpus().len() as u64)
}

/// A readable CPU name from `MIDR_EL1` (Arm has no brand string).
pub fn cpu_name(out: &mut [u8; 48]) -> usize {
    let midr: u64;
    // SAFETY: reading an identification register.
    unsafe { core::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack)) };
    let implementer = (midr >> 24) & 0xff;
    let part = (midr >> 4) & 0xfff;
    let name: &str = match (implementer, part) {
        (0x41, 0xd03) => "Arm Cortex-A53",
        (0x41, 0xd04) => "Arm Cortex-A35",
        (0x41, 0xd05) => "Arm Cortex-A55",
        (0x41, 0xd07) => "Arm Cortex-A57",
        (0x41, 0xd08) => "Arm Cortex-A72",
        (0x41, 0xd0b) => "Arm Cortex-A76",
        (0x41, 0xd0c) => "Arm Neoverse-N1",
        (0x41, 0xd40) => "Arm Neoverse-V1",
        (0x41, 0xd49) => "Arm Neoverse-N2",
        (0x41, _) => "Arm (unknown core)",
        (0x61, _) => "Apple",
        (0x00, _) => "QEMU max",
        _ => "AArch64 CPU",
    };
    let n = name.len().min(48);
    out[..n].copy_from_slice(&name.as_bytes()[..n]);
    n
}

/// The console is the UART on Arm: "keyboard" input is serial input.
pub fn keyboard_read(buf: &mut [u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    loop {
        let n = keyboard_read_nb(buf);
        if n > 0 {
            return n;
        }
        idle_once();
    }
}

pub fn keyboard_read_nb(buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match uart::read_byte() {
            Some(b) => {
                buf[n] = if b == b'\r' { b'\n' } else { b };
                n += 1;
            }
            None => break,
        }
    }
    n
}

pub fn keyboard_selftest() -> bool {
    true // no scancode decoder on Arm: the UART delivers bytes
}

pub fn framebuffer_info() -> Option<[u64; 5]> {
    None
}

pub fn vspace_new() -> Option<u64> {
    mmu::new_space()
}

/// Map a borrowed frame (the space does not own it).
pub fn vspace_map(space: u64, virt: u64, phys: u64, writable: bool, executable: bool) -> bool {
    mmu::map_user(space, virt, phys, writable, executable, false)
}

/// Allocate, zero and map a frame the space owns (freed by `vspace_destroy`).
pub fn vspace_alloc_map(space: u64, virt: u64, writable: bool, executable: bool) -> bool {
    let Some(pa) = crate::mm::frame::alloc() else {
        return false;
    };
    // SAFETY: a fresh frame, mapped by the HHDM.
    unsafe { core::ptr::write_bytes((pa + mmu::hhdm()) as *mut u8, 0, 4096) };
    if mmu::map_user(space, virt, pa, writable, executable, true) {
        true
    } else {
        crate::mm::frame::free(pa);
        false
    }
}

/// # Safety
/// `space` must not be active and must never be used again.
pub unsafe fn vspace_destroy(space: u64) -> u64 {
    // SAFETY: forwarded.
    unsafe { mmu::destroy(space) }
}

/// Code was written to `[phys, phys+len)` through the HHDM (the data side):
/// clean it to the point of unification and invalidate the I-cache, so
/// instruction fetch sees it (real cores do not snoop that for us).
pub fn sync_icache(phys: u64, len: u64) {
    mmu::sync_icache(phys + mmu::hhdm(), len);
}

/// # Safety
/// `space` must come from [`vspace_new`].
pub unsafe fn vspace_switch(space: u64) {
    // SAFETY: forwarded.
    unsafe { mmu::switch(space) }
}

pub fn vspace_phys(space: u64, virt: u64) -> Option<u64> {
    mmu::phys_of(space, virt)
}

pub fn vspace_current() -> u64 {
    mmu::current()
}

pub fn vspace_selftest() -> bool {
    mmu::space_selftest()
}

pub fn set_kernel_stack(top: u64) {
    trap::set_kernel_stack(top);
}

/// QEMU `virt` PCIe host (run with `highmem=off`, so ECAM sits low): the
/// configuration space of every function, memory-mapped (ECAM, 16 buses).
const PCIE_ECAM: u64 = 0x3f00_0000;
/// The PCI I/O space: Arm has no port instructions, the host bridge
/// translates accesses to this 64 KiB MMIO window into I/O cycles.
const PCIE_PIO: u64 = 0x3eff_0000;

/// The whole PCI I/O space (`[0, 0xffff)`): there are no legacy system ports
/// on Arm, firmware places I/O BARs anywhere in it.
pub const PCI_IO_WINDOW: (u16, u16) = (0x0000, 0xffff);
/// The 32-bit PCI memory window of QEMU `virt` (`[0x1000_0000, 0x3eff_0000)`),
/// below RAM (which starts at 1 GiB).
pub const PCI_MMIO_WINDOW: (u64, u64) = (0x1000_0000, 0x2eff_0000);

pub fn pci_config_read(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    if bus >= 16 || dev >= 32 || func >= 8 {
        return 0xFFFF_FFFF;
    }
    let addr = PCIE_ECAM
        + (u64::from(bus) << 20)
        + (u64::from(dev) << 15)
        + (u64::from(func) << 12)
        + u64::from(offset & 0xfc);
    // SAFETY: inside the ECAM region of the device window; config reads have
    // no side effects.
    unsafe { (mmu::device_va(addr) as *const u32).read_volatile() }
}

/// PCI interrupt lines a user-space driver can attach to (0.53).
pub const IRQ_LINES: usize = gic::PCI_LINES;

/// The interrupt line of a PCI function, from its interrupt pin (config
/// 0x3D); only bus 0.
pub fn irq_pci_line(bus: u8, dev: u8, func: u8) -> Option<usize> {
    let pin = (pci_config_read(bus, dev, func, 0x3C) >> 8) as u8;
    (bus == 0 && (1..=4).contains(&pin)).then(|| (usize::from(dev) + usize::from(pin) - 1) % 4)
}

/// Enable or disable a PCI interrupt line at the GIC.
pub fn irq_set_masked(line: usize, masked: bool) {
    gic::set_pci_masked(line, masked);
}

/// The hardware number of a line (its INTID), for messages.
pub fn irq_number(line: usize) -> u32 {
    gic::PCI_INTID_BASE + line as u32
}

pub fn pci_config_write(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    if bus >= 16 || dev >= 32 || func >= 8 {
        return;
    }
    let addr = PCIE_ECAM
        + (u64::from(bus) << 20)
        + (u64::from(dev) << 15)
        + (u64::from(func) << 12)
        + u64::from(offset & 0xfc);
    // SAFETY: inside the ECAM region; only sys_pci_command writes, and only
    // the command register of a device the caller may drive.
    unsafe { (mmu::device_va(addr) as *mut u32).write_volatile(value) }
}

pub fn map_user_device(virt: u64, phys: u64) -> bool {
    mmu::map_user_device(virt, phys)
}

/// "Port" I/O through the PCI host bridge's I/O window.
pub fn port_in(port: u16, size: u8) -> u32 {
    let va = mmu::device_va(PCIE_PIO + u64::from(port));
    // SAFETY: inside the PIO window of the device window (device memory);
    // the caller holds an IoPort capability for `port` (checked in syscall).
    unsafe {
        match size {
            1 => u32::from((va as *const u8).read_volatile()),
            2 => u32::from((va as *const u16).read_volatile()),
            _ => (va as *const u32).read_volatile(),
        }
    }
}

pub fn port_out(port: u16, size: u8, value: u32) {
    let va = mmu::device_va(PCIE_PIO + u64::from(port));
    // SAFETY: see `port_in`.
    unsafe {
        match size {
            1 => (va as *mut u8).write_volatile(value as u8),
            2 => (va as *mut u16).write_volatile(value as u16),
            _ => (va as *mut u32).write_volatile(value),
        }
    }
}

pub fn init_thread_stack(stack: &mut [u64], entry: extern "C" fn() -> !) -> u64 {
    trap::init_stack(stack, entry)
}

/// System calls arrive through the vector table installed in `init`.
pub fn init_syscalls() {}

pub fn map_user(virt: u64, phys: u64, writable: bool, executable: bool) -> bool {
    vspace_map(mmu::current(), virt, phys, writable, executable)
}

pub fn user_phys(virt: u64) -> Option<u64> {
    mmu::phys_of(mmu::current(), virt)
}

pub fn user_range_ok(virt: u64, len: u64, writable: bool) -> bool {
    mmu::user_range_ok(virt, len, writable)
}

pub fn unmap_user(virt: u64) -> bool {
    mmu::unmap_user(virt)
}

/// # Safety
/// See [`trap::enter_user_arg`].
pub unsafe fn enter_user(entry: u64, user_stack_top: u64) -> ! {
    // SAFETY: forwarded.
    unsafe { trap::enter_user_arg(entry, user_stack_top, 0) }
}

/// # Safety
/// See [`trap::enter_user_arg`].
pub unsafe fn enter_user_arg(entry: u64, user_stack_top: u64, arg: u64) -> ! {
    // SAFETY: forwarded.
    unsafe { trap::enter_user_arg(entry, user_stack_top, arg) }
}

/// The thread pointer EL0 reads (`TPIDR_EL0`).
pub fn set_tls(base: u64) {
    // SAFETY: TPIDR_EL0 is a plain software register.
    unsafe { core::arch::asm!("msr tpidr_el0, {}", in(reg) base, options(nomem, nostack)) };
}

/// Let time pass once: unmask IRQs, wait for one, mask again.
pub fn idle_once() {
    // A virtual timer that has expired but whose interrupt never arrived
    // keeps `wfi` from sleeping: the hypervisor sees the timer condition and
    // returns at once. Under hvf this happened on secondary CPUs (hvf masks
    // the timer when it fires and unmasks it only when the guest re-arms
    // it; the PPI itself was lost) — one host core at 100 % while idle,
    // until 0.57. Such a timer is handled here, as its interrupt would have.
    if gic::timer_expired() {
        gic::on_timer();
        return;
    }
    // SAFETY: the vector table and GIC are set up; an IRQ at EL1 only ticks.
    unsafe { core::arch::asm!("msr daifclr, #2", "wfi", "msr daifset, #2", options(nomem, nostack)) };
}

/// # Safety
/// See [`trap::switch`].
pub unsafe fn switch_context(save_sp: *mut u64, next_sp: u64) {
    // SAFETY: forwarded.
    unsafe { trap::switch(save_sp, next_sp) }
}

/// Stop this CPU for good, without burning it. `wfi` ends as soon as an
/// interrupt is *pending*, masked or not — and a masked one is never taken,
/// so it stays pending. Until 0.57 this loop therefore spun at full speed
/// once the next timer tick came (one host core at 100 % after every
/// process had ended). Now the CPU switches its timer off, sets the GIC
/// priority mask to 0 and asks the firmware to power it off (PSCI
/// `CPU_OFF`) — under hvf even a quiet `wfi` returned at once. Only if the
/// firmware refuses does it fall back to waiting.
pub fn halt_forever() -> ! {
    // SAFETY: masking IRQs, stopping this CPU's virtual timer and masking
    // every priority at its GIC CPU interface only silence this CPU.
    unsafe {
        core::arch::asm!(
            "msr daifset, #2",
            "msr cntv_ctl_el0, xzr",
            "msr S3_0_C4_C6_0, xzr", // ICC_PMR_EL1 = 0: nothing is signalled
            "isb",
            options(nomem, nostack)
        );
    }
    psci(PSCI_CPU_OFF);
    loop {
        // SAFETY: waiting for an interrupt that can no longer come.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}

/// PSCI function ids (SMC Calling Convention, 32-bit calls).
const PSCI_CPU_OFF: u64 = 0x8400_0002;
const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

/// Call the PSCI firmware interface. QEMU `virt` (without EL2/EL3
/// firmware, also under hvf/KVM) answers on the `hvc` conduit; a firmware
/// that does not returns, and the caller halts.
fn psci(function: u64) {
    // SAFETY: a PSCI call takes its id in x0 and clobbers x0-x3 at most;
    // SYSTEM_OFF/RESET do not return when they work.
    unsafe {
        core::arch::asm!("hvc #0", inout("x0") function => _, out("x1") _, out("x2") _, out("x3") _, options(nostack));
    }
}

/// Switch the machine off (PSCI `SYSTEM_OFF`, since 0.57).
pub fn power_off() -> ! {
    psci(PSCI_SYSTEM_OFF);
    halt_forever()
}

/// Restart the machine (PSCI `SYSTEM_RESET`, since 0.57).
pub fn reset() -> ! {
    psci(PSCI_SYSTEM_RESET);
    halt_forever()
}

/// End the machine. The verdict is the line the kernel printed before
/// (`[xernel] boot-test: ok`); PSCI carries no status. Until 0.56 this used
/// Arm semihosting, which hardware virtualisation (hvf, KVM) does not
/// offer: the `hlt #0xf000` trapped as an unknown instruction and the
/// kernel panicked in a loop instead of ending.
pub fn exit(_success: bool) -> ! {
    power_off()
}
