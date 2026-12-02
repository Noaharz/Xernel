//! C scalar types as the LP64 ABIs define them (x86_64 System V, AArch64
//! AAPCS64 — the ABIs the C side is compiled for). Kept explicit so the C
//! headers and this crate agree by construction. The one difference between
//! the two: plain `char` is signed on x86_64 and unsigned on AArch64.

#[cfg(target_arch = "x86_64")]
pub type c_char = i8;
#[cfg(not(target_arch = "x86_64"))]
pub type c_char = u8;
pub type c_int = i32;
pub type c_uint = u32;
pub type c_long = i64;
pub type c_ulong = u64;
pub type c_longlong = i64;
pub type c_ulonglong = u64;
pub type size_t = usize;
pub type ssize_t = isize;
pub type intptr_t = isize;
pub type pid_t = i32;
pub type c_void = core::ffi::c_void;

/// Length of a NUL-terminated string.
///
/// # Safety
/// `s` must point to a readable NUL-terminated string.
pub(crate) unsafe fn cstr_len(s: *const c_char) -> usize {
    let mut n = 0;
    // SAFETY: caller guarantees a terminator within the readable range.
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}
