//! `pthread.h` on Xernel threads (`THREAD_CREATE`/`JOIN`/`EXIT`) and the
//! futex (`WAIT_ON`/`WAKE`), plus `nanosleep`/`sleep`/`usleep`.
//!
//! Every thread has a thread control block ([`Tcb`]) at its thread pointer
//! (FS base): `errno` and `pthread_getspecific` values live there. The main
//! thread gets its TCB on the first `pthread_create` or key use; until then a
//! single global `errno` serves (a single-threaded program never pays).
//!
//! Limits (see `docs/book/src/xlibc.md`): at most 16 live threads per process
//! (kernel), 32 keys, `pthread_exit` in the main thread ends the process, the
//! stacks of detached threads are not reused, `pthread_cond_timedwait`
//! measures `abstime` on `CLOCK_MONOTONIC` (there is no wall clock).

use core::sync::atomic::{AtomicU32, Ordering};

use crate::errno;
use crate::time::timespec;
use crate::types::{c_int, c_void, size_t};
use crate::Global;
use xstd::futex::{self, Wait};

use crate::errno::{EAGAIN, EDEADLK, ETIMEDOUT};

const KEYS: usize = 32;
const DEFAULT_STACK: usize = 64 * 1024;

type StartFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

/// Thread control block; `self_ptr` must stay the first field (`fs:0`).
#[repr(C)]
pub struct Tcb {
    self_ptr: *mut Tcb,
    pub errno: c_int,
    tid: u64,
    start: Option<StartFn>,
    arg: *mut c_void,
    retval: *mut c_void,
    stack: *mut u8,
    detached: bool,
    joined: bool,
    keys: [*mut c_void; KEYS],
}

/// Set once the main thread has a TCB: from then on `fs:0` is valid.
static THREADED: AtomicU32 = AtomicU32::new(0);

fn current_tcb() -> *mut Tcb {
    let p: *mut Tcb;
    // SAFETY: only called once THREADED is set, i.e. FS base points at a TCB.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("mov {}, fs:0", out(reg) p, options(nostack, readonly, preserves_flags))
    };
    // AArch64: the thread pointer register holds the TCB address itself.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) p, options(nostack, nomem, preserves_flags))
    };
    p
}

/// The calling thread's TCB, if threads are in use.
pub(crate) fn tcb() -> Option<*mut Tcb> {
    (THREADED.load(Ordering::Acquire) != 0).then(current_tcb)
}

fn new_tcb() -> *mut Tcb {
    let t = crate::malloc::calloc(1, core::mem::size_of::<Tcb>()).cast::<Tcb>();
    if !t.is_null() {
        // SAFETY: freshly allocated and zeroed.
        unsafe { (*t).self_ptr = t };
    }
    t
}

/// Give the main thread its TCB (first thread or key use). Carries the global
/// errno over so nothing observable changes.
fn ensure_main_tcb() -> bool {
    if THREADED.load(Ordering::Acquire) != 0 {
        return true;
    }
    let t = new_tcb();
    if t.is_null() || xstd::thread::set_tls(t as u64).is_err() {
        return false;
    }
    // SAFETY: `t` is our fresh TCB.
    unsafe {
        (*t).tid = xstd::thread::id();
        (*t).errno = *crate::errno::global_errno();
    }
    THREADED.store(1, Ordering::Release);
    true
}

// ---------------------------------------------------------------- attributes

#[repr(C)]
pub struct pthread_attr_t {
    detached: c_int,
    stacksize: size_t,
    _pad: [u8; 40],
}

pub const PTHREAD_CREATE_JOINABLE: c_int = 0;
pub const PTHREAD_CREATE_DETACHED: c_int = 1;

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_init(a: *mut pthread_attr_t) -> c_int {
    if a.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { core::ptr::write_bytes(a, 0, 1) };
    0
}

#[no_mangle]
pub extern "C" fn pthread_attr_destroy(_a: *mut pthread_attr_t) -> c_int {
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setdetachstate(a: *mut pthread_attr_t, d: c_int) -> c_int {
    if a.is_null() || !(0..=1).contains(&d) {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { (*a).detached = d };
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setstacksize(a: *mut pthread_attr_t, size: size_t) -> c_int {
    if a.is_null() || size < 16 * 1024 {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { (*a).stacksize = size };
    0
}

// ------------------------------------------------------------------ lifecycle

pub type pthread_t = u64;

extern "C" fn thread_entry(t: *mut Tcb) -> ! {
    // First thing: our thread pointer, so errno etc. are ours.
    let _ = xstd::thread::set_tls(t as u64);
    // SAFETY: `t` was prepared by pthread_create and stays alive until joined.
    let r = unsafe { ((*t).start.expect("start routine"))((*t).arg) };
    // SAFETY: as above.
    unsafe { finish(t, r) }
}

unsafe fn finish(t: *mut Tcb, r: *mut c_void) -> ! {
    // SAFETY: `t` is the calling thread's TCB.
    unsafe {
        (*t).retval = r;
        run_key_destructors(t);
    }
    xstd::thread::exit(0)
}

/// Create a thread. Errors are returned (POSIX), not put in errno.
#[no_mangle]
pub unsafe extern "C" fn pthread_create(
    out: *mut pthread_t,
    attr: *const pthread_attr_t,
    start: Option<StartFn>,
    arg: *mut c_void,
) -> c_int {
    if out.is_null() || start.is_none() {
        return errno::EINVAL;
    }
    if !ensure_main_tcb() {
        return EAGAIN;
    }
    // SAFETY: C contract — attr is NULL or initialized.
    let (detached, size) = unsafe {
        if attr.is_null() {
            (false, DEFAULT_STACK)
        } else {
            ((*attr).detached == PTHREAD_CREATE_DETACHED, if (*attr).stacksize == 0 { DEFAULT_STACK } else { (*attr).stacksize })
        }
    };
    let t = new_tcb();
    let stack = crate::malloc::malloc(size).cast::<u8>();
    if t.is_null() || stack.is_null() {
        // SAFETY: free(NULL) is fine.
        unsafe {
            crate::malloc::free(t.cast());
            crate::malloc::free(stack.cast());
        }
        return EAGAIN;
    }
    // Top of stack, 16-aligned, minus 8: the state right after a `call`.
    let top = ((stack as usize + size) & !15) - 16 + xabi::ENTRY_SP_MOD16 as usize;
    // SAFETY: `t` is fresh.
    unsafe {
        (*t).start = start;
        (*t).arg = arg;
        (*t).stack = stack;
        (*t).detached = detached;
    }
    // SAFETY: thread_entry never returns; `top` lies in the fresh stack.
    match unsafe { xstd::thread::create(thread_entry as *const () as u64, top as u64, t as u64) } {
        Ok(tid) => {
            // SAFETY: `t` is ours; the thread only reads start/arg.
            unsafe {
                (*t).tid = tid;
                *out = t as u64;
            }
            0
        }
        Err(_) => {
            // SAFETY: the thread never started.
            unsafe {
                crate::malloc::free(t.cast());
                crate::malloc::free(stack.cast());
            }
            EAGAIN
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_join(th: pthread_t, ret: *mut *mut c_void) -> c_int {
    let t = th as *mut Tcb;
    if t.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract — `th` came from pthread_create and was not joined.
    unsafe {
        if (*t).detached || (*t).joined {
            return errno::EINVAL;
        }
        if tcb() == Some(t) {
            return EDEADLK;
        }
        // The kernel tid may be read before the creator stored it; wait for it.
        let tid = loop {
            let tid = core::ptr::read_volatile(&raw const (*t).tid);
            if tid != 0 {
                break tid;
            }
            xstd::process::yield_now();
        };
        if xstd::thread::join(tid).is_err() {
            return errno::EINVAL;
        }
        (*t).joined = true;
        if !ret.is_null() {
            *ret = (*t).retval;
        }
        crate::malloc::free((*t).stack.cast());
        crate::malloc::free(t.cast());
    }
    0
}

/// The thread's resources are released when it ends — except its stack, which
/// it is still running on; that memory stays reserved (see module docs).
#[no_mangle]
pub unsafe extern "C" fn pthread_detach(th: pthread_t) -> c_int {
    let t = th as *mut Tcb;
    if t.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { (*t).detached = true };
    0
}

#[no_mangle]
pub extern "C" fn pthread_self() -> pthread_t {
    ensure_main_tcb();
    current_tcb() as u64
}

#[no_mangle]
pub extern "C" fn pthread_equal(a: pthread_t, b: pthread_t) -> c_int {
    c_int::from(a == b)
}

/// End the calling thread. In the main thread this ends the process (Xernel's
/// main thread cannot outlive its process — see module docs).
#[no_mangle]
pub unsafe extern "C" fn pthread_exit(r: *mut c_void) -> ! {
    match tcb() {
        // SAFETY: our own TCB.
        Some(t) if xstd::thread::id() != xstd::process::getpid() => unsafe { finish(t, r) },
        _ => crate::stdlib::exit(0),
    }
}

// --------------------------------------------------------------------- mutex

/// 40 bytes like glibc; `{0}` is a valid default mutex.
#[repr(C)]
pub struct pthread_mutex_t {
    state: u32,
    kind: c_int,
    owner: u32,
    count: u32,
    _pad: [u8; 24],
}

#[repr(C)]
pub struct pthread_mutexattr_t {
    kind: c_int,
}

pub const PTHREAD_MUTEX_NORMAL: c_int = 0;
pub const PTHREAD_MUTEX_RECURSIVE: c_int = 1;
pub const PTHREAD_MUTEX_ERRORCHECK: c_int = 2;

fn word<'a>(p: *mut u32) -> &'a AtomicU32 {
    // SAFETY: C contract — the object is valid and 4-aligned; atomics give it
    // a defined meaning across threads.
    unsafe { AtomicU32::from_ptr(p) }
}

fn self_id() -> u32 {
    xstd::thread::id() as u32
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutexattr_init(a: *mut pthread_mutexattr_t) -> c_int {
    if a.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { (*a).kind = PTHREAD_MUTEX_NORMAL };
    0
}

#[no_mangle]
pub extern "C" fn pthread_mutexattr_destroy(_a: *mut pthread_mutexattr_t) -> c_int {
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutexattr_settype(a: *mut pthread_mutexattr_t, kind: c_int) -> c_int {
    if a.is_null() || !(0..=2).contains(&kind) {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { (*a).kind = kind };
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_init(m: *mut pthread_mutex_t, a: *const pthread_mutexattr_t) -> c_int {
    if m.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe {
        core::ptr::write_bytes(m, 0, 1);
        if !a.is_null() {
            (*m).kind = (*a).kind;
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn pthread_mutex_destroy(_m: *mut pthread_mutex_t) -> c_int {
    0
}

unsafe fn owned_again(m: *mut pthread_mutex_t) -> Option<c_int> {
    // SAFETY: C contract.
    unsafe {
        if (*m).owner == self_id() && word(&raw mut (*m).state).load(Ordering::Relaxed) != 0 {
            return match (*m).kind {
                PTHREAD_MUTEX_RECURSIVE => {
                    (*m).count += 1;
                    Some(0)
                }
                PTHREAD_MUTEX_ERRORCHECK => Some(EDEADLK),
                _ => None, // normal: deadlocks, as POSIX allows
            };
        }
    }
    None
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_lock(m: *mut pthread_mutex_t) -> c_int {
    if m.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe {
        if let Some(r) = owned_again(m) {
            return r;
        }
        let w = word(&raw mut (*m).state);
        if w.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while w.swap(2, Ordering::Acquire) != 0 {
                futex::wait(w, 2, None);
            }
        }
        (*m).owner = self_id();
        (*m).count = 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_trylock(m: *mut pthread_mutex_t) -> c_int {
    if m.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe {
        if (*m).kind == PTHREAD_MUTEX_RECURSIVE {
            if let Some(r) = owned_again(m) {
                return r;
            }
        }
        if word(&raw mut (*m).state).compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return errno::EBUSY;
        }
        (*m).owner = self_id();
        (*m).count = 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_unlock(m: *mut pthread_mutex_t) -> c_int {
    if m.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe {
        if (*m).kind != PTHREAD_MUTEX_NORMAL && (*m).owner != self_id() {
            return errno::EPERM;
        }
        if (*m).kind == PTHREAD_MUTEX_RECURSIVE && (*m).count > 1 {
            (*m).count -= 1;
            return 0;
        }
        (*m).owner = 0;
        let w = word(&raw mut (*m).state);
        if w.swap(0, Ordering::Release) == 2 {
            futex::wake(w, 1);
        }
    }
    0
}

// ------------------------------------------------------------ condition var

/// 48 bytes like glibc; `{0}` is valid. A sequence counter: waiters sleep on
/// it, signal/broadcast bump it and wake.
#[repr(C)]
pub struct pthread_cond_t {
    seq: u32,
    _pad: [u8; 44],
}

#[no_mangle]
pub unsafe extern "C" fn pthread_cond_init(c: *mut pthread_cond_t, _a: *const c_void) -> c_int {
    if c.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    unsafe { core::ptr::write_bytes(c, 0, 1) };
    0
}

#[no_mangle]
pub extern "C" fn pthread_cond_destroy(_c: *mut pthread_cond_t) -> c_int {
    0
}

unsafe fn cond_wait(c: *mut pthread_cond_t, m: *mut pthread_mutex_t, timeout: Option<u64>) -> c_int {
    if c.is_null() || m.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract — `m` is held by us.
    unsafe {
        let seq = word(&raw mut (*c).seq);
        let s = seq.load(Ordering::Acquire);
        pthread_mutex_unlock(m);
        let r = futex::wait(seq, s, timeout);
        pthread_mutex_lock(m);
        if r == Wait::TimedOut { ETIMEDOUT } else { 0 }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_cond_wait(c: *mut pthread_cond_t, m: *mut pthread_mutex_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { cond_wait(c, m, None) }
}

/// `abstime` is read on `CLOCK_MONOTONIC` (Xernel has no wall clock).
#[no_mangle]
pub unsafe extern "C" fn pthread_cond_timedwait(
    c: *mut pthread_cond_t,
    m: *mut pthread_mutex_t,
    abstime: *const timespec,
) -> c_int {
    if abstime.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    let target = unsafe { (*abstime).tv_sec as u64 * 1_000_000_000 + (*abstime).tv_nsec as u64 };
    let now = xstd::time::monotonic_ns().unwrap_or(0);
    if target <= now {
        return ETIMEDOUT;
    }
    // SAFETY: forwarded.
    unsafe { cond_wait(c, m, Some(target - now)) }
}

unsafe fn cond_wake(c: *mut pthread_cond_t, n: u64) -> c_int {
    if c.is_null() {
        return errno::EINVAL;
    }
    // SAFETY: C contract.
    let seq = word(unsafe { &raw mut (*c).seq });
    seq.fetch_add(1, Ordering::Release);
    futex::wake(seq, n);
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_cond_signal(c: *mut pthread_cond_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { cond_wake(c, 1) }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_cond_broadcast(c: *mut pthread_cond_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { cond_wake(c, u64::from(u32::MAX)) }
}

// --------------------------------------------------------------------- once

/// `PTHREAD_ONCE_INIT` = 0; 1 = running; 2 = done.
#[no_mangle]
pub unsafe extern "C" fn pthread_once(o: *mut c_int, f: Option<unsafe extern "C" fn()>) -> c_int {
    if o.is_null() || f.is_none() {
        return errno::EINVAL;
    }
    let w = word(o.cast());
    loop {
        match w.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => {
                // SAFETY: C contract.
                unsafe { (f.expect("checked"))() };
                w.store(2, Ordering::Release);
                futex::wake(w, u64::from(u32::MAX));
                return 0;
            }
            Err(2) => return 0,
            Err(_) => {
                futex::wait(w, 1, None);
            }
        }
    }
}

// --------------------------------------------------------------------- keys

pub type pthread_key_t = u32;
type Dtor = Option<unsafe extern "C" fn(*mut c_void)>;

static KEY_LOCK: xstd::sync::RawMutex = xstd::sync::RawMutex::new();
static KEY_DTORS: Global<[(bool, Dtor); KEYS]> = Global::new([(false, None); KEYS]);

#[no_mangle]
pub unsafe extern "C" fn pthread_key_create(k: *mut pthread_key_t, d: Dtor) -> c_int {
    if k.is_null() {
        return errno::EINVAL;
    }
    KEY_LOCK.lock();
    // SAFETY: under KEY_LOCK.
    let table = unsafe { &mut *KEY_DTORS.get() };
    let r = match table.iter().position(|e| !e.0) {
        Some(i) => {
            table[i] = (true, d);
            // SAFETY: checked non-null.
            unsafe { *k = i as u32 };
            0
        }
        None => EAGAIN,
    };
    KEY_LOCK.unlock();
    r
}

#[no_mangle]
pub extern "C" fn pthread_key_delete(k: pthread_key_t) -> c_int {
    KEY_LOCK.lock();
    // SAFETY: under KEY_LOCK.
    let table = unsafe { &mut *KEY_DTORS.get() };
    let r = match table.get_mut(k as usize) {
        Some(e) if e.0 => {
            *e = (false, None);
            0
        }
        _ => errno::EINVAL,
    };
    KEY_LOCK.unlock();
    r
}

#[no_mangle]
pub extern "C" fn pthread_getspecific(k: pthread_key_t) -> *mut c_void {
    match tcb() {
        // SAFETY: our own TCB.
        Some(t) if (k as usize) < KEYS => unsafe { (*t).keys[k as usize] },
        _ => core::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn pthread_setspecific(k: pthread_key_t, v: *const c_void) -> c_int {
    if k as usize >= KEYS || !ensure_main_tcb() {
        return errno::EINVAL;
    }
    // SAFETY: our own TCB.
    unsafe { (*current_tcb()).keys[k as usize] = v.cast_mut() };
    0
}

unsafe fn run_key_destructors(t: *mut Tcb) {
    for i in 0..KEYS {
        // SAFETY: our own TCB; the table is only read.
        unsafe {
            let v = (*t).keys[i];
            let (used, d) = (*KEY_DTORS.get())[i];
            if used && !v.is_null() {
                (*t).keys[i] = core::ptr::null_mut();
                if let Some(d) = d {
                    d(v);
                }
            }
        }
    }
}

// -------------------------------------------------------------------- sleep

/// Sleep for `ns` on a private word nobody wakes: the futex timeout is the
/// clock. Returns early only on error.
fn sleep_ns(ns: u64) {
    if ns == 0 {
        return;
    }
    let start = xstd::time::monotonic_ns().unwrap_or(0);
    let w = AtomicU32::new(0);
    loop {
        let now = xstd::time::monotonic_ns().unwrap_or(u64::MAX);
        let done = now.saturating_sub(start);
        if done >= ns {
            return;
        }
        if futex::wait(&w, 0, Some(ns - done)) == Wait::Error {
            return;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int {
    // SAFETY: C contract.
    let (s, n) = unsafe {
        if req.is_null() {
            errno::set(errno::EFAULT);
            return -1;
        }
        ((*req).tv_sec, (*req).tv_nsec)
    };
    if s < 0 || !(0..1_000_000_000).contains(&n) {
        errno::set(errno::EINVAL);
        return -1;
    }
    sleep_ns((s as u64).saturating_mul(1_000_000_000).saturating_add(n as u64));
    if !rem.is_null() {
        // SAFETY: C contract.
        unsafe {
            (*rem).tv_sec = 0;
            (*rem).tv_nsec = 0;
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn sleep(secs: u32) -> u32 {
    sleep_ns(u64::from(secs) * 1_000_000_000);
    0
}

#[no_mangle]
pub extern "C" fn usleep(us: u32) -> c_int {
    sleep_ns(u64::from(us) * 1000);
    0
}
