//! x86_64 HAL.
//!
//! Phase 0 scope: bring up the serial port, hand control back. GDT, IDT, paging
//! and APIC come in phase 1 (`gdt`, `idt`, `paging`, `apic` modules).

mod serial;
pub mod qemu;
mod apic;
mod context;
mod cpu;
mod framebuffer;
mod gdt;
mod idt;
mod ioapic;
mod keyboard;
mod paging;
mod pci;
mod syscall;
mod vspace;

use limine::request::{DateAtBootRequest, ExecutableFileRequest, HhdmRequest, MemmapRequest, ModulesRequest, MpRequest};
use limine::{BaseRevision, RequestsEndMarker, RequestsStartMarker};

#[used]
#[link_section = ".requests_start_marker"]
static REQS_START: RequestsStartMarker = RequestsStartMarker::new();

// Base revision 2: the classic Limine semantics where bootloader responses use
// higher-half (HHDM) virtual addresses. Revision 6 (the crate default) requires
// a newer bootloader than the v7 binaries we ship and changes several pointers
// to physical addresses — not worth the complexity here.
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

/// Asked only to learn how many CPUs exist. Xernel schedules on the bootstrap
/// CPU alone today; Limine parks the others until someone hands them an entry.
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

/// PCI I/O-BAR window on the QEMU q35 machine (`[0xc000, 0x10000)`): enough
/// to reach virtio devices' legacy registers, but not the low system ports
/// (PIC, PIT, CMOS, …).
pub const PCI_IO_WINDOW: (u16, u16) = (0xc000, 0x4000);
/// PCI memory-BAR window: the 32-bit MMIO hole on q35
/// (`[0xc000_0000, 0x1_0000_0000)`), far above RAM.
pub const PCI_MMIO_WINDOW: (u64, u64) = (0xc000_0000, 0x4000_0000);

pub fn init() {
    // Serial first: it has no dependencies and gives us a voice for diagnosing
    // everything that follows (including a base-revision mismatch).
    serial::init();
    if !BASE_REVISION.is_supported() {
        crate::println!(
            "[xernel] FATAL: Limine base revision 2 unsupported (bootloader offered {:?})",
            BASE_REVISION.actual_revision(),
        );
        halt_forever();
    }
    gdt::init();
    idt::init();
    cpu::enable_sse();
    paging::init(hhdm_offset());
    let (root, _) = x86_64::registers::control::Cr3::read();
    BOOT_CR3.store(root.start_address().as_u64(), core::sync::atomic::Ordering::Release);
    // apic::init();  // phase 1

    // Prove the IDT works: a software breakpoint must be caught and resumed.
    x86_64::instructions::interrupts::int3();
}

pub fn serial_write(s: &str) {
    serial::write_str(s);
}

/// Offset at which the bootloader direct-maps all physical memory.
pub fn hhdm_offset() -> u64 {
    HHDM.response().expect("HHDM response missing").offset
}

/// Iterator over usable physical regions as `(start, end)` byte ranges.
pub fn usable_regions() -> impl Iterator<Item = (u64, u64)> {
    let response = MEMMAP.response().expect("memmap response missing");
    response.entries().iter().filter_map(|e| {
        (e.type_ == limine::memmap::MEMMAP_USABLE).then_some((e.base, e.base + e.length))
    })
}

/// Run the arch-specific paging self-test (alloc + map + read-back).
pub fn paging_selftest() -> bool {
    paging::selftest()
}

/// Last path component of a boot module — the name userland knows it by.
fn basename(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((_, name)) => name,
        None => path,
    }
}

/// The boot modules in a **stable, defined order**, so an image index means the
/// same program on every boot.
///
/// Limine hands them over in config order, but nothing in the protocol promises
/// that, and the ISO builder is free to reorder `MODULE_PATH` lines. So the
/// order is imposed here instead of inherited: `init.elf` is always index 0
/// (the kernel boots it before any userland exists to ask), everything else
/// follows sorted by name. Adding a module therefore never renumbers the ones
/// already there — unless its name sorts in between, which is why userland
/// should resolve names via `SYS_IMAGE_NAME` rather than hard-code indices.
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

/// How many program images the bootloader handed us.
pub fn module_count() -> usize {
    ordered().len()
}

/// Bytes of the boot module at `index` in the stable order, if it exists.
pub fn module_by_index(index: usize) -> Option<&'static [u8]> {
    ordered().get(index).map(|f| f.data())
}

/// Name (last path component) of the boot module at `index`.
pub fn module_name(index: usize) -> Option<&'static str> {
    ordered().get(index).map(|f| basename(f.path()))
}

/// Bytes of the `init` boot module — image index 0, the program the kernel
/// starts before any userland exists to choose one.
pub fn init_module() -> Option<&'static [u8]> {
    module_by_index(0)
}

/// Bring up the interrupt controller and unmask interrupts. Must run *after*
/// the frame allocator is live, because configuring the LAPIC maps its MMIO
/// window and that may allocate intermediate page-table frames.
pub fn enable_interrupts() {
    apic::init();
    ioapic::init();
    keyboard::init();
    x86_64::instructions::interrupts::enable();
}

/// Number of LAPIC timer ticks observed so far.
pub fn timer_ticks() -> u64 {
    apic::ticks()
}

/// Monotonic nanoseconds since boot-time timer start (0 = uncalibrated).
pub fn clock_ns() -> u64 {
    apic::clock_ns()
}

/// Granularity of [`clock_ns`] in nanoseconds (0 = uncalibrated).
pub fn clock_resolution_ns() -> u64 {
    apic::resolution_ns()
}

/// Duration of one [`timer_ticks`] tick in nanoseconds (0 = uncalibrated).
pub fn tick_ns() -> u64 {
    apic::tick_ns()
}

/// CPUs present in the machine (Limine MP response), including ones Xernel
/// does not run on yet. 1 if the bootloader gave no answer.
/// Seconds since 1970-01-01 UTC at boot, if the bootloader knew.
pub fn boot_unix_time() -> Option<i64> {
    DATE_AT_BOOT.response().map(|r| r.timestamp).filter(|&t| t > 0)
}

/// The kernel's boot page table: what the secondary CPUs switch to (Limine's
/// own does not map what the kernel mapped later, the LAPIC), and the space
/// an idle CPU sits in (it belongs to no process, so it is never torn down).
static BOOT_CR3: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Handle of the kernel's own address space (no user half of any process).
pub fn vspace_kernel() -> u64 {
    BOOT_CR3.load(core::sync::atomic::Ordering::Acquire)
}

/// Start every secondary CPU Limine parked (up to `smp::MAX_CPUS` in all);
/// the number started. Each gets the next Xernel CPU index.
pub fn start_secondary_cpus() -> u64 {
    let Some(r) = MP.response() else {
        return 0;
    };
    let mut n = 0;
    for cpu in r.cpus() {
        if cpu.lapic_id == r.bsp_lapic_id {
            continue;
        }
        if n + 1 >= crate::smp::MAX_CPUS {
            break;
        }
        n += 1;
        apic::set_cpu_apic_id(n, cpu.lapic_id);
        cpu.bootstrap(secondary_entry, 0);
    }
    n as u64
}

/// Where a secondary CPU starts (on Limine's page tables and stack): switch
/// to the kernel's table, set up this CPU (GDT/TSS, IDT, SSE, syscall MSRs,
/// LAPIC timer) under the kernel lock, report in, and run processes.
unsafe extern "C" fn secondary_entry(_info: &limine::mp::MpInfo) -> ! {
    use x86_64::registers::control::{Cr3, Cr3Flags};
    use x86_64::structures::paging::PhysFrame;
    let root = BOOT_CR3.load(core::sync::atomic::Ordering::Acquire);
    // SAFETY: the kernel's boot table maps the kernel, the HHDM and the LAPIC
    // — everything this CPU touches from here on.
    unsafe { Cr3::write(PhysFrame::containing_address(x86_64::PhysAddr::new(root)), Cr3Flags::empty()) };
    crate::smp::bkl_lock();
    let me = cpu_id();
    gdt::init_secondary(me);
    idt::init();
    cpu::enable_sse();
    syscall::init_msrs();
    apic::init_secondary();
    crate::smp::arrived();
    crate::smp::secondary_main()
}

/// Index of the executing CPU (0 = the bootstrap CPU).
pub fn cpu_id() -> usize {
    apic::cpu_id()
}

/// Interrupt Xernel CPU `index` out of its idle halt.
pub fn send_wake_ipi(index: usize) {
    apic::send_wake_ipi(index);
}

pub fn cpu_count() -> u64 {
    MP.response().map_or(1, |r| r.cpus().len() as u64)
}

/// CPU brand string from CPUID leaves 0x8000_0002..4 (up to 48 bytes, trimmed).
/// Returns the number of bytes written into `out`.
pub fn cpu_name(out: &mut [u8; 48]) -> usize {
    use core::arch::x86_64::__cpuid;
    // CPUID exists on every x86_64 CPU; the intrinsic is safe to call.
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0004 {
        return 0;
    }
    for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
        let r = __cpuid(leaf); // leaf verified supported above
        for (j, reg) in [r.eax, r.ebx, r.ecx, r.edx].iter().enumerate() {
            out[i * 16 + j * 4..i * 16 + j * 4 + 4].copy_from_slice(&reg.to_le_bytes());
        }
    }
    let end = out.iter().position(|&b| b == 0).unwrap_or(48);
    let start = out[..end].iter().position(|&b| b != b' ').unwrap_or(end);
    out.copy_within(start..end, 0);
    let mut n = end - start;
    while n > 0 && out[n - 1] == b' ' {
        n -= 1;
    }
    n
}

/// Block until keyboard input is available, fill `buf`, return bytes read.
pub fn keyboard_read(buf: &mut [u8]) -> usize {
    keyboard::read(buf)
}

/// Drain any buffered keyboard input without blocking; returns bytes read.
pub fn keyboard_read_nb(buf: &mut [u8]) -> usize {
    keyboard::read_nb(buf)
}

/// Framebuffer geometry + user virtual address `[addr, width, height, pitch,
/// bpp]`, mapped into user space on first call. `None` if there is no
/// framebuffer.
pub fn framebuffer_info() -> Option<[u64; 5]> {
    framebuffer::info()
}

// ---- Per-process address spaces ----

/// Create a new address space (kernel half shared). Returns its handle (PML4
/// physical address) or `None`.
pub fn vspace_new() -> Option<u64> {
    vspace::new()
}

/// Map a user page into address space `space`.
pub fn vspace_map(space: u64, virt: u64, phys: u64, writable: bool, executable: bool) -> bool {
    vspace::map_user(space, virt, phys, writable, executable)
}

/// Allocate+zero+map a fresh user page into `space`.
pub fn vspace_alloc_map(space: u64, virt: u64, writable: bool, executable: bool) -> bool {
    vspace::alloc_map_user(space, virt, writable, executable)
}

/// Free an address space and every frame it owns (see `vspace::destroy`).
/// Returns the number of frames given back.
///
/// # Safety
/// `space` must not be active and must never be used again.
pub unsafe fn vspace_destroy(space: u64) -> u64 {
    // SAFETY: forwarded.
    unsafe { vspace::destroy(space) }
}

/// Code was written to the frame at `phys` through the HHDM. x86 keeps
/// instruction fetch coherent with data writes: nothing to do.
pub fn sync_icache(_phys: u64, _len: u64) {}

/// Switch the active address space.
///
/// # Safety
/// `space` must be a valid address space from [`vspace_new`].
pub unsafe fn vspace_switch(space: u64) {
    unsafe { vspace::switch(space) }
}

/// Handle of the currently active address space.
/// Physical address `virt` maps to inside address space `space` (which need not
/// be active), or `None` if it is unmapped there.
pub fn vspace_phys(space: u64, virt: u64) -> Option<u64> {
    vspace::phys_of(space, virt)
}

pub fn vspace_current() -> u64 {
    vspace::current()
}

/// Run the address-space self-test (create + switch + read/write + restore).
pub fn vspace_selftest() -> bool {
    vspace::selftest()
}

/// Read a 32-bit PCI config-space dword (mediated privileged port I/O).
pub fn pci_config_read(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    pci::config_read(bus, dev, func, offset)
}

/// Write a 32-bit PCI config-space dword (only `PCI_COMMAND` uses it).
/// PCI interrupt lines a user-space driver can attach to (0.53).
pub const IRQ_LINES: usize = ioapic::PCI_LINES;

/// The interrupt line of a PCI function, from its interrupt pin (config
/// 0x3D). Only bus 0, whose routing the chipset fixes; `None` if the
/// function uses no pin.
pub fn irq_pci_line(bus: u8, dev: u8, func: u8) -> Option<usize> {
    let pin = (pci_config_read(bus, dev, func, 0x3C) >> 8) as u8;
    if bus != 0 || !(1..=4).contains(&pin) {
        return None;
    }
    ioapic::pci_line(dev, pin)
}

/// Mask or unmask a PCI interrupt line at the IO-APIC.
pub fn irq_set_masked(line: usize, masked: bool) {
    ioapic::set_masked(line, masked);
}

/// The hardware number of a line (its GSI), for messages.
pub fn irq_number(line: usize) -> u32 {
    ioapic::pci_gsi(line)
}

pub fn pci_config_write(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    pci::config_write(bus, dev, func, offset, value);
}

/// Map one page of device MMIO (uncached) into the CURRENT (active) address
/// space. Idempotent. Returns `false` on failure.
pub fn map_user_device(virt: u64, phys: u64) -> bool {
    paging::map_user_device_idempotent(virt, phys)
}

/// Read `size` (1/2/4) bytes from an I/O port (mediated privileged I/O).
pub fn port_in(port: u16, size: u8) -> u32 {
    pci::port_in(port, size)
}

/// Write `size` (1/2/4) bytes to an I/O port (mediated privileged I/O).
pub fn port_out(port: u16, size: u8, value: u32) {
    pci::port_out(port, size, value);
}

/// In-kernel keyboard decode/buffer self-test (no hardware, no blocking).
pub fn keyboard_selftest() -> bool {
    keyboard::selftest()
}

/// Prepare a fresh thread stack to begin at `entry`; returns its saved RSP.
pub fn init_thread_stack(stack: &mut [u64], entry: extern "C" fn() -> !) -> u64 {
    context::init_stack(stack, entry)
}

/// Initialise `syscall`/`sysret` support (MSRs + per-CPU scratch).
pub fn init_syscalls() {
    syscall::init();
}

/// Set the per-process kernel stack used by BOTH the syscall entry path
/// (PERCPU) and ring 3 -> ring 0 interrupts (TSS RSP0), so a process is always
/// entered/preempted onto its own kernel stack.
pub fn set_kernel_stack(top: u64) {
    syscall::set_kernel_stack(top);
    gdt::set_rsp0(top);
}

/// Map a user-accessible page (`writable`/`executable` control W/NX).
pub fn map_user(virt: u64, phys: u64, writable: bool, executable: bool) -> bool {
    paging::map_user(virt, phys, writable, executable).is_ok()
}

/// Physical address `virt` maps to in the active address space, or `None`.
pub fn user_phys(virt: u64) -> Option<u64> {
    paging::user_phys(virt)
}

/// Whether `[virt, virt + len)` is fully mapped and user-accessible in the
/// active address space (and writable when `writable`). Used to validate every
/// user pointer before the kernel dereferences it.
pub fn user_range_ok(virt: u64, len: u64, writable: bool) -> bool {
    paging::user_range_ok(virt, len, writable)
}

/// Unmap one user page from the active address space (TLB flushed). Returns
/// `false` if it was not mapped. The physical frame is NOT freed here.
pub fn unmap_user(virt: u64) -> bool {
    paging::unmap_user(virt)
}

/// Enter ring 3 at `entry` with `user_stack_top`. Never returns.
///
/// # Safety
/// See [`syscall::enter_user`]: the mappings must be valid and user-accessible
/// and [`init_syscalls`] must have run.
pub unsafe fn enter_user(entry: u64, user_stack_top: u64) -> ! {
    unsafe { syscall::enter_user(entry, user_stack_top) }
}

/// Enter user mode with `arg` in the first argument register.
///
/// # Safety
/// See [`syscall::enter_user`].
pub unsafe fn enter_user_arg(entry: u64, user_stack_top: u64, arg: u64) -> ! {
    unsafe { syscall::enter_user_arg(entry, user_stack_top, arg) }
}

/// Set the thread pointer (FS base) user code sees. A non-canonical value is
/// ignored (it would fault on write); callers validate user input first.
pub fn set_tls(base: u64) {
    if let Ok(va) = x86_64::VirtAddr::try_new(base) {
        x86_64::registers::model_specific::FsBase::write(va);
    }
}

/// Let time pass once: enable interrupts, halt until the next one (the timer
/// tick at the latest), disable again. Used when only timed waiters remain.
pub fn idle_once() {
    // SAFETY: `sti; hlt; cli` only waits for an interrupt; the handlers are set
    // up and the kernel tolerates a tick here (ring-0 path: tick + EOI).
    unsafe { core::arch::asm!("sti; hlt; cli", options(nomem, nostack)) };
}

/// Switch CPU context: save current to `*save_rsp`, resume `next_rsp`.
///
/// # Safety
/// See [`context::switch`].
pub unsafe fn switch_context(save_rsp: *mut u64, next_rsp: u64) {
    // Every context parked in the kernel (blocked in a syscall, preempted by
    // the timer, a CPU's idle loop) leaves through a `swapgs` that expects
    // the "inside the kernel" GS state of the CPU it resumes on. The GS
    // MSRs belong to the CPU, not to the process — and a secondary CPU
    // reaches its idle loop without ever having run a `swapgs`. Resuming a
    // parked process there turned its closing `swapgs` the wrong way, and the
    // next `syscall` on that CPU wrote to address 0x8 in ring 0 (seen with
    // 4 CPUs, 0.49). Fresh processes leave through `enter_user`, which sets
    // the "user" state itself.
    syscall::gs_force_kernel_at_switch();
    unsafe { context::switch(save_rsp, next_rsp) }
}

pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `hlt` is always safe; it only stops the CPU until the next
        // interrupt. With interrupts masked this is an effective deadlock
        // signal for QEMU and a power-friendly idle on real hardware.
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Terminate the machine. Under QEMU this exits the emulator with a status
/// derived from `success`; on real hardware it halts.
pub fn exit(success: bool) -> ! {
    qemu::exit(if success {
        qemu::ExitCode::Success
    } else {
        qemu::ExitCode::Failed
    });
}
