//! The IO-APIC: routes external interrupt lines (GSIs) to LAPIC vectors.
//!
//! Used by the keyboard (GSI 1, edge) and since 0.53 by user-space drivers:
//! the PCI INTx lines. On QEMU `q35` the ICH9 chipset delivers PIRQ A–H on
//! GSI 16–23 — level-triggered, active-low. Its default routing sends
//! device `slot` (0–24), pin `p` (1–4) to PIRQ `E + (slot + p - 1) % 4`
//! (A–D are kept for PCIe ports). Slots 25–31 are the chipset's own, routed
//! by its D25IR–D31IR registers: not offered.
//! The IO-APIC base is the PC standard address (an ACPI MADT parse would
//! discover it; see the open points).

use spin::Mutex;

use super::paging;

const IOAPIC_PHYS: u64 = 0xFEC0_0000;
const IOAPIC_VIRT: u64 = 0xffff_9300_0000_0000;

/// First GSI of the PCI lines and how many there are (PIRQ A–H).
const PCI_GSI_BASE: u32 = 16;
pub const PCI_LINES: usize = 8;
/// LAPIC vectors of the PCI lines: `PCI_VECTOR_BASE + line`.
pub const PCI_VECTOR_BASE: u8 = 0x30;

const RTE_LEVEL: u32 = 1 << 15;
const RTE_ACTIVE_LOW: u32 = 1 << 13;
const RTE_MASKED: u32 = 1 << 16;

/// IOREGSEL/IOWIN are a register pair: one access at a time, from any CPU.
/// Taken only with interrupts off (interrupt handlers and syscalls).
static LOCK: Mutex<()> = Mutex::new(());

fn write(reg: u32, value: u32) {
    // SAFETY: IOAPIC MMIO is mapped at IOAPIC_VIRT (uncached). IOREGSEL is at
    // offset 0, IOWIN at offset 0x10 (4 u32s further).
    unsafe {
        let base = IOAPIC_VIRT as *mut u32;
        base.write_volatile(reg);
        base.add(4).write_volatile(value);
    }
}

/// Program redirection entry `gsi` (destination: APIC id 0).
pub fn route(gsi: u32, low: u32) {
    let _g = LOCK.lock();
    write(0x10 + 2 * gsi + 1, 0);
    write(0x10 + 2 * gsi, low);
}

fn pci_entry(line: usize, masked: bool) -> u32 {
    u32::from(PCI_VECTOR_BASE) + line as u32 | RTE_LEVEL | RTE_ACTIVE_LOW | if masked { RTE_MASKED } else { 0 }
}

/// Map the IO-APIC; every PCI line starts masked.
pub fn init() {
    paging::map_mmio(IOAPIC_VIRT, IOAPIC_PHYS).expect("map IO-APIC MMIO");
    for line in 0..PCI_LINES {
        route(PCI_GSI_BASE + line as u32, pci_entry(line, true));
    }
}

/// The PCI line (PIRQ index) of device `dev`, interrupt pin `pin` (1–4)
/// on bus 0; `None` for the chipset's own slots.
pub fn pci_line(dev: u8, pin: u8) -> Option<usize> {
    (dev <= 24).then(|| 4 + (usize::from(dev) + usize::from(pin) - 1) % 4)
}

/// The GSI number of a PCI line (for messages).
pub fn pci_gsi(line: usize) -> u32 {
    PCI_GSI_BASE + line as u32
}

pub fn set_masked(line: usize, masked: bool) {
    if line < PCI_LINES {
        route(PCI_GSI_BASE + line as u32, pci_entry(line, masked));
    }
}

/// A PCI line fired: hand it to the kernel's IRQ layer (which masks it until
/// the drivers have acknowledged), then EOI.
fn fired(line: usize) {
    crate::irq::hardware(line);
    super::apic::eoi();
}

macro_rules! pci_isr {
    ($($name:ident $kernel:ident $user:ident $line:literal),* $(,)?) => {
        $(
            extern "C" fn $kernel() {
                fired($line);
            }

            /// From user mode: deliver at once (a driver may be waiting),
            /// like a timer preemption.
            extern "C" fn $user() {
                fired($line);
                crate::process::preempt();
            }

            /// Naked entry, the same shape as `apic::timer_isr`.
            #[unsafe(naked)]
            pub unsafe extern "C" fn $name() {
                core::arch::naked_asm!(
                    "test byte ptr [rsp + 8], 3",
                    "jnz 2f",
                    "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
                    "push r8", "push r9", "push r10", "push r11",
                    "call {kernel}",
                    "pop r11", "pop r10", "pop r9", "pop r8", "pop rdi",
                    "pop rsi", "pop rdx", "pop rcx", "pop rax",
                    "iretq",
                    "2:",
                    "swapgs",
                    "push rax", "push rbx", "push rcx", "push rdx", "push rsi",
                    "push rdi", "push rbp", "push r8", "push r9", "push r10",
                    "push r11", "push r12", "push r13", "push r14", "push r15",
                    "call {user}",
                    "pop r15", "pop r14", "pop r13", "pop r12", "pop r11",
                    "pop r10", "pop r9", "pop r8", "pop rbp", "pop rdi",
                    "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
                    "swapgs",
                    "iretq",
                    kernel = sym $kernel,
                    user = sym $user,
                )
            }
        )*
        /// The entries of the PCI lines, by line.
        pub const PCI_ISRS: [unsafe extern "C" fn(); PCI_LINES] = [$($name),*];
    };
}

pci_isr! {
    pci_isr0 pci_k0 pci_u0 0,
    pci_isr1 pci_k1 pci_u1 1,
    pci_isr2 pci_k2 pci_u2 2,
    pci_isr3 pci_k3 pci_u3 3,
    pci_isr4 pci_k4 pci_u4 4,
    pci_isr5 pci_k5 pci_u5 5,
    pci_isr6 pci_k6 pci_u6 6,
    pci_isr7 pci_k7 pci_u7 7,
}
