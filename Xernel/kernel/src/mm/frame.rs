//! Physical frame allocator.
//!
//! Fed with the usable physical-memory regions discovered by the architecture
//! layer. One bit per 4 KiB frame (1 = in use), kept **in physical memory
//! itself** (carved from the largest region, reached through the HHDM) — not on
//! the kernel heap, so its size follows the machine's RAM and nothing grows at
//! runtime.
//!
//! Since 0.40 freed frames are reused for *every* kind of request: single
//! frames and contiguous runs (DMA buffers, shared frame objects) are both
//! searched in the bitmap. Until then contiguous runs only came from a bump
//! pointer, and frames freed back went onto a heap `Vec` that only single-frame
//! requests drained — every shared frame consumed fresh memory for good and
//! grew the kernel heap a little.

use alloc::vec::Vec;

use spin::Mutex;

pub const FRAME_SIZE: u64 = 4096;

/// A half-open physical range `[start, end)`, in bytes.
#[derive(Copy, Clone, Debug)]
pub struct Region {
    pub start: u64,
    pub end: u64,
}

impl Region {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }
}

/// A usable region and where its frames start in the global bit index.
#[derive(Copy, Clone)]
struct Span {
    start: u64,
    frames: u64,
    first_bit: u64,
}

pub struct PhysFrameAllocator {
    spans: Vec<Span>,
    /// The bitmap, as a kernel virtual address (HHDM) of `words` u64s.
    bits: *mut u64,
    words: u64,
    total_frames: u64,
    in_use: u64,
    /// Next-fit hint (a bit index) for single-frame allocations.
    hint: u64,
}

// SAFETY: `bits` points at memory only this allocator touches, and every
// access goes through the global `Mutex`.
unsafe impl Send for PhysFrameAllocator {}

impl PhysFrameAllocator {
    fn new(mut regions: Vec<Region>, hhdm: u64) -> Option<Self> {
        for r in &mut regions {
            r.start = (r.start + FRAME_SIZE - 1) & !(FRAME_SIZE - 1);
            r.end &= !(FRAME_SIZE - 1);
        }
        regions.retain(|r| r.end > r.start);
        regions.sort_unstable_by_key(|r| r.start);
        let total: u64 = regions.iter().map(|r| (r.end - r.start) / FRAME_SIZE).sum();
        let words = total.div_ceil(64);
        let bitmap_frames = (words * 8).div_ceil(FRAME_SIZE);

        // Carve the bitmap from the front of the largest region.
        let big = (0..regions.len()).max_by_key(|&i| regions[i].end - regions[i].start)?;
        if (regions[big].end - regions[big].start) / FRAME_SIZE <= bitmap_frames {
            return None;
        }
        let bitmap_phys = regions[big].start;
        regions[big].start += bitmap_frames * FRAME_SIZE;

        let mut spans = Vec::with_capacity(regions.len());
        let mut first_bit = 0;
        for r in &regions {
            let frames = (r.end - r.start) / FRAME_SIZE;
            spans.push(Span { start: r.start, frames, first_bit });
            first_bit += frames;
        }
        let bits = (bitmap_phys + hhdm) as *mut u64;
        // SAFETY: the bitmap frames were usable RAM, now reserved for this; the
        // HHDM maps them.
        unsafe { core::ptr::write_bytes(bits, 0, words as usize) };
        // Bits past the last frame stay "in use" so no search ever hands them out.
        let real = first_bit;
        let mut a = Self { spans, bits, words, total_frames: real, in_use: 0, hint: 0 };
        for b in real..words * 64 {
            a.set(b, true);
        }
        Some(a)
    }

    fn get(&self, bit: u64) -> bool {
        // SAFETY: `bit < words * 64` at every call site.
        unsafe { (*self.bits.add((bit / 64) as usize) >> (bit % 64)) & 1 != 0 }
    }

    fn set(&mut self, bit: u64, used: bool) {
        // SAFETY: as in `get`.
        unsafe {
            let w = self.bits.add((bit / 64) as usize);
            if used {
                *w |= 1 << (bit % 64);
            } else {
                *w &= !(1 << (bit % 64));
            }
        }
    }

    fn phys_of(&self, bit: u64) -> u64 {
        let s = self.spans.iter().rev().find(|s| s.first_bit <= bit).expect("bit in a span");
        s.start + (bit - s.first_bit) * FRAME_SIZE
    }

    fn bit_of(&self, pa: u64) -> Option<u64> {
        self.spans
            .iter()
            .find(|s| pa >= s.start && pa < s.start + s.frames * FRAME_SIZE)
            .map(|s| s.first_bit + (pa - s.start) / FRAME_SIZE)
    }

    /// Allocate one frame, returning its physical base address.
    pub fn alloc(&mut self) -> Option<u64> {
        let n = self.words;
        for k in 0..n {
            let wi = (self.hint / 64 + k) % n;
            // SAFETY: `wi < words`.
            let w = unsafe { *self.bits.add(wi as usize) };
            if w != u64::MAX {
                let bit = wi * 64 + u64::from((!w).trailing_zeros());
                self.set(bit, true);
                self.in_use += 1;
                self.hint = bit;
                return Some(self.phys_of(bit));
            }
        }
        None
    }

    /// Allocate `n` physically *contiguous* frames, returning the base address.
    /// Searches free runs anywhere (a run never crosses a region boundary).
    /// Needed for DMA buffers / virtqueues and shared frame objects.
    pub fn alloc_contiguous(&mut self, n: u64) -> Option<u64> {
        if n == 0 {
            return None;
        }
        if n == 1 {
            return self.alloc();
        }
        for si in 0..self.spans.len() {
            let s = self.spans[si];
            let mut run = 0;
            for i in 0..s.frames {
                if self.get(s.first_bit + i) {
                    run = 0;
                    continue;
                }
                run += 1;
                if run == n {
                    let first = s.first_bit + i + 1 - n;
                    for b in first..first + n {
                        self.set(b, true);
                    }
                    self.in_use += n;
                    return Some(s.start + (i + 1 - n) * FRAME_SIZE);
                }
            }
        }
        None
    }

    /// Return a previously allocated frame to the pool. Freeing a frame that is
    /// not allocated (or not ours) is ignored rather than corrupting the count.
    pub fn free(&mut self, pa: u64) {
        let Some(bit) = self.bit_of(pa) else {
            return;
        };
        if self.get(bit) {
            self.set(bit, false);
            self.in_use -= 1;
        }
    }

    /// `(frames_in_use, total_frames)`.
    pub fn stats(&self) -> (u64, u64) {
        (self.in_use, self.total_frames)
    }
}

static ALLOCATOR: Mutex<Option<PhysFrameAllocator>> = Mutex::new(None);

/// Initialise the global frame allocator from the usable regions. Requires the
/// kernel heap (for the small region list) and the HHDM.
pub fn init(regions: impl Iterator<Item = Region>) {
    let regions: Vec<Region> = regions.collect();
    *ALLOCATOR.lock() = PhysFrameAllocator::new(regions, crate::arch::hhdm_offset());
}

pub fn alloc() -> Option<u64> {
    ALLOCATOR.lock().as_mut().and_then(PhysFrameAllocator::alloc)
}

/// Allocate `n` physically contiguous frames; returns the base physical address.
pub fn alloc_contiguous(n: u64) -> Option<u64> {
    ALLOCATOR.lock().as_mut().and_then(|a| a.alloc_contiguous(n))
}

pub fn free(pa: u64) {
    if let Some(a) = ALLOCATOR.lock().as_mut() {
        a.free(pa);
    }
}

pub fn stats() -> (u64, u64) {
    ALLOCATOR.lock().as_ref().map_or((0, 0), PhysFrameAllocator::stats)
}
