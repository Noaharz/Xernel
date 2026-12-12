//! Interrupt Descriptor Table and CPU-exception handlers.
//!
//! All CPU exceptions get a handler so a fault prints a readable dump on the
//! serial console instead of silently triple-faulting. Double-fault and
//! page-fault handlers run on dedicated IST stacks (see [`super::gdt`]).
//!
//! Device IRQs (vectors 32+) are routed via the APIC and registered in
//! [`super::apic`]; this module owns only the architectural exception vectors.

use spin::Once;
use x86_64::PrivilegeLevel;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};
use x86_64::registers::control::Cr2;

use super::gdt;

static IDT: Once<InterruptDescriptorTable> = Once::new();

pub fn init() {
    let idt = IDT.call_once(|| {
        let mut idt = InterruptDescriptorTable::new();
        idt.divide_error.set_handler_fn(divide_error);
        idt.debug.set_handler_fn(debug);
        idt.non_maskable_interrupt.set_handler_fn(nmi);
        idt.breakpoint.set_handler_fn(breakpoint);
        idt.overflow.set_handler_fn(overflow);
        idt.bound_range_exceeded.set_handler_fn(bound_range);
        idt.invalid_opcode.set_handler_fn(invalid_opcode);
        idt.device_not_available.set_handler_fn(device_na);
        idt.invalid_tss.set_handler_fn(invalid_tss);
        idt.segment_not_present.set_handler_fn(segment_not_present);
        idt.stack_segment_fault.set_handler_fn(stack_segment);
        idt.general_protection_fault.set_handler_fn(gpf);
        idt.page_fault.set_handler_fn(page_fault);
        idt.x87_floating_point.set_handler_fn(x87);
        idt.alignment_check.set_handler_fn(alignment);
        idt.simd_floating_point.set_handler_fn(simd);

        // Device IRQs delivered via the LAPIC. The timer uses a naked entry
        // (full context save + preemption), so it is installed by raw address.
        // SAFETY: `timer_isr` is a valid interrupt entry that saves/restores all
        // state and ends in `iretq`.
        unsafe {
            idt[super::apic::TIMER_VECTOR]
                .set_handler_addr(x86_64::VirtAddr::new(super::apic::timer_isr as *const () as u64));
        }
        // PCI interrupt lines for user-space drivers (0.53): naked entries
        // of the same shape as the timer's.
        for (line, isr) in super::ioapic::PCI_ISRS.iter().enumerate() {
            // SAFETY: each is a valid interrupt entry ending in `iretq`.
            unsafe {
                idt[super::ioapic::PCI_VECTOR_BASE + line as u8].set_handler_addr(x86_64::VirtAddr::new(*isr as *const () as u64));
            }
        }
        idt[super::apic::SPURIOUS_VECTOR].set_handler_fn(super::apic::spurious_handler);
        idt[super::keyboard::KEYBOARD_VECTOR].set_handler_fn(super::keyboard::irq_handler);
        idt[super::apic::WAKE_VECTOR].set_handler_fn(super::apic::wake_handler);

        // SAFETY: these IST indices are configured with valid stacks in the TSS
        // before the IDT is loaded.
        unsafe {
            idt.double_fault
                .set_handler_fn(double_fault)
                .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
            idt.page_fault
                .set_handler_fn(page_fault)
                .set_stack_index(gdt::PAGE_FAULT_IST_INDEX);
        }
        idt
    });
    idt.load();
}

/// Did the fault happen in user mode? The saved `CS` selector carries the
/// privilege level of the interrupted code, and that single bit decides
/// everything below: a ring-3 fault is *one process misbehaving* and must cost
/// only that process, while a ring-0 fault means the kernel's own invariants
/// are broken and there is nothing safe left to continue with.
fn from_user(frame: &InterruptStackFrame) -> bool {
    frame.code_segment.rpl() == PrivilegeLevel::Ring3
}

/// Report a fatal exception: kill the process if it faulted in ring 3, panic if
/// the kernel itself faulted. Never returns to the faulting instruction — a
/// trap that the handler cannot repair would just fire again on `iretq`.
/// Architecture-neutral fault kind for an x86 exception vector (xabi::nr::fault).
const fn kind_of(vector: u64) -> u64 {
    use xabi::nr::fault;
    match vector {
        14 => fault::PAGE_FAULT,
        10..=13 | 17 => fault::PROTECTION,
        6 => fault::INVALID_OPCODE,
        0 | 4 | 5 | 16 | 19 => fault::ARITHMETIC,
        _ => fault::OTHER,
    }
}

fn record(frame: &InterruptStackFrame, vector: u64, addr: u64, code: u64) -> crate::process::Fault {
    crate::process::Fault {
        kind: kind_of(vector),
        addr,
        ip: frame.instruction_pointer.as_u64(),
        code,
        vector,
    }
}

fn fatal(frame: &InterruptStackFrame, msg: &str, vector: u64, code: Option<u64>) -> ! {
    if from_user(frame) {
        // A fault from user mode enters the kernel: take the kernel lock.
        crate::smp::bkl_lock();
        crate::println!(
            "[xernel] user fault: {} (error code {:#x}) at rip={:#x} rsp={:#x}",
            msg,
            code.unwrap_or(0),
            frame.instruction_pointer,
            frame.stack_pointer
        );
        // Leave the GS pair as the syscall path expects before abandoning
        // this process (see `syscall::gs_force_kernel`).
        super::syscall::gs_force_kernel();
        crate::process::fault_exit(msg, record(frame, vector, 0, code.unwrap_or(0)));
    }
    match code {
        Some(code) => panic!("CPU exception: {} (error code {:#x})\n{:#?}", msg, code, frame),
        None => panic!("CPU exception: {}\n{:#?}", msg, frame),
    }
}

macro_rules! trap {
    ($name:ident, $msg:literal, $vec:literal) => {
        extern "x86-interrupt" fn $name(frame: InterruptStackFrame) {
            fatal(&frame, $msg, $vec, None);
        }
    };
}

macro_rules! trap_err {
    ($name:ident, $msg:literal, $vec:literal) => {
        extern "x86-interrupt" fn $name(frame: InterruptStackFrame, code: u64) {
            fatal(&frame, $msg, $vec, Some(code));
        }
    };
}

trap!(divide_error, "#DE divide error", 0);
trap!(debug, "#DB debug", 1);
trap!(nmi, "NMI", 2);
trap!(overflow, "#OF overflow", 4);
trap!(bound_range, "#BR bound range exceeded", 5);
trap!(invalid_opcode, "#UD invalid opcode", 6);
trap!(device_na, "#NM device not available", 7);
trap!(x87, "#MF x87 floating point", 16);
trap!(simd, "#XM SIMD floating point", 19);
trap_err!(invalid_tss, "#TS invalid TSS", 10);
trap_err!(segment_not_present, "#NP segment not present", 11);
trap_err!(stack_segment, "#SS stack-segment fault", 12);
trap_err!(gpf, "#GP general protection fault", 13);
trap_err!(alignment, "#AC alignment check", 17);

extern "x86-interrupt" fn breakpoint(frame: InterruptStackFrame) {
    // Non-fatal: log and continue. Useful as a sanity check (`int3`).
    crate::println!("[xernel] #BP breakpoint at {:#x}", frame.instruction_pointer);
}

extern "x86-interrupt" fn double_fault(frame: InterruptStackFrame, code: u64) -> ! {
    panic!("CPU exception: #DF double fault (error code {code:#x})\n{frame:#?}");
}

extern "x86-interrupt" fn page_fault(frame: InterruptStackFrame, code: PageFaultErrorCode) {
    let addr = Cr2::read().map(|a| a.as_u64()).unwrap_or(u64::MAX);
    if from_user(&frame) {
        crate::smp::bkl_lock();
        // A ring-3 page fault is a normal, expected event in a system with
        // address-space isolation: the process touched something that is not
        // its own. Print the faulting address (that is the useful half of the
        // report) and let the process die alone.
        crate::println!("[xernel] user fault: #PF at {addr:#x}, code {code:?}");
        super::syscall::gs_force_kernel();
        let f = record(&frame, 14, addr, code.bits());
        crate::process::fault_exit("#PF page fault", f);
    }
    panic!("CPU exception: #PF page fault at {addr:#x}, code {code:?}\n{frame:#?}");
}
