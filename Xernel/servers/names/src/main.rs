#![no_std]
#![no_main]

//! The name server as its own process (position `prozess`). The server
//! itself lives in `lib.rs`, so the kernel can link the same code as a
//! kernel module (position `kern`, since 0.56).

use xstd::{io, process};

#[no_mangle]
pub extern "C" fn _start() -> ! {
    names::serve()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let _ = io::write(io::STDOUT, b"[names] interner Fehler (panic)\n");
    process::exit(134)
}
