//! The native Xernel API for C: `<xernel/ipc.h>`, `<xernel/proc.h>`,
//! `<xernel/fault.h>`. Capabilities, IPC, names, processes and the fault
//! channel — so C code never issues raw syscalls or depends on the register
//! ABI.
//!
//! Capabilities are named by CNode slots (`xernel_slot_t`). xlibc hands out
//! free slots from [`SLOT_FIRST`]..=[`SLOT_LAST`]; functions that receive a
//! cap allocate the slot themselves and free it again if nothing arrived.
//!
//! Return convention: `0` (or a value) on success, `-1` with `errno` on error.
//! When the kernel refuses a call it gives no reason; xlibc reports `EPERM`
//! (almost always a missing or wrong capability).

use xabi::nr;
use xstd::ipc::{self, Msg};

use crate::errno;
use crate::types::{c_char, c_int, c_long, cstr_len};
use crate::Global;

pub type xernel_slot_t = u64;
pub const NO_CAP: u64 = u64::MAX;
pub const SLOT_FIRST: u64 = 32;
/// 64 slots, one bit each in `USED` (a CSpace has 128 since 0.50).
pub const SLOT_LAST: u64 = 95;

static USED: Global<u64> = Global::new(0);

fn fail<T>(e: c_int, v: T) -> T {
    errno::set(e);
    v
}

static SLOT_LOCK: xstd::sync::RawMutex = xstd::sync::RawMutex::new();

/// Reserve a free slot (`XERNEL_NO_CAP` + `EMFILE` when none is left).
#[no_mangle]
pub extern "C" fn xernel_slot_alloc() -> xernel_slot_t {
    SLOT_LOCK.lock();
    // SAFETY: under SLOT_LOCK.
    let used = unsafe { &mut *USED.get() };
    let mut found = NO_CAP;
    for s in SLOT_FIRST..=SLOT_LAST {
        let bit = 1u64 << (s - SLOT_FIRST);
        if *used & bit == 0 && !ipc::cap_present(s) {
            *used |= bit;
            found = s;
            break;
        }
    }
    SLOT_LOCK.unlock();
    if found == NO_CAP {
        return fail(errno::EMFILE, NO_CAP);
    }
    found
}

/// Drop whatever cap is in `slot` and return the slot to the pool.
#[no_mangle]
pub extern "C" fn xernel_slot_free(slot: xernel_slot_t) {
    let _ = ipc::cap_delete(slot);
    if (SLOT_FIRST..=SLOT_LAST).contains(&slot) {
        SLOT_LOCK.lock();
        // SAFETY: under SLOT_LOCK.
        unsafe { *USED.get() &= !(1u64 << (slot - SLOT_FIRST)) };
        SLOT_LOCK.unlock();
    }
}

fn kernel(r: xstd::Result<()>) -> c_int {
    match r {
        Ok(()) => 0,
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// Allocate a slot for a cap that may arrive; free it again if none did.
fn receive_into(out: *mut xernel_slot_t) -> Result<u64, c_int> {
    if out.is_null() {
        return Ok(NO_CAP);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return Err(errno::EMFILE);
    }
    Ok(s)
}

unsafe fn settle(out: *mut xernel_slot_t, slot: u64) {
    if out.is_null() {
        return;
    }
    let got = slot != NO_CAP && ipc::cap_present(slot);
    if !got && slot != NO_CAP {
        xernel_slot_free(slot);
    }
    // SAFETY: C contract — non-null `out` is writable.
    unsafe { *out = if got { slot } else { NO_CAP } };
}

// ------------------------------------------------------------------- ipc.h

/// Create an endpoint (needs Untyped budget).
#[no_mangle]
pub unsafe extern "C" fn xernel_endpoint_new(out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    if ipc::endpoint_new(s).is_err() {
        xernel_slot_free(s);
        return fail(errno::EPERM, -1);
    }
    // SAFETY: checked non-null.
    unsafe { *out = s };
    0
}

#[no_mangle]
pub extern "C" fn xernel_send(ep: xernel_slot_t, word: u64, cap: xernel_slot_t) -> c_int {
    kernel(ipc::send(ep, word, cap))
}

/// `xernel_send` that waits at most `timeout_ns` for room when the
/// endpoint's queue is full (0: just try). -1 + `ETIMEDOUT`: still full,
/// nothing sent; -1 + `EPERM`: no endpoint, or it died.
#[no_mangle]
pub extern "C" fn xernel_send_timeout(ep: xernel_slot_t, word: u64, cap: xernel_slot_t, timeout_ns: u64) -> c_int {
    match ipc::send_timeout(ep, word, cap, (timeout_ns != XERNEL_FOREVER).then_some(timeout_ns)) {
        Ok(true) => 0,
        Ok(false) => fail(errno::ETIMEDOUT, -1),
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// `CALL`: send `*m` (+ `cap`), wait for the reply (written to `*m`). A cap in
/// the reply is stored in a fresh slot reported via `recv` (or NO_CAP).
/// `EPIPE` if nobody will answer (the endpoint or the receiver died).
#[no_mangle]
pub unsafe extern "C" fn xernel_call(ep: xernel_slot_t, m: *mut Msg, cap: xernel_slot_t, recv: *mut xernel_slot_t) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { xernel_call_timeout(ep, m, cap, recv, XERNEL_FOREVER) }
}

/// `xernel_call` with a time limit: -1 + `ETIMEDOUT` when no reply came in
/// `timeout_ns` (a request nobody had taken yet is withdrawn), -1 + `EPIPE`
/// when nobody will answer.
#[no_mangle]
pub unsafe extern "C" fn xernel_call_timeout(
    ep: xernel_slot_t,
    m: *mut Msg,
    cap: xernel_slot_t,
    recv: *mut xernel_slot_t,
    timeout_ns: u64,
) -> c_int {
    if m.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let slot = match receive_into(recv) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let t = if timeout_ns == XERNEL_FOREVER { None } else { Some(timeout_ns) };
    // SAFETY: C contract — `m` is a valid message.
    let r = ipc::call_timeout(ep, unsafe { &mut *m }, cap, slot, t);
    // SAFETY: forwarded.
    unsafe { settle(recv, slot) };
    match r {
        Ok(ipc::Call::Answered) => 0,
        Ok(ipc::Call::TimedOut) => fail(errno::ETIMEDOUT, -1),
        Ok(ipc::Call::PeerGone) => fail(errno::EPIPE, -1),
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// 1 if the endpoint is alive, 0 if it is dead (the process that created it
/// ended), -1 + `EPERM` if `ep` is no endpoint.
#[no_mangle]
pub extern "C" fn xernel_endpoint_alive(ep: xernel_slot_t) -> c_int {
    match ipc::endpoint_alive(ep) {
        Ok(a) => c_int::from(a),
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// A sign of life of this process (a `Token` cap, since 0.50) in a fresh
/// slot: hand it to a server so it notices when we end, however we end.
#[no_mangle]
pub unsafe extern "C" fn xernel_token_new(out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    if ipc::token_new(s).is_err() {
        xernel_slot_free(s);
        return fail(errno::EIO, -1);
    }
    // SAFETY: checked non-null.
    unsafe { *out = s };
    0
}

/// 1 if the process behind the token in `slot` lives, 0 if it has ended,
/// -1 + `EPERM` if `slot` holds no token.
#[no_mangle]
pub extern "C" fn xernel_token_alive(slot: xernel_slot_t) -> c_int {
    match ipc::token_alive(slot) {
        Ok(a) => c_int::from(a),
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// Wait for a message on `ep`. A carried cap lands in a fresh slot (`cap`);
/// if the sender waits in `xernel_call`, the one-shot reply cap lands in
/// `reply` — answer with `xernel_reply`.
#[no_mangle]
pub unsafe extern "C" fn xernel_recv(ep: xernel_slot_t, m: *mut Msg, cap: *mut xernel_slot_t, reply: *mut xernel_slot_t) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { xernel_recv_timeout(ep, m, cap, reply, XERNEL_FOREVER) }
}

/// `timeout_ns` value for "no time limit".
pub const XERNEL_FOREVER: u64 = u64::MAX;

/// Like `xernel_recv`, but give up after `timeout_ns` nanoseconds
/// (`XERNEL_FOREVER` = never, 0 = just look): then -1 with `ETIMEDOUT`,
/// and `*cap`/`*reply` are `XERNEL_NO_CAP`.
#[no_mangle]
pub unsafe extern "C" fn xernel_recv_timeout(
    ep: xernel_slot_t,
    m: *mut Msg,
    cap: *mut xernel_slot_t,
    reply: *mut xernel_slot_t,
    timeout_ns: u64,
) -> c_int {
    if m.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let cs = match receive_into(cap) {
        Ok(s) => s,
        Err(e) => return fail(e, -1),
    };
    let rs = match receive_into(reply) {
        Ok(s) => s,
        Err(e) => {
            if cs != NO_CAP {
                xernel_slot_free(cs);
            }
            return fail(e, -1);
        }
    };
    let t = if timeout_ns == XERNEL_FOREVER { None } else { Some(timeout_ns) };
    // SAFETY: C contract — `m` is a valid message.
    let r = ipc::recv_timeout(ep, unsafe { &mut *m }, cs, rs, t);
    // SAFETY: forwarded.
    unsafe {
        settle(cap, cs);
        settle(reply, rs);
    }
    match r {
        Ok(true) => 0,
        Ok(false) => fail(errno::ETIMEDOUT, -1),
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// Create a notification: a word of readiness bits (needs Untyped budget).
#[no_mangle]
pub unsafe extern "C" fn xernel_notification_new(out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    if xstd::notify::create(s).is_err() {
        xernel_slot_free(s);
        return fail(errno::EPERM, -1);
    }
    // SAFETY: checked non-null.
    unsafe { *out = s };
    0
}

/// OR `bits` into notification `n`; wakes its waiter.
#[no_mangle]
pub extern "C" fn xernel_notify_signal(n: xernel_slot_t, bits: u64) -> c_int {
    kernel(xstd::notify::signal(n, bits))
}

/// Wait until notification `n` has bits, at most `timeout_ns`
/// (`XERNEL_FOREVER` = never give up). Takes all bits into `*bits`; on
/// timeout -1 with `ETIMEDOUT`.
#[no_mangle]
pub unsafe extern "C" fn xernel_notify_wait(n: xernel_slot_t, timeout_ns: u64, bits: *mut u64) -> c_int {
    let t = if timeout_ns == XERNEL_FOREVER { None } else { Some(timeout_ns) };
    match xstd::notify::wait_timeout(n, t) {
        Ok(0) => fail(errno::ETIMEDOUT, -1),
        Ok(b) => {
            if !bits.is_null() {
                // SAFETY: C contract — non-null `bits` is writable.
                unsafe { *bits = b };
            }
            0
        }
        Err(_) => fail(errno::EPERM, -1),
    }
}

/// Bind endpoint `ep` to notification `n`: every message arriving at `ep`
/// signals `bits` on `n` (`n = XERNEL_NO_CAP` unbinds). One `xernel_wait`
/// then covers many endpoints — the `poll` of Xernel.
#[no_mangle]
pub extern "C" fn xernel_bind(ep: xernel_slot_t, n: xernel_slot_t, bits: u64) -> c_int {
    if n != NO_CAP && bits == 0 {
        return fail(errno::EINVAL, -1);
    }
    kernel(ipc::bind(ep, n, bits))
}

/// Answer a call; the reply cap is consumed (its slot is freed).
#[no_mangle]
pub unsafe extern "C" fn xernel_reply(reply: xernel_slot_t, m: *const Msg, cap: xernel_slot_t) -> c_int {
    if m.is_null() {
        return fail(errno::EFAULT, -1);
    }
    // SAFETY: C contract — `m` is a valid message.
    let r = ipc::reply(reply, unsafe { &*m }, cap);
    xernel_slot_free(reply);
    kernel(r)
}

unsafe fn name_of<'a>(name: *const c_char) -> Result<&'a [u8], c_int> {
    if name.is_null() {
        return Err(errno::EFAULT);
    }
    // SAFETY: C contract — NUL-terminated.
    Ok(unsafe { core::slice::from_raw_parts(name.cast::<u8>(), cstr_len(name)) })
}

fn names() -> Result<u64, c_int> {
    crate::fs::names_slot().ok_or(errno::ENOSYS)
}

fn name_result(r: Result<(), i64>) -> c_int {
    match r {
        Ok(()) => 0,
        Err(e) => fail(e as c_int, -1),
    }
}

/// Publish the cap in `cap` under `name` at the name service.
#[no_mangle]
pub unsafe extern "C" fn xernel_name_register(name: *const c_char, cap: xernel_slot_t) -> c_int {
    // SAFETY: forwarded C contract.
    match (unsafe { name_of(name) }, names()) {
        (Ok(n), Ok(ns)) => name_result(xstd::names::register(ns, n, cap)),
        (Err(e), _) | (_, Err(e)) => fail(e, -1),
    }
}

/// Look `name` up; the published cap goes into a fresh slot (`*out`).
#[no_mangle]
pub unsafe extern "C" fn xernel_name_lookup(name: *const c_char, out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    // SAFETY: forwarded C contract.
    let (n, ns) = match (unsafe { name_of(name) }, names()) {
        (Ok(n), Ok(ns)) => (n, ns),
        (Err(e), _) | (_, Err(e)) => return fail(e, -1),
    };
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    match xstd::names::lookup(ns, n, s) {
        Ok(()) => {
            // SAFETY: checked non-null.
            unsafe { *out = s };
            0
        }
        Err(e) => {
            xernel_slot_free(s);
            fail(e as c_int, -1)
        }
    }
}

/// Like [`xernel_name_lookup`], but wait (sleeping, no polling) until
/// `name` is published, at most `timeout_ms` (since 0.57). `ETIMEDOUT` if
/// it never came.
#[no_mangle]
pub unsafe extern "C" fn xernel_name_await(name: *const c_char, timeout_ms: u64, out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    // SAFETY: forwarded C contract.
    let (n, ns) = match (unsafe { name_of(name) }, names()) {
        (Ok(n), Ok(ns)) => (n, ns),
        (Err(e), _) | (_, Err(e)) => return fail(e, -1),
    };
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    match xstd::names::await_name(ns, n, s, timeout_ms) {
        Ok(()) => {
            // SAFETY: checked non-null.
            unsafe { *out = s };
            0
        }
        Err(e) => {
            xernel_slot_free(s);
            fail(e as c_int, -1)
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn xernel_name_unregister(name: *const c_char) -> c_int {
    // SAFETY: forwarded C contract.
    match (unsafe { name_of(name) }, names()) {
        (Ok(n), Ok(ns)) => name_result(xstd::names::unregister(ns, n)),
        (Err(e), _) | (_, Err(e)) => fail(e, -1),
    }
}

/// Copy the unbadged endpoint cap `ep` with a fixed `badge` (≠ 0) into a
/// fresh slot. Whoever sends through the copy is identified by that badge.
#[no_mangle]
pub unsafe extern "C" fn xernel_cap_mint(ep: xernel_slot_t, badge: u64, out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    if ipc::mint(ep, s, badge).is_err() {
        xernel_slot_free(s);
        return fail(errno::EPERM, -1);
    }
    // SAFETY: checked non-null.
    unsafe { *out = s };
    0
}

// ------------------------------------------------------------------ proc.h

pub const XERNEL_SPAWN_SUSPENDED: c_int = 1;

/// Start boot image `image` (e.g. "vfs.elf") with environment `envp`
/// (NULL-terminated, may be NULL). The child's Process cap lands in a fresh
/// slot (`*proc_out`). Returns the pid.
#[no_mangle]
pub unsafe extern "C" fn xernel_spawn(
    image: *const c_char,
    envp: *const *const c_char,
    flags: c_int,
    proc_out: *mut xernel_slot_t,
) -> c_long {
    // SAFETY: forwarded C contract.
    unsafe { xernel_spawnv(image, core::ptr::null(), envp, flags, proc_out) }
}

/// Length of a NULL-terminated string array and the bytes its strings need
/// (each with its NUL).
unsafe fn strv_size(v: *const *const c_char) -> (usize, usize) {
    let (mut n, mut bytes) = (0, 0);
    // SAFETY: C contract — NULL or a NULL-terminated array of strings.
    unsafe {
        while !v.is_null() && !(*v.add(n)).is_null() {
            bytes += cstr_len(*v.add(n)) + 1;
            n += 1;
        }
    }
    (n, bytes)
}

/// Copy the strings of `v` (each with its NUL) to `dst`; bytes written.
unsafe fn strv_copy(v: *const *const c_char, n: usize, dst: *mut u8) -> usize {
    let mut at = 0;
    for i in 0..n {
        // SAFETY: C contract as in strv_size; `dst` was sized by it.
        unsafe {
            let s = *v.add(i);
            let l = cstr_len(s);
            core::ptr::copy_nonoverlapping(s.cast::<u8>(), dst.add(at), l);
            *dst.add(at + l) = 0;
            at += l + 1;
        }
    }
    at
}

/// Like `xernel_spawn`, with an argument vector (since 0.44): the child's
/// `main` sees `argc`/`argv` as given here. `argv` NULL = none (the child
/// gets `argc == 1`, `argv[0] == ""`).
#[no_mangle]
pub unsafe extern "C" fn xernel_spawnv(
    image: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
    flags: c_int,
    proc_out: *mut xernel_slot_t,
) -> c_long {
    if proc_out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    // SAFETY: forwarded C contract.
    let name = match unsafe { name_of(image) } {
        Ok(n) => n,
        Err(e) => return fail(e, -1),
    };
    let Ok(idx) = xstd::proc::image_find(name) else {
        return fail(errno::ENOENT, -1);
    };
    let idx = if flags & XERNEL_SPAWN_SUSPENDED != 0 { idx | nr::SPAWN_SUSPENDED } else { idx };
    // The startup block: "A=1\0B=2\0" "\0" "arg0\0arg1\0" (xstd::env).
    // SAFETY: forwarded C contract.
    let ((ne, eb), (na, ab)) = unsafe { (strv_size(envp), strv_size(argv)) };
    let total = eb + 1 + ab;
    let block = crate::malloc::malloc(total).cast::<u8>();
    if block.is_null() {
        return -1;
    }
    // SAFETY: `block` holds `total` bytes, exactly what the strings need.
    unsafe {
        let at = strv_copy(envp, ne, block);
        *block.add(at) = 0;
        strv_copy(argv, na, block.add(at + 1));
    }
    let slot = xernel_slot_alloc();
    if slot == NO_CAP {
        // SAFETY: allocated above.
        unsafe { crate::malloc::free(block.cast()) };
        return -1;
    }
    // SAFETY: `block` holds `total` initialized bytes.
    let r = xstd::proc::spawn_env(idx, unsafe { core::slice::from_raw_parts(block, total) }, slot);
    // SAFETY: allocated above.
    unsafe { crate::malloc::free(block.cast()) };
    match r {
        Ok(pid) => {
            // SAFETY: checked non-null.
            unsafe { *proc_out = slot };
            pid as c_long
        }
        Err(_) => {
            xernel_slot_free(slot);
            fail(errno::EPERM, -1)
        }
    }
}

#[no_mangle]
pub extern "C" fn xernel_resume(proc: xernel_slot_t) -> c_int {
    kernel(xstd::proc::resume(proc))
}

/// Wait for the process to exit; returns its exit code (256 = killed by a fault).
#[no_mangle]
pub extern "C" fn xernel_wait(proc: xernel_slot_t) -> c_long {
    match xstd::proc::wait(proc) {
        Ok(c) => c as c_long,
        Err(_) => fail(errno::EPERM, -1),
    }
}

#[no_mangle]
pub extern "C" fn xernel_kill(proc: xernel_slot_t, sig: c_int) -> c_int {
    kernel(xstd::proc::kill(proc, sig as u64))
}

/// Split `bytes` of kernel-object budget off the `Untyped` cap in `src` into
/// a fresh slot (`*out`) — e.g. to hand a child its own budget with
/// `xernel_cap_grant` (which moves Untyped). By convention children find
/// their budget in slot 7.
#[no_mangle]
pub unsafe extern "C" fn xernel_budget_split(src: xernel_slot_t, bytes: u64, out: *mut xernel_slot_t) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    let s = xernel_slot_alloc();
    if s == NO_CAP {
        return -1;
    }
    if xstd::mem::untyped_split(src, s, bytes).is_err() {
        xernel_slot_free(s);
        return fail(errno::ENOMEM, -1);
    }
    // SAFETY: checked non-null.
    unsafe { *out = s };
    0
}

/// Put a copy of my cap `src` into slot `dst` of the child `proc`
/// (Untyped moves instead of copying).
#[no_mangle]
pub extern "C" fn xernel_cap_grant(proc: xernel_slot_t, src: xernel_slot_t, dst: xernel_slot_t) -> c_int {
    kernel(xstd::proc::grant(proc, src, dst))
}

// ----------------------------------------------------------------- fault.h

#[repr(C)]
pub struct xernel_fault {
    pub kind: u64,
    pub addr: u64,
    pub ip: u64,
    pub code: u64,
    pub vector: u64,
}

/// Route faults of the process in `proc` to `ep` (`XERNEL_NO_CAP` = stop).
#[no_mangle]
pub extern "C" fn xernel_fault_set(proc: xernel_slot_t, ep: xernel_slot_t) -> c_int {
    kernel(xstd::proc::fault_set(proc, ep))
}

/// Route MY OWN fatal faults to `ep` — e.g. a crash-report service looked up
/// by name. Needs no supervisor.
#[no_mangle]
pub extern "C" fn xernel_fault_watch_self(ep: xernel_slot_t) -> c_int {
    kernel(xstd::proc::fault_set(nr::SELF, ep))
}

/// Details of the fault that killed the process in `proc`.
#[no_mangle]
pub unsafe extern "C" fn xernel_fault_info(proc: xernel_slot_t, out: *mut xernel_fault) -> c_int {
    if out.is_null() {
        return fail(errno::EFAULT, -1);
    }
    match xstd::proc::fault_info(proc) {
        Ok(i) => {
            // SAFETY: checked non-null; C contract — writable.
            unsafe { out.write(xernel_fault { kind: i[0], addr: i[1], ip: i[2], code: i[3], vector: i[4] }) };
            0
        }
        Err(_) => fail(errno::ENOENT, -1), // not a fault death (or no cap)
    }
}

/// Is `word` a fault report? Then store kind and pid (either may be NULL).
#[no_mangle]
pub unsafe extern "C" fn xernel_fault_parse(word: u64, kind: *mut u64, pid: *mut u64) -> c_int {
    if word & nr::fault::TAG_MASK != nr::fault::TAG {
        return 0;
    }
    // SAFETY: C contract — non-null pointers are writable.
    unsafe {
        if !kind.is_null() {
            *kind = (word >> 40) & 0xff;
        }
        if !pid.is_null() {
            *pid = word & nr::fault::PID_MASK;
        }
    }
    1
}

// ---------------------------------------------------------------- crashd.h

/// Protocol of the crash-report service (`include/xernel/crashd.h`).
pub const CRASHD_OP_HELLO: u64 = 1;

/// Register with the crash-report service published as "crashd": tell it who
/// we are, get a badged cap back, and route our own faults to it. A crash then
/// becomes a file `/var/crash/<name>-<pid>.txt`. `name`/`version` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn xernel_crashd_install(name: *const c_char, version: *const c_char) -> c_int {
    let mut svc = NO_CAP;
    // SAFETY: valid C string literal.
    if unsafe { xernel_name_lookup(c"crashd".as_ptr(), &raw mut svc) } != 0 {
        return -1; // errno from the lookup (ENOENT: no crash service)
    }
    // Payload: "name\0version\0".
    let mut m = Msg::new(CRASHD_OP_HELLO);
    let mut at = 0usize;
    for p in [name, version] {
        // SAFETY: C contract — NUL-terminated or NULL.
        let bytes: &[u8] = if p.is_null() { b"?" } else { unsafe { core::slice::from_raw_parts(p.cast::<u8>(), cstr_len(p)) } };
        let n = bytes.len().min(xabi::ipc::MSG_DATA.saturating_sub(at + 1) / 2);
        m.data[at..at + n].copy_from_slice(&bytes[..n]);
        m.data[at + n] = 0;
        at += n + 1;
    }
    m.len = at as u64;
    let mut badged = NO_CAP;
    // SAFETY: `m` is a valid message.
    let r = unsafe { xernel_call(svc, &raw mut m, NO_CAP, &raw mut badged) };
    xernel_slot_free(svc);
    if r != 0 || (m.word as i64) < 0 || badged == NO_CAP {
        return fail(errno::EIO, -1);
    }
    // Keep `badged` for the rest of our life: the kernel reports through it.
    xernel_fault_watch_self(badged)
}
