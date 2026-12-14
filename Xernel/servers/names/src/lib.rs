#![no_std]

//! Name server: a table from names to capabilities.
//!
//! Every client reaches it through a **badged** cap its parent gave it; the
//! badge says who is asking. `REGISTER` stores a copy of the cap that came with
//! the message under a name (first come, first served), `LOOKUP` hands a copy
//! back, `UNREGISTER` removes a name — only for the badge that registered it.
//!
//! The server holds no authority of its own beyond what was published to it:
//! it cannot invent caps, only pass on what it was given.
//!
//! Stale names (since 0.38): an endpoint dies with the process that created
//! it. A name whose endpoint is dead is dropped the next time anyone touches
//! it — `LOOKUP` then says `ENOENT`, and a restarted server can `REGISTER`
//! the same name again instead of getting `EEXIST`. Names for other caps
//! (no lifetime) stay until their publisher withdraws them.

use xstd::ipc::{self, Msg};
use xstd::names::{NAME_MAX, OP_LOOKUP, OP_REGISTER, OP_UNREGISTER};
use xstd::vfs::err;
use xstd::{io, process};

/// Slot the parent puts our (unbadged) service endpoint into.
const SERVICE_EP: u64 = 6;
/// Incoming cap and reply cap land here first.
const SCRATCH: u64 = 8;
const REPLY: u64 = 9;
/// Published caps live in slots `STORE..STORE + ENTRIES`.
const STORE: u64 = 16;
const ENTRIES: usize = 40;

#[derive(Clone, Copy)]
struct Entry {
    name: [u8; NAME_MAX],
    len: usize,
    owner: u64,
}

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

fn drop_entry(table: &mut [Option<Entry>; ENTRIES], i: usize) {
    let _ = ipc::cap_delete(STORE + i as u64);
    table[i] = None;
}

fn answer(word: i64, cap: u64) {
    let _ = ipc::reply(REPLY, &Msg::new(word as u64), cap);
}

/// The server loop. Never returns: on a lost service endpoint it exits.
///
/// The same code runs in either position (since 0.56): as its own process
/// (`main.rs`, the default) or built into the kernel as a kernel module,
/// where every `xstd` call is a direct call into the kernel instead of a
/// trap. Clients cannot tell the difference — the protocol and the caps
/// are the same.
pub fn serve() -> ! {
    let mut table: [Option<Entry>; ENTRIES] = [None; ENTRIES];
    log("[names] bereit\n");
    let mut m = Msg::new(0);
    loop {
        // Leftovers from a message we ignored must not block the next receive.
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        if ipc::recv_msg(SERVICE_EP, &mut m, SCRATCH, REPLY).is_err() {
            log("[names] kein Service-Endpoint — Ende\n");
            process::exit(1);
        }
        let name = m.payload();
        let badge = m.badge;
        if badge == 0 {
            answer(-err::EPERM, ipc::NO_CAP); // anonymous callers are refused
            continue;
        }
        if name.is_empty() || name.len() > NAME_MAX {
            answer(-err::EINVAL, ipc::NO_CAP);
            continue;
        }
        let mut found = table
            .iter()
            .position(|e| e.is_some_and(|e| &e.name[..e.len] == name));
        if let Some(i) = found {
            if ipc::endpoint_alive(STORE + i as u64) == Ok(false) {
                drop_entry(&mut table, i);
                found = None;
            }
        }
        match m.word {
            OP_REGISTER => {
                if found.is_some() {
                    answer(-err::EEXIST, ipc::NO_CAP);
                    continue;
                }
                // A full table first sheds names whose endpoints died.
                for i in 0..ENTRIES {
                    if table[i].is_some() && ipc::endpoint_alive(STORE + i as u64) == Ok(false) {
                        drop_entry(&mut table, i);
                    }
                }
                let Some(i) = table.iter().position(Option::is_none) else {
                    answer(-err::ENOSPC, ipc::NO_CAP);
                    continue;
                };
                if ipc::cap_move(SCRATCH, STORE + i as u64).is_err() {
                    answer(-err::EINVAL, ipc::NO_CAP); // no cap came with it
                    continue;
                }
                let mut e = Entry { name: [0; NAME_MAX], len: name.len(), owner: badge };
                e.name[..name.len()].copy_from_slice(name);
                table[i] = Some(e);
                answer(0, ipc::NO_CAP);
            }
            OP_LOOKUP => match found {
                Some(i) => answer(0, STORE + i as u64),
                None => answer(-err::ENOENT, ipc::NO_CAP),
            },
            OP_UNREGISTER => match found {
                Some(i) if table[i].is_some_and(|e| e.owner == badge) => {
                    drop_entry(&mut table, i);
                    answer(0, ipc::NO_CAP);
                }
                Some(_) => answer(-err::EPERM, ipc::NO_CAP),
                None => answer(-err::ENOENT, ipc::NO_CAP),
            },
            _ => answer(-err::ENOSYS, ipc::NO_CAP),
        }
    }
}
