//! Memory management.
//!
//! Layering (built up across phase 1):
//!   1. **Early heap** — a fixed region in `.bss`, mapped by the bootloader as
//!      part of the kernel image. Available immediately so the rest of the
//!      kernel can use `alloc` before we own the page tables. Set up by
//!      [`init_early_heap`].
//!   2. **Frame allocator** — hands out physical frames from the Limine memory
//!      map (`mm::frame`).
//!   3. **Paging** — `OffsetPageTable` over the bootloader's higher-half direct
//!      map (`mm::paging`).
//!
//! Once (2) is up, the heap grows with physically contiguous frame runs
//! (since 0.43); the early region stays as the bootstrap arena.

pub mod frame;
pub mod paging;

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{addr_of_mut, NonNull};

use linked_list_allocator::Heap;
use spin::Mutex;

/// The kernel heap (since 0.43): a list of regions, each its own
/// first-fit heap. Region 0 is the bootstrap arena in `.bss`; when no region
/// can serve a request, the heap **grows** by a physically contiguous run of
/// frames reached through the HHDM (the same on every architecture), and a
/// grown region that becomes empty again goes back to the frame pool.
/// Until 0.42 the heap was fixed at 1 MiB.
struct KernelHeap {
    regions: Mutex<[Option<Region>; MAX_REGIONS]>,
}

struct Region {
    heap: Heap,
    start: usize,
    size: usize,
    /// Physical base of a grown region (None: the bootstrap arena).
    phys: Option<u64>,
}

const MAX_REGIONS: usize = 64;
/// Smallest growth step; a bigger request grows by what it needs.
const GROW_MIN: usize = 256 * 1024;

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap { regions: Mutex::new([const { None }; MAX_REGIONS]) };

impl KernelHeap {
    /// Add a region of fresh frames big enough for `layout`; its index.
    fn grow(regions: &mut [Option<Region>; MAX_REGIONS], layout: Layout) -> Option<usize> {
        let slot = regions.iter().position(Option::is_none)?;
        let need = layout.size() + layout.align() + 64;
        let size = need.max(GROW_MIN).next_multiple_of(frame::FRAME_SIZE as usize);
        let phys = frame::alloc_contiguous(size as u64 / frame::FRAME_SIZE)?;
        let start = (phys + crate::arch::hhdm_offset()) as usize;
        let mut heap = Heap::empty();
        // SAFETY: fresh frames, ours alone, mapped by the HHDM.
        unsafe { heap.init(start as *mut u8, size) };
        regions[slot] = Some(Region { heap, start, size, phys: Some(phys) });
        Some(slot)
    }
}

// SAFETY: every region is only touched under the mutex; pointers handed out
// lie inside exactly one region (found again by address on `dealloc`).
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut regions = self.regions.lock();
        for r in regions.iter_mut().flatten() {
            if let Ok(p) = r.heap.allocate_first_fit(layout) {
                return p.as_ptr();
            }
        }
        let Some(i) = Self::grow(&mut regions, layout) else {
            return core::ptr::null_mut();
        };
        regions[i].as_mut().and_then(|r| r.heap.allocate_first_fit(layout).ok()).map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut regions = self.regions.lock();
        let a = ptr as usize;
        let Some(i) = regions.iter().position(|r| r.as_ref().is_some_and(|r| a >= r.start && a < r.start + r.size)) else {
            return;
        };
        let r = regions[i].as_mut().expect("found above");
        // SAFETY: `ptr` came from this region's heap with this layout.
        unsafe { r.heap.deallocate(NonNull::new_unchecked(ptr), layout) };
        if r.heap.used() == 0 {
            if let Some(phys) = r.phys {
                let frames = r.size as u64 / frame::FRAME_SIZE;
                regions[i] = None;
                for k in 0..frames {
                    frame::free(phys + k * frame::FRAME_SIZE);
                }
            }
        }
    }
}

/// Size of the bootstrap heap carved out of `.bss`.
const EARLY_HEAP_SIZE: usize = 1024 * 1024; // 1 MiB

static mut EARLY_HEAP: [u8; EARLY_HEAP_SIZE] = [0; EARLY_HEAP_SIZE];

/// Initialise the bootstrap heap. Must be called exactly once, early in boot,
/// before any allocation occurs.
pub fn init_early_heap() {
    // SAFETY: `EARLY_HEAP` is a private static touched only here, before any
    // other code can allocate, so there is no aliasing. The region lives in
    // `.bss` and is therefore mapped and zeroed by the bootloader.
    let start = addr_of_mut!(EARLY_HEAP).cast::<u8>();
    let mut heap = Heap::empty();
    // SAFETY: as above.
    unsafe { heap.init(start, EARLY_HEAP_SIZE) };
    ALLOCATOR.regions.lock()[0] = Some(Region { heap, start: start as usize, size: EARLY_HEAP_SIZE, phys: None });
}

/// Build the physical frame allocator from the regions the architecture layer
/// reports as usable. Requires [`init_early_heap`] to have run.
pub fn init_frames() {
    frame::init(crate::arch::usable_regions().map(|(start, end)| frame::Region::new(start, end)));
}

/// Bytes of kernel heap currently allocated.
pub fn heap_used() -> usize {
    ALLOCATOR.regions.lock().iter().flatten().map(|r| r.heap.used()).sum()
}

/// Bytes the kernel heap spans right now (bootstrap arena + grown regions).
pub fn heap_size() -> usize {
    ALLOCATOR.regions.lock().iter().flatten().map(|r| r.size).sum()
}

/// Log a one-line summary of physical memory.
pub fn report() {
    let (in_use, total) = frame::stats();
    crate::println!(
        "[xernel] phys: {} MiB usable ({} frames, {} in use)",
        total * frame::FRAME_SIZE / (1024 * 1024),
        total,
        in_use,
    );
}
