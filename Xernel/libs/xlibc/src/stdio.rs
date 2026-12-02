//! `stdio.h`: the three standard streams and the `printf` family.
//!
//! Streams are **unbuffered**: `stdin`/`stdout`/`stderr` sit on the console
//! descriptors, `fopen` streams on file descriptors from `crate::fs`. `printf`
//! formats into a small stack buffer and writes it in chunks, so one call costs
//! a handful of writes, not one per character.
//!
//! Format support: flags `- + space # 0`, width and precision (also `*`),
//! length modifiers `hh h l ll z j t`, conversions `d i u o x X c s p n %`
//! and (since 0.37) `f F e E g G` for `double`, correctly rounded (the digits
//! come from `core::fmt`). User code is soft-float: C passes a `double` in a
//! general-purpose register as its bit pattern, so it is read as a `u64`.
//! Not supported: `%a`, `%Lf` (long double). An unsupported conversion is
//! printed verbatim instead of guessed at.

use core::ffi::VaList;

use crate::errno;
use crate::types::{c_char, c_int, c_long, c_void, cstr_len, size_t};

pub const EOF: c_int = -1;

/// A stream. Opaque to C (`include/stdio.h` only names the type).
#[repr(C)]
pub struct FILE {
    fd: c_int,
    eof: bool,
    err: bool,
    /// Allocated by `fopen` (freed by `fclose`), as opposed to the static
    /// standard streams.
    owned: bool,
}

/// `FILE *const` as an exported data symbol; C reads it through `extern`.
#[repr(transparent)]
pub struct Stream(*mut FILE);
// SAFETY: points at an immutable static; Xernel processes are single-threaded.
unsafe impl Sync for Stream {}

static STDIN_FILE: crate::Global<FILE> = crate::Global::new(FILE { fd: 0, eof: false, err: false, owned: false });
static STDOUT_FILE: crate::Global<FILE> = crate::Global::new(FILE { fd: 1, eof: false, err: false, owned: false });
static STDERR_FILE: crate::Global<FILE> = crate::Global::new(FILE { fd: 2, eof: false, err: false, owned: false });

#[no_mangle]
pub static stdin: Stream = Stream(STDIN_FILE.get());
#[no_mangle]
pub static stdout: Stream = Stream(STDOUT_FILE.get());
#[no_mangle]
pub static stderr: Stream = Stream(STDERR_FILE.get());

unsafe fn fd_of(f: *mut FILE) -> c_int {
    if f.is_null() {
        -1
    } else {
        // SAFETY: C contract — `f` is one of our streams.
        unsafe { (*f).fd }
    }
}

fn put_fd(fd: c_int, bytes: &[u8]) -> bool {
    // SAFETY: slice is live for the call.
    unsafe { crate::unistd::write(fd, bytes.as_ptr().cast(), bytes.len()) == bytes.len() as isize }
}

// ---------------------------------------------------------------- output sinks

trait Sink {
    fn put(&mut self, bytes: &[u8]);
}

/// Collects output for a descriptor in a 128-byte buffer.
struct FdSink {
    fd: c_int,
    buf: [u8; 128],
    len: usize,
    failed: bool,
}

impl FdSink {
    const fn new(fd: c_int) -> Self {
        Self { fd, buf: [0; 128], len: 0, failed: false }
    }

    fn flush(&mut self) {
        if self.len > 0 && !put_fd(self.fd, &self.buf[..self.len]) {
            self.failed = true;
        }
        self.len = 0;
    }
}

impl Sink for FdSink {
    fn put(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.len == self.buf.len() {
                self.flush();
            }
            let n = bytes.len().min(self.buf.len() - self.len);
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
            bytes = &bytes[n..];
        }
    }
}

/// `snprintf` target: keeps at most `cap - 1` bytes, always terminates when
/// `cap > 0`, counts everything (the return value ISO C specifies).
struct BufSink {
    dst: *mut u8,
    cap: usize,
    len: usize,
}

impl Sink for BufSink {
    fn put(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.len + 1 < self.cap {
                // SAFETY: index < cap - 1, inside the caller's buffer.
                unsafe { *self.dst.add(self.len) = b };
            }
            self.len += 1;
        }
    }
}

impl BufSink {
    fn terminate(&self) {
        if self.cap > 0 {
            // SAFETY: min(len, cap - 1) < cap.
            unsafe { *self.dst.add(self.len.min(self.cap - 1)) = 0 };
        }
    }
}

// ------------------------------------------------------------------ formatting

#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

fn pad<S: Sink>(out: &mut S, c: u8, n: usize) {
    for _ in 0..n {
        out.put(&[c]);
    }
}

/// Emit `body` with sign/prefix and padding according to `spec`.
fn emit<S: Sink>(out: &mut S, spec: &Spec, prefix: &[u8], zeros: usize, body: &[u8]) -> usize {
    let len = prefix.len() + zeros + body.len();
    let fill = spec.width.saturating_sub(len);
    // '0' pads between prefix and digits; ignored with '-' or a precision.
    let zero_fill = spec.zero && !spec.left && spec.prec.is_none();
    if !spec.left && !zero_fill {
        pad(out, b' ', fill);
    }
    out.put(prefix);
    if zero_fill {
        pad(out, b'0', fill);
    }
    pad(out, b'0', zeros);
    out.put(body);
    if spec.left {
        pad(out, b' ', fill);
    }
    len + fill
}

fn digits(mut v: u64, base: u64, upper: bool, buf: &mut [u8; 24]) -> usize {
    let set: &[u8; 16] = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = set[(v % base) as usize];
        v /= base;
        if v == 0 {
            return i;
        }
    }
}

fn int<S: Sink>(out: &mut S, spec: &Spec, neg: bool, mag: u64, base: u64, upper: bool, conv: u8) -> usize {
    let mut buf = [0u8; 24];
    let start = digits(mag, base, upper, &mut buf);
    let mut body = &buf[start..];
    // ISO C: precision 0 with value 0 prints no digits.
    if spec.prec == Some(0) && mag == 0 {
        body = &[];
    }
    let mut zeros = spec.prec.unwrap_or(0).saturating_sub(body.len());
    let prefix: &[u8] = match conv {
        b'd' | b'i' if neg => b"-",
        b'd' | b'i' if spec.plus => b"+",
        b'd' | b'i' if spec.space => b" ",
        b'x' if spec.alt && mag != 0 => b"0x",
        b'X' if spec.alt && mag != 0 => b"0X",
        b'p' => b"0x",
        _ => b"",
    };
    if conv == b'o' && spec.alt && zeros == 0 && body.first() != Some(&b'0') {
        zeros = 1;
    }
    emit(out, spec, prefix, zeros, body)
}

// ------------------------------------------------------------ floating point

use core::fmt::Write as _;

/// Counts what would be written (first pass: padding needs the length).
struct Count(usize);
impl core::fmt::Write for Count {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0 += s.len();
        Ok(())
    }
}

/// Forwards to a sink (second pass).
struct Fwd<'a, S: Sink>(&'a mut S);
impl<S: Sink> core::fmt::Write for Fwd<'_, S> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.put(s.as_bytes());
        Ok(())
    }
}

/// A fixed buffer (for `%g`, which must strip zeros before writing).
struct Buf {
    b: [u8; 512],
    n: usize,
}
impl core::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = self.b.len() - self.n;
        let k = s.len().min(room);
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        Ok(())
    }
}

/// Rewrites Rust's exponent (`1.5e-7`) into C's (`1.5e-07`): passes the
/// mantissa through, keeps the exponent back until [`ExpFix::finish`].
struct ExpFix<'a, W: core::fmt::Write> {
    w: &'a mut W,
    upper: bool,
    /// `#` with precision 0: C still prints the point (`1.e+00`).
    dot: bool,
    in_exp: bool,
    exp: i32,
    neg: bool,
}
impl<W: core::fmt::Write> core::fmt::Write for ExpFix<'_, W> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if self.in_exp {
                match b {
                    b'-' => self.neg = true,
                    b'0'..=b'9' => self.exp = self.exp * 10 + i32::from(b - b'0'),
                    _ => {}
                }
            } else if b == b'e' {
                self.in_exp = true;
            } else {
                self.w.write_char(char::from(b))?;
            }
        }
        Ok(())
    }
}
impl<W: core::fmt::Write> ExpFix<'_, W> {
    fn finish(self) -> core::fmt::Result {
        if self.dot {
            self.w.write_char('.')?;
        }
        let e = if self.neg { -self.exp } else { self.exp };
        let sign = if e < 0 { '-' } else { '+' };
        let mark = if self.upper { 'E' } else { 'e' };
        write!(self.w, "{mark}{sign}{:02}", e.unsigned_abs())
    }
}

/// Decimal exponent of `v` once rounded to `p` significant digits.
fn exponent10(v: f64, p: usize) -> i32 {
    let mut c = Count(0);
    let mut x = ExpFix { w: &mut c, upper: false, dot: false, in_exp: false, exp: 0, neg: false };
    let _ = write!(x, "{:.*e}", p - 1, v);
    if x.neg { -x.exp } else { x.exp }
}

/// The digits of `|v|` for conversion `conv` (no sign, no padding).
fn float_body<W: core::fmt::Write>(w: &mut W, v: f64, conv: u8, prec: usize, alt: bool) -> core::fmt::Result {
    let upper = conv.is_ascii_uppercase();
    if !v.is_finite() {
        let t = match (v.is_nan(), upper) {
            (true, false) => "nan",
            (true, true) => "NAN",
            (false, false) => "inf",
            (false, true) => "INF",
        };
        return w.write_str(t);
    }
    match conv {
        b'f' | b'F' => {
            write!(w, "{:.*}", prec, v)?;
            if alt && prec == 0 {
                w.write_char('.')?;
            }
            Ok(())
        }
        b'e' | b'E' => {
            let mut x = ExpFix { w, upper, dot: alt && prec == 0, in_exp: false, exp: 0, neg: false };
            write!(x, "{:.*e}", prec, v)?;
            x.finish()
        }
        _ => {
            // %g: P significant digits, style by the exponent X (ISO C 7.21.6.1).
            let p = prec.clamp(1, 400);
            let x = exponent10(v, p);
            let mut b = Buf { b: [0; 512], n: 0 };
            let e_style = !(x >= -4 && (x as i64) < p as i64);
            if e_style {
                let mut f = ExpFix { w: &mut b, upper, dot: false, in_exp: false, exp: 0, neg: false };
                write!(f, "{:.*e}", p - 1, v)?;
                f.finish()?;
            } else {
                write!(b, "{:.*}", (p as i64 - 1 - i64::from(x)) as usize, v)?;
            }
            let all = &b.b[..b.n];
            let split = all.iter().position(|&c| c == b'e' || c == b'E').unwrap_or(all.len());
            let (mut mant, exp) = all.split_at(split);
            if !alt && mant.contains(&b'.') {
                while mant.last() == Some(&b'0') {
                    mant = &mant[..mant.len() - 1];
                }
                if mant.last() == Some(&b'.') {
                    mant = &mant[..mant.len() - 1];
                }
            } else if alt && !mant.contains(&b'.') {
                w.write_str(core::str::from_utf8(mant).unwrap_or(""))?;
                w.write_char('.')?;
                mant = &[];
            }
            w.write_str(core::str::from_utf8(mant).unwrap_or(""))?;
            w.write_str(core::str::from_utf8(exp).unwrap_or(""))
        }
    }
}

fn float<S: Sink>(out: &mut S, spec: &Spec, v: f64, conv: u8) -> usize {
    let prec = spec.prec.unwrap_or(6);
    let prefix: &[u8] = if v.is_sign_negative() {
        b"-"
    } else if spec.plus {
        b"+"
    } else if spec.space {
        b" "
    } else {
        b""
    };
    let a = v.abs();
    let mut c = Count(0);
    let _ = float_body(&mut c, a, conv, prec, spec.alt);
    let len = prefix.len() + c.0;
    let fill = spec.width.saturating_sub(len);
    let zero_fill = spec.zero && !spec.left && v.is_finite();
    if !spec.left && !zero_fill {
        pad(out, b' ', fill);
    }
    out.put(prefix);
    if zero_fill {
        pad(out, b'0', fill);
    }
    let _ = float_body(&mut Fwd(out), a, conv, prec, spec.alt);
    if spec.left {
        pad(out, b' ', fill);
    }
    len + fill
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Len {
    Hh,
    H,
    Int,
    L,
    Ll,
    Size,
}

/// Core of every `printf`: returns the number of bytes produced.
///
/// # Safety
/// `fmt` is NUL-terminated and `ap` holds arguments matching it (C contract).
unsafe fn format<S: Sink>(out: &mut S, fmt: *const c_char, ap: &mut VaList<'_>) -> usize {
    // SAFETY: C contract — `fmt` is NUL-terminated.
    let f = unsafe { core::slice::from_raw_parts(fmt.cast::<u8>(), cstr_len(fmt)) };
    let mut total = 0usize;
    let mut i = 0;
    while i < f.len() {
        // Literal run up to the next '%'.
        let run = f[i..].iter().position(|&b| b == b'%').unwrap_or(f.len() - i);
        if run > 0 {
            out.put(&f[i..i + run]);
            total += run;
            i += run;
            continue;
        }
        let conv_start = i;
        i += 1; // skip '%'
        let mut spec = Spec::default();
        while i < f.len() {
            match f[i] {
                b'-' => spec.left = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alt = true,
                b'0' => spec.zero = true,
                _ => break,
            }
            i += 1;
        }
        if i < f.len() && f[i] == b'*' {
            // SAFETY: C contract — a `*` width is an int argument.
            let w: c_int = unsafe { ap.next_arg() };
            if w < 0 {
                spec.left = true;
            }
            spec.width = w.unsigned_abs() as usize;
            i += 1;
        } else {
            while i < f.len() && f[i].is_ascii_digit() {
                spec.width = spec.width.saturating_mul(10).saturating_add(usize::from(f[i] - b'0'));
                i += 1;
            }
        }
        if i < f.len() && f[i] == b'.' {
            i += 1;
            if i < f.len() && f[i] == b'*' {
                // SAFETY: C contract — a `*` precision is an int argument.
                let p: c_int = unsafe { ap.next_arg() };
                spec.prec = usize::try_from(p).ok(); // negative = as if omitted
                i += 1;
            } else {
                let mut p = 0usize;
                while i < f.len() && f[i].is_ascii_digit() {
                    p = p.saturating_mul(10).saturating_add(usize::from(f[i] - b'0'));
                    i += 1;
                }
                spec.prec = Some(p);
            }
        }
        let mut len = Len::Int;
        while i < f.len() {
            len = match (f[i], len) {
                (b'h', Len::H) => Len::Hh,
                (b'h', _) => Len::H,
                (b'l', Len::L) => Len::Ll,
                (b'l', _) => Len::L,
                (b'z' | b'j' | b't', _) => Len::Size,
                _ => break,
            };
            i += 1;
        }
        if i >= f.len() {
            // Dangling '%' at the end: print it as written.
            out.put(&f[conv_start..]);
            total += f.len() - conv_start;
            break;
        }
        let conv = f[i];
        i += 1;
        // SAFETY (all next_arg calls below): C contract — the argument for this
        // conversion has the type the length modifier names (after promotion).
        total += match conv {
            b'd' | b'i' => {
                let v: i64 = match len {
                    Len::Hh => i64::from(unsafe { ap.next_arg::<c_int>() } as i8),
                    Len::H => i64::from(unsafe { ap.next_arg::<c_int>() } as i16),
                    Len::Int => i64::from(unsafe { ap.next_arg::<c_int>() }),
                    Len::L | Len::Ll | Len::Size => unsafe { ap.next_arg::<i64>() },
                };
                int(out, &spec, v < 0, v.unsigned_abs(), 10, false, conv)
            }
            b'u' | b'o' | b'x' | b'X' => {
                let v: u64 = match len {
                    Len::Hh => u64::from(unsafe { ap.next_arg::<u32>() } as u8),
                    Len::H => u64::from(unsafe { ap.next_arg::<u32>() } as u16),
                    Len::Int => u64::from(unsafe { ap.next_arg::<u32>() }),
                    Len::L | Len::Ll | Len::Size => unsafe { ap.next_arg::<u64>() },
                };
                let base = match conv {
                    b'o' => 8,
                    b'u' => 10,
                    _ => 16,
                };
                int(out, &spec, false, v, base, conv == b'X', conv)
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                // x86_64 (soft-float ABI): the double arrives as its bit
                // pattern in a general-purpose register. AArch64 has hardware
                // FP: it comes in a vector register (va_list knows where).
                // `float` is promoted to double either way.
                #[cfg(target_arch = "x86_64")]
                let v = f64::from_bits(unsafe { ap.next_arg::<u64>() });
                #[cfg(not(target_arch = "x86_64"))]
                let v = unsafe { ap.next_arg::<f64>() };
                float(out, &spec, v, conv)
            }
            b'p' => {
                let p: *const c_void = unsafe { ap.next_arg() };
                int(out, &spec, false, p as u64, 16, false, b'p')
            }
            b'c' => {
                let c = unsafe { ap.next_arg::<c_int>() } as u8;
                emit(out, &spec, b"", 0, &[c])
            }
            b's' => {
                let s: *const c_char = unsafe { ap.next_arg() };
                let bytes: &[u8] = if s.is_null() {
                    b"(null)"
                } else {
                    // Honour the precision without reading past it: a %.*s
                    // argument need not be NUL-terminated.
                    let n = unsafe { crate::string::strnlen(s, spec.prec.unwrap_or(usize::MAX)) };
                    unsafe { core::slice::from_raw_parts(s.cast::<u8>(), n) }
                };
                let body = &bytes[..bytes.len().min(spec.prec.unwrap_or(usize::MAX))];
                emit(out, &Spec { zero: false, prec: None, ..spec }, b"", 0, body)
            }
            b'n' => {
                let p: *mut c_int = unsafe { ap.next_arg() };
                if !p.is_null() {
                    unsafe { *p = total as c_int };
                }
                0
            }
            b'%' => {
                out.put(b"%");
                1
            }
            _ => {
                // Unsupported (e.g. %a): show the directive, consume nothing.
                out.put(&f[conv_start..i]);
                i - conv_start
            }
        };
    }
    total
}

fn ret(n: usize) -> c_int {
    c_int::try_from(n).unwrap_or_else(|_| {
        errno::set(errno::ERANGE);
        -1
    })
}

#[no_mangle]
pub unsafe extern "C" fn vfprintf(f: *mut FILE, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    // SAFETY: forwarded C contract.
    let mut sink = FdSink::new(unsafe { fd_of(f) });
    let n = unsafe { format(&mut sink, fmt, &mut ap) };
    sink.flush();
    if sink.failed {
        return -1; // errno set by write()
    }
    ret(n)
}

#[no_mangle]
pub unsafe extern "C" fn fprintf(f: *mut FILE, fmt: *const c_char, ap: ...) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { vfprintf(f, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C" fn vprintf(fmt: *const c_char, ap: VaList<'_>) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { vfprintf(stdout.0, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C" fn printf(fmt: *const c_char, ap: ...) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { vfprintf(stdout.0, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C" fn vsnprintf(dst: *mut c_char, cap: size_t, fmt: *const c_char, mut ap: VaList<'_>) -> c_int {
    let mut sink = BufSink { dst: dst.cast(), cap, len: 0 };
    // SAFETY: forwarded C contract — `dst` is writable for `cap` bytes.
    let n = unsafe { format(&mut sink, fmt, &mut ap) };
    sink.terminate();
    ret(n)
}

#[no_mangle]
pub unsafe extern "C" fn snprintf(dst: *mut c_char, cap: size_t, fmt: *const c_char, ap: ...) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { vsnprintf(dst, cap, fmt, ap) }
}

/// Unbounded, as ISO C defines it. Prefer `snprintf`.
#[no_mangle]
pub unsafe extern "C" fn vsprintf(dst: *mut c_char, fmt: *const c_char, ap: VaList<'_>) -> c_int {
    // SAFETY: forwarded C contract — the caller guarantees enough room.
    unsafe { vsnprintf(dst, usize::MAX, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C" fn sprintf(dst: *mut c_char, fmt: *const c_char, ap: ...) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { vsnprintf(dst, usize::MAX, fmt, ap) }
}

// ------------------------------------------------------------ character output

#[no_mangle]
pub unsafe extern "C" fn fputc(c: c_int, f: *mut FILE) -> c_int {
    // SAFETY: forwarded C contract.
    if put_fd(unsafe { fd_of(f) }, &[c as u8]) {
        c_int::from(c as u8)
    } else {
        unsafe { mark_err(f) };
        EOF
    }
}

#[no_mangle]
pub unsafe extern "C" fn putc(c: c_int, f: *mut FILE) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { fputc(c, f) }
}

#[no_mangle]
pub extern "C" fn putchar(c: c_int) -> c_int {
    // SAFETY: stdout is a valid stream.
    unsafe { fputc(c, stdout.0) }
}

#[no_mangle]
pub unsafe extern "C" fn fputs(s: *const c_char, f: *mut FILE) -> c_int {
    // SAFETY: C contract — `s` is NUL-terminated.
    let bytes = unsafe { core::slice::from_raw_parts(s.cast::<u8>(), cstr_len(s)) };
    if put_fd(unsafe { fd_of(f) }, bytes) {
        0
    } else {
        EOF
    }
}

#[no_mangle]
pub unsafe extern "C" fn puts(s: *const c_char) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe {
        if fputs(s, stdout.0) == EOF || fputc(c_int::from(b'\n'), stdout.0) == EOF {
            return EOF;
        }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn fwrite(p: *const c_void, size: size_t, n: size_t, f: *mut FILE) -> size_t {
    let Some(total) = size.checked_mul(n) else {
        errno::set(errno::EINVAL);
        return 0;
    };
    if total == 0 {
        return 0;
    }
    // SAFETY: C contract — `p` is readable for size*n bytes.
    let w = unsafe { crate::unistd::write(fd_of(f), p, total) };
    if w < 0 {
        0
    } else {
        w as usize / size
    }
}

/// Streams are unbuffered: nothing is ever pending.
#[no_mangle]
pub extern "C" fn fflush(_f: *mut FILE) -> c_int {
    0
}

// ------------------------------------------------------------- character input

#[no_mangle]
pub unsafe extern "C" fn fgetc(f: *mut FILE) -> c_int {
    let mut b = 0u8;
    // SAFETY: one writable byte.
    let r = unsafe { crate::unistd::read(fd_of(f), (&raw mut b).cast(), 1) };
    if r == 1 {
        c_int::from(b)
    } else {
        // SAFETY: `f` is a valid stream (C contract).
        unsafe {
            if r == 0 {
                mark_eof(f);
            } else {
                mark_err(f);
            }
        }
        EOF
    }
}

#[no_mangle]
pub unsafe extern "C" fn getc(f: *mut FILE) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe { fgetc(f) }
}

#[no_mangle]
pub extern "C" fn getchar() -> c_int {
    // SAFETY: stdin is a valid stream.
    unsafe { fgetc(stdin.0) }
}

/// Reads up to `n - 1` bytes, stopping after a newline; always terminates.
#[no_mangle]
pub unsafe extern "C" fn fgets(s: *mut c_char, n: c_int, f: *mut FILE) -> *mut c_char {
    let Ok(n) = usize::try_from(n) else {
        return core::ptr::null_mut();
    };
    if n == 0 {
        return core::ptr::null_mut();
    }
    let mut i = 0;
    // SAFETY: C contract — `s` is writable for `n` bytes; i < n - 1 inside.
    unsafe {
        while i + 1 < n {
            let c = fgetc(f);
            if c == EOF {
                break;
            }
            *s.add(i) = c as c_char;
            i += 1;
            if c == c_int::from(b'\n') {
                break;
            }
        }
        if i == 0 {
            return core::ptr::null_mut();
        }
        *s.add(i) = 0;
    }
    s
}

#[no_mangle]
pub unsafe extern "C" fn perror(msg: *const c_char) {
    // SAFETY: errno cell is always valid; `msg` NUL-terminated or null.
    let e = unsafe { *errno::__errno_location() };
    let text = errno::message(e);
    let err = stderr.0;
    unsafe {
        if !msg.is_null() && *msg != 0 {
            fputs(msg, err);
            fputs(c": ".as_ptr(), err);
        }
        fputs(text.as_ptr().cast(), err);
        fputc(c_int::from(b'\n'), err);
    }
}

// ------------------------------------------------------------- file streams

unsafe fn mark_eof(f: *mut FILE) {
    if !f.is_null() {
        // SAFETY: C contract — `f` is a valid stream.
        unsafe { (*f).eof = true };
    }
}

unsafe fn mark_err(f: *mut FILE) {
    if !f.is_null() {
        // SAFETY: C contract — `f` is a valid stream.
        unsafe { (*f).err = true };
    }
}

/// `fopen` modes: r, w, a, with optional `+` (and `b`, which means nothing here).
#[no_mangle]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE {
    use xstd::vfs::flags::*;
    if mode.is_null() {
        errno::set(errno::EINVAL);
        return core::ptr::null_mut();
    }
    // SAFETY: C contract — `mode` is NUL-terminated.
    let m = unsafe { core::slice::from_raw_parts(mode.cast::<u8>(), cstr_len(mode)) };
    let plus = m.contains(&b'+');
    let fl = match (m.first(), plus) {
        (Some(b'r'), false) => O_RDONLY,
        (Some(b'r'), true) => O_RDWR,
        (Some(b'w'), p) => (if p { O_RDWR } else { O_WRONLY }) | O_CREAT | O_TRUNC,
        (Some(b'a'), p) => (if p { O_RDWR } else { O_WRONLY }) | O_CREAT | O_APPEND,
        _ => {
            errno::set(errno::EINVAL);
            return core::ptr::null_mut();
        }
    };
    // SAFETY: forwarded C contract.
    let fd = unsafe { crate::fs::open(path, fl as c_int) };
    if fd < 0 {
        return core::ptr::null_mut();
    }
    let f = crate::malloc::malloc(core::mem::size_of::<FILE>()).cast::<FILE>();
    if f.is_null() {
        crate::fs::close(fd);
        return f;
    }
    // SAFETY: freshly allocated, properly sized.
    unsafe { f.write(FILE { fd, eof: false, err: false, owned: true }) };
    f
}

#[no_mangle]
pub unsafe extern "C" fn fclose(f: *mut FILE) -> c_int {
    if f.is_null() {
        errno::set(errno::EBADF);
        return EOF;
    }
    // SAFETY: C contract — `f` is a valid stream.
    unsafe {
        let r = crate::fs::close((*f).fd);
        if (*f).owned {
            crate::malloc::free(f.cast());
        }
        if r == 0 {
            0
        } else {
            EOF
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn fread(p: *mut c_void, size: size_t, n: size_t, f: *mut FILE) -> size_t {
    let Some(total) = size.checked_mul(n) else {
        errno::set(errno::EINVAL);
        return 0;
    };
    if total == 0 {
        return 0;
    }
    let mut done = 0usize;
    // SAFETY: C contract — `p` holds size*n bytes, `f` is a valid stream.
    unsafe {
        while done < total {
            let r = crate::unistd::read(fd_of(f), p.cast::<u8>().add(done).cast(), total - done);
            if r <= 0 {
                if r == 0 {
                    mark_eof(f);
                } else {
                    mark_err(f);
                }
                break;
            }
            done += r as usize;
        }
    }
    done / size
}

#[no_mangle]
pub unsafe extern "C" fn fseek(f: *mut FILE, off: c_long, whence: c_int) -> c_int {
    // SAFETY: C contract — `f` is a valid stream.
    unsafe {
        if crate::fs::lseek(fd_of(f), off, whence) < 0 {
            return -1;
        }
        (*f).eof = false;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn ftell(f: *mut FILE) -> c_long {
    // SAFETY: C contract — `f` is a valid stream.
    crate::fs::tell(unsafe { fd_of(f) })
}

#[no_mangle]
pub unsafe extern "C" fn rewind(f: *mut FILE) {
    // SAFETY: forwarded C contract.
    unsafe {
        fseek(f, 0, crate::fs::SEEK_SET);
        if !f.is_null() {
            (*f).err = false;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn feof(f: *mut FILE) -> c_int {
    // SAFETY: C contract — `f` is a valid stream.
    c_int::from(!f.is_null() && unsafe { (*f).eof })
}

#[no_mangle]
pub unsafe extern "C" fn ferror(f: *mut FILE) -> c_int {
    // SAFETY: C contract — `f` is a valid stream.
    c_int::from(!f.is_null() && unsafe { (*f).err })
}

#[no_mangle]
pub unsafe extern "C" fn clearerr(f: *mut FILE) {
    if !f.is_null() {
        // SAFETY: C contract — `f` is a valid stream.
        unsafe {
            (*f).eof = false;
            (*f).err = false;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn fileno(f: *mut FILE) -> c_int {
    // SAFETY: C contract.
    unsafe { fd_of(f) }
}
