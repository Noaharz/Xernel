//! `time.h` (clocks) and `sys/utsname.h`, `sysconf` from `unistd.h`.
//!
//! Since 0.45 there is a wall clock (`REALTIME`, UTC; the date comes from
//! the firmware at boot). Time zones do not exist: `localtime` is UTC.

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
    let now = match id {
        CLOCK_REALTIME => xstd::time::realtime_ns(),
        _ if monotonic(id) => xstd::time::monotonic_ns(),
        _ => {
            errno::set(errno::EINVAL);
            return -1;
        }
    };
    match now {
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
    if !monotonic(id) && id != CLOCK_REALTIME {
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

/// Where a process keeps a `Clock` cap, if someone gave it one (the root's
/// slot, `xabi::cap::ROOT_CLOCK_SLOT`). Without it: `EPERM`.
const CLOCK_SLOT: u64 = xabi::cap::ROOT_CLOCK_SLOT;

#[no_mangle]
pub unsafe extern "C" fn clock_settime(id: clockid_t, ts: *const timespec) -> c_int {
    if id != CLOCK_REALTIME || ts.is_null() {
        errno::set(errno::EINVAL);
        return -1;
    }
    // SAFETY: C contract — `ts` points at a timespec.
    let t = unsafe { &*ts };
    if t.tv_sec < 0 || !(0..1_000_000_000).contains(&t.tv_nsec) {
        errno::set(errno::EINVAL);
        return -1;
    }
    let ns = (t.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(t.tv_nsec as u64);
    match xstd::time::set_realtime(CLOCK_SLOT, ns) {
        Ok(()) => 0,
        Err(_) => {
            errno::set(errno::EPERM);
            -1
        }
    }
}

/// `time()`: seconds since the epoch, `-1` (+ `ENOSYS`) if the date is unknown.
#[no_mangle]
pub unsafe extern "C" fn time(out: *mut time_t) -> time_t {
    let t = match xstd::time::realtime_ns() {
        Ok(ns) => (ns / 1_000_000_000) as time_t,
        Err(_) => {
            errno::set(errno::ENOSYS);
            -1
        }
    };
    if !out.is_null() {
        // SAFETY: C contract.
        unsafe { *out = t };
    }
    t
}

#[repr(C)]
pub struct timeval {
    pub tv_sec: time_t,
    pub tv_usec: c_long,
}

/// `gettimeofday(tv, tz)`; `tz` is ignored (no time zones: UTC).
#[no_mangle]
pub unsafe extern "C" fn gettimeofday(tv: *mut timeval, _tz: *mut core::ffi::c_void) -> c_int {
    match xstd::time::realtime_ns() {
        Ok(ns) => {
            if !tv.is_null() {
                // SAFETY: C contract.
                unsafe {
                    (*tv).tv_sec = (ns / 1_000_000_000) as time_t;
                    (*tv).tv_usec = ((ns % 1_000_000_000) / 1000) as c_long;
                }
            }
            0
        }
        Err(_) => {
            errno::set(errno::ENOSYS);
            -1
        }
    }
}

/// Broken-down time, glibc layout.
#[repr(C)]
pub struct tm {
    pub tm_sec: c_int,
    pub tm_min: c_int,
    pub tm_hour: c_int,
    pub tm_mday: c_int,
    pub tm_mon: c_int,
    pub tm_year: c_int,
    pub tm_wday: c_int,
    pub tm_yday: c_int,
    pub tm_isdst: c_int,
    pub tm_gmtoff: c_long,
    pub tm_zone: *const c_char,
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of day `z` since 1970-01-01: (year, month 1–12, day 1–31).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[no_mangle]
pub unsafe extern "C" fn gmtime_r(t: *const time_t, out: *mut tm) -> *mut tm {
    if t.is_null() || out.is_null() {
        errno::set(errno::EINVAL);
        return core::ptr::null_mut();
    }
    // SAFETY: C contract.
    let t = unsafe { *t };
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    let Ok(year) = c_int::try_from(y - 1900) else {
        errno::set(errno::ERANGE);
        return core::ptr::null_mut();
    };
    // SAFETY: C contract — `out` is writable.
    unsafe {
        *out = tm {
            tm_sec: (secs % 60) as c_int,
            tm_min: (secs / 60 % 60) as c_int,
            tm_hour: (secs / 3600) as c_int,
            tm_mday: d as c_int,
            tm_mon: (m - 1) as c_int,
            tm_year: year,
            tm_wday: (days + 4).rem_euclid(7) as c_int, // 1970-01-01: Thursday
            tm_yday: (days - days_from_civil(y, 1, 1)) as c_int,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: c"UTC".as_ptr(),
        };
    }
    out
}

static GMTIME_BUF: crate::Global<tm> = crate::Global::new(tm {
    tm_sec: 0,
    tm_min: 0,
    tm_hour: 0,
    tm_mday: 0,
    tm_mon: 0,
    tm_year: 0,
    tm_wday: 0,
    tm_yday: 0,
    tm_isdst: 0,
    tm_gmtoff: 0,
    tm_zone: core::ptr::null(),
});

/// Not thread-safe (one static result, as in POSIX); prefer `gmtime_r`.
#[no_mangle]
pub unsafe extern "C" fn gmtime(t: *const time_t) -> *mut tm {
    // SAFETY: forwarded C contract.
    unsafe { gmtime_r(t, GMTIME_BUF.get()) }
}

/// No time zones on Xernel: local time is UTC.
#[no_mangle]
pub unsafe extern "C" fn localtime_r(t: *const time_t, out: *mut tm) -> *mut tm {
    // SAFETY: forwarded C contract.
    unsafe { gmtime_r(t, out) }
}

#[no_mangle]
pub unsafe extern "C" fn localtime(t: *const time_t) -> *mut tm {
    // SAFETY: forwarded C contract.
    unsafe { gmtime(t) }
}

/// Inverse of `gmtime`: fields out of range are normalized (also in `*t`).
#[no_mangle]
pub unsafe extern "C" fn timegm(t: *mut tm) -> time_t {
    if t.is_null() {
        errno::set(errno::EINVAL);
        return -1;
    }
    // SAFETY: C contract.
    let v = unsafe { &*t };
    let mon = i64::from(v.tm_mon);
    let y = i64::from(v.tm_year) + 1900 + mon.div_euclid(12);
    let m = mon.rem_euclid(12) + 1;
    let days = days_from_civil(y, m, 1) + i64::from(v.tm_mday) - 1;
    let secs = days * 86_400 + i64::from(v.tm_hour) * 3600 + i64::from(v.tm_min) * 60 + i64::from(v.tm_sec);
    // SAFETY: normalize the caller's struct, as mktime does.
    if unsafe { gmtime_r(&secs, t) }.is_null() {
        return -1;
    }
    secs
}

/// Local time is UTC, so `mktime` is `timegm`.
#[no_mangle]
pub unsafe extern "C" fn mktime(t: *mut tm) -> time_t {
    // SAFETY: forwarded C contract.
    unsafe { timegm(t) }
}

#[no_mangle]
pub extern "C" fn difftime(a: time_t, b: time_t) -> f64 {
    (a - b) as f64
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
