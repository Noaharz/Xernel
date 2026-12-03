//! Global Descriptor Table + Task State Segment.
//!
//! We run a flat segmentation model (segments cover the whole address space);
//! the GDT exists only because long mode still requires valid code/data
//! selectors and a TSS. The TSS carries:
//!   - Interrupt Stack Table (IST) entries, so double faults and page faults
//!     switch to known-good stacks even if the kernel stack is corrupt.
//!   - `privilege_stack_table[0]` (RSP0), the stack the CPU switches to when an
//!     interrupt is taken while running in ring 3. Without it, the first timer
//!     IRQ during a user program triple-faults.
//!
//! The descriptor order (kernel-code, kernel-data, user-data, user-code) is
//! exactly what `syscall`/`sysret` expect; see `super::syscall`.

use core::ptr::addr_of;

use spin::Once;
use x86_64::instructions::segmentation::{Segment, CS, SS};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
pub const PAGE_FAULT_IST_INDEX: u16 = 1;

const IST_STACK_SIZE: usize = 4096 * 5;
const KERNEL_STACK_SIZE: usize = 4096 * 5;

static mut DF_STACK: [u8; IST_STACK_SIZE] = [0; IST_STACK_SIZE];
static mut PF_STACK: [u8; IST_STACK_SIZE] = [0; IST_STACK_SIZE];
/// Stack the CPU switches to on a ring 3 -> ring 0 interrupt (TSS RSP0).
static mut RSP0_STACK: [u8; KERNEL_STACK_SIZE] = [0; KERNEL_STACK_SIZE];

#[derive(Clone, Copy)]
pub struct Selectors {
    pub kernel_code: SegmentSelector,
    pub kernel_data: SegmentSelector,
    pub user_code: SegmentSelector,
    pub user_data: SegmentSelector,
    pub tss: SegmentSelector,
}

// The TSS is `static mut` because RSP0 (the kernel stack used on ring 3 -> ring
// 0 interrupts) is updated per process by the scheduler. One per CPU (since
// 0.48): each CPU only ever writes its own; the CPU reads RSP0 by hardware.
const NO_TSS: TaskStateSegment = TaskStateSegment::new();
static mut TSS: [TaskStateSegment; crate::smp::MAX_CPUS] = [NO_TSS; crate::smp::MAX_CPUS];
static GDT: [Once<(GlobalDescriptorTable, Selectors)>; crate::smp::MAX_CPUS] =
    [const { Once::new() }; crate::smp::MAX_CPUS];

/// Top-of-stack address for a stack array. x86 stacks grow downward, so this
/// points one past the end of the backing array.
fn stack_top(stack: *const u8, size: usize) -> VirtAddr {
    VirtAddr::from_ptr(stack) + size as u64
}

/// The default kernel stack for ring 3 -> ring 0 interrupt transitions (RSP0),
/// used until the scheduler assigns each process its own.
pub fn rsp0() -> VirtAddr {
    stack_top(addr_of!(RSP0_STACK).cast(), KERNEL_STACK_SIZE)
}

/// Set the kernel stack this CPU switches to on a ring 3 -> ring 0 interrupt
/// (TSS RSP0). Called by the scheduler so each process is preempted onto its
/// own kernel stack.
pub fn set_rsp0(top: u64) {
    let cpu = super::cpu_id();
    // SAFETY: only this CPU writes its own TSS; a 64-bit aligned write is not
    // torn from the CPU's point of view.
    unsafe {
        // The TSS is `packed(4)`, so the field is not 8-byte aligned -> unaligned.
        core::ptr::addr_of_mut!(TSS[cpu].privilege_stack_table[0]).write_unaligned(VirtAddr::new(top));
    }
}

pub fn selectors() -> Selectors {
    GDT[0].get().expect("gdt not initialised").1
}

/// GDT and TSS of the bootstrap CPU (static stacks).
pub fn init() {
    let df = stack_top(addr_of!(DF_STACK).cast(), IST_STACK_SIZE);
    let pf = stack_top(addr_of!(PF_STACK).cast(), IST_STACK_SIZE);
    load(0, df, pf, rsp0());
}

/// GDT and TSS of secondary CPU `cpu` (SMP, 0.48): its own fault stacks from
/// the kernel heap (never freed — a CPU stays for good).
pub fn init_secondary(cpu: usize) {
    let stack = || {
        let v: alloc::vec::Vec<u8> = alloc::vec![0; IST_STACK_SIZE];
        let top = v.as_ptr() as u64 + IST_STACK_SIZE as u64;
        core::mem::forget(v);
        VirtAddr::new(top & !0xf)
    };
    let (df, pf, rsp0) = (stack(), stack(), stack());
    load(cpu, df, pf, rsp0);
}

fn load(cpu: usize, df: VirtAddr, pf: VirtAddr, rsp0: VirtAddr) {
    // SAFETY: runs once per CPU before anything reads its TSS; raw-pointer
    // writes (no `&mut` to the static).
    unsafe {
        // TSS is `packed(4)`; its VirtAddr fields are unaligned -> write_unaligned.
        core::ptr::addr_of_mut!(TSS[cpu].interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize]).write_unaligned(df);
        core::ptr::addr_of_mut!(TSS[cpu].interrupt_stack_table[PAGE_FAULT_IST_INDEX as usize]).write_unaligned(pf);
        core::ptr::addr_of_mut!(TSS[cpu].privilege_stack_table[0]).write_unaligned(rsp0);
    }

    let (gdt, selectors) = GDT[cpu].call_once(|| {
        let mut gdt = GlobalDescriptorTable::new();
        // Order matters for syscall/sysret: kernel code, kernel data, then user
        // data, user code. Do not reorder. Same order on every CPU, so the
        // selectors are the same everywhere.
        let kernel_code = gdt.append(Descriptor::kernel_code_segment());
        let kernel_data = gdt.append(Descriptor::kernel_data_segment());
        let user_data = gdt.append(Descriptor::user_data_segment());
        let user_code = gdt.append(Descriptor::user_code_segment());
        // The descriptor only captures the TSS base address at build time; no
        // live reference to the (mutable) TSS is kept afterward.
        // SAFETY: the TSS is initialised above and lives for the whole kernel.
        let tss_ref: &'static TaskStateSegment = unsafe { &*core::ptr::addr_of!(TSS[cpu]) };
        let tss = gdt.append(Descriptor::tss_segment(tss_ref));
        (
            gdt,
            Selectors {
                kernel_code,
                kernel_data,
                user_code,
                user_data,
                tss,
            },
        )
    });

    gdt.load();
    // SAFETY: the selectors index descriptors in the GDT we just loaded, and
    // the TSS is a valid 'static object with initialised IST/RSP0 stacks.
    unsafe {
        CS::set_reg(selectors.kernel_code);
        SS::set_reg(selectors.kernel_data);
        load_tss(selectors.tss);
    }
}
