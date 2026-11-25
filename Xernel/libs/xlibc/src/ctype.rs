//! `ctype.h` for the "C" locale (the only locale xlibc has). Arguments outside
//! `0..=255` (other than `EOF`) are undefined behaviour in C; here they simply
//! classify as "no".

use crate::types::c_int;

fn byte(c: c_int) -> Option<u8> {
    u8::try_from(c).ok()
}

macro_rules! class {
    ($name:ident, $pred:expr) => {
        #[no_mangle]
        pub extern "C" fn $name(c: c_int) -> c_int {
            let f: fn(u8) -> bool = $pred;
            c_int::from(byte(c).is_some_and(f))
        }
    };
}

class!(isalpha, |b| b.is_ascii_alphabetic());
class!(isdigit, |b| b.is_ascii_digit());
class!(isalnum, |b| b.is_ascii_alphanumeric());
class!(isxdigit, |b| b.is_ascii_hexdigit());
class!(isupper, |b| b.is_ascii_uppercase());
class!(islower, |b| b.is_ascii_lowercase());
class!(ispunct, |b| b.is_ascii_punctuation());
class!(isgraph, |b| b.is_ascii_graphic());
class!(isprint, |b| b == b' ' || b.is_ascii_graphic());
class!(iscntrl, |b| b.is_ascii_control());
// C's isspace includes \v (0x0b), which Rust's is_ascii_whitespace does not.
class!(isspace, |b| b == b' ' || (b'\t'..=b'\r').contains(&b));

#[no_mangle]
pub extern "C" fn toupper(c: c_int) -> c_int {
    byte(c).map_or(c, |b| c_int::from(b.to_ascii_uppercase()))
}

#[no_mangle]
pub extern "C" fn tolower(c: c_int) -> c_int {
    byte(c).map_or(c, |b| c_int::from(b.to_ascii_lowercase()))
}
