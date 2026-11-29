//! `time.h` (clocks) and `sys/utsname.h`, `sysconf` from `unistd.h`.
//!
//! Only monotonic time exists: Xernel has no real-time clock driver yet, so
//! `CLOCK_REALTIME` is refused with `EINVAL` instead of inventing a wall clock.

use crate::errno;
use crate::types::{c_char, c_int, c_long};
use xabi::nr::{info, info_str};

pub type time_t = i64;
pub type clockid_t = c_int;

pub const CLOCK_REALTIME: clockid_t = 0;
pub const CLOCK_MONOTONIC: clockid_t = 1;
pub const CLOCK_BOOTTIME: clockid_t = 7;

#[repr(C)]
pub struct timespec {
    pub tv_sec: time_t,
    pub tv_nsec: c_long,
}

fn monotonic(id: clockid_t) -> bool {
    id == CLOCK_MONOTONIC || id == CLOCK_BOOTTIME
}

unsafe fn store(ts: *mut timespec, ns: u64) {
    if !ts.is_null() {
        // SAFETY: C contract — a non-null `ts` is writable.
        unsafe {
            (*ts).tv_sec = (ns / 1_000_000_000) as time_t;
            (*ts).tv_nsec = (ns % 1_000_000_000) as c_long;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn clock_gettime(id: clockid_t, ts: *mut timespec) -> c_int {
    if !monotonic(id) {
        errno::set(errno::EINVAL);
        return -1;
    }
    match xstd::time::monotonic_ns() {
        // SAFETY: forwarded C contract.
        Ok(ns) => unsafe {
            store(ts, ns);
            0
        },
        Err(_) => {
            errno::set(errno::ENOSYS); // this machine's clock is uncalibrated
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn clock_getres(id: clockid_t, ts: *mut timespec) -> c_int {
    if !monotonic(id) {
        errno::set(errno::EINVAL);
        return -1;
    }
    match xstd::time::resolution_ns() {
        // SAFETY: forwarded C contract.
        Ok(ns) => unsafe {
            store(ts, ns);
            0
        },
        Err(_) => {
            errno::set(errno::ENOSYS);
            -1
        }
    }
}

pub const _SC_PAGESIZE: c_int = 30;
pub const _SC_NPROCESSORS_CONF: c_int = 83;
pub const _SC_NPROCESSORS_ONLN: c_int = 84;
pub const _SC_PHYS_PAGES: c_int = 85;
pub const _SC_AVPHYS_PAGES: c_int = 86;

#[no_mangle]
pub extern "C" fn sysconf(name: c_int) -> c_long {
    let key = match name {
        _SC_PAGESIZE => info::PAGE_SIZE,
        _SC_NPROCESSORS_CONF => info::CPU_COUNT,
        // Xernel schedules on exactly one CPU today, whatever is present.
        _SC_NPROCESSORS_ONLN => return 1,
        _SC_PHYS_PAGES | _SC_AVPHYS_PAGES => {
            let page = xstd::sysinfo::get(info::PAGE_SIZE);
            let total = xstd::sysinfo::get(info::RAM_TOTAL);
            let used = xstd::sysinfo::get(info::RAM_USED);
            return match (page, total, used) {
                (Ok(p), Ok(t), _) if name == _SC_PHYS_PAGES && p != 0 => (t / p) as c_long,
                (Ok(p), Ok(t), Ok(u)) if p != 0 => (t.saturating_sub(u) / p) as c_long,
                _ => {
                    errno::set(errno::EIO);
                    -1
                }
            };
        }
        _ => {
            errno::set(errno::EINVAL);
            return -1;
        }
    };
    xstd::sysinfo::get(key).map_or(-1, |v| v as c_long)
}

const UTS_LEN: usize = 65;

#[repr(C)]
pub struct utsname {
    pub sysname: [c_char; UTS_LEN],
    pub nodename: [c_char; UTS_LEN],
    pub release: [c_char; UTS_LEN],
    pub version: [c_char; UTS_LEN],
    pub machine: [c_char; UTS_LEN],
}

fn put(dst: &mut [c_char; UTS_LEN], src: &[u8]) {
    let n = src.len().min(UTS_LEN - 1);
    for (d, &b) in dst.iter_mut().zip(&src[..n]) {
        *d = b as c_char;
    }
    dst[n] = 0;
}

/// `release` is the kernel phase (e.g. "0.31.0"), `version` the CPU name,
/// `machine` the architecture. There is no host name yet: `nodename` is "xernel".
#[no_mangle]
pub unsafe extern "C" fn uname(u: *mut utsname) -> c_int {
    if u.is_null() {
        errno::set(errno::EFAULT);
        return -1;
    }
    let mut ver = [0u8; 64];
    let Ok(n) = xstd::sysinfo::get_str(info_str::VERSION, &mut ver) else {
        errno::set(errno::EIO);
        return -1;
    };
    // "Xernel <release> <machine>"
    let ver = &ver[..n.min(ver.len())];
    let mut words = ver.split(|&b| b == b' ');
    let sys = words.next().unwrap_or(b"Xernel");
    let rel = words.next().unwrap_or(b"");
    let mach = words.next().unwrap_or(b"");
    let mut cpu = [0u8; 64];
    let cn = xstd::sysinfo::get_str(info_str::CPU_NAME, &mut cpu).unwrap_or(0).min(cpu.len());
    // SAFETY: C contract — `u` points to a writable utsname.
    let u = unsafe { &mut *u };
    put(&mut u.sysname, sys);
    put(&mut u.nodename, b"xernel");
    put(&mut u.release, rel);
    put(&mut u.version, &cpu[..cn]);
    put(&mut u.machine, mach);
    0
}
