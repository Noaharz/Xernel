#![no_std]
#![no_main]

//! VFS server — the first Xernel server that is its own program image.
//!
//! Serves a hierarchical in-memory file system (a ramdisk) over the protocol
//! in `xstd::vfs`. It publishes itself as `"vfs"` at the name service; a
//! client that looks it up opens a session (`OP_SESSION`) and gets back its own
//! **badged** cap — the kernel stamps that badge on every later message, so a
//! client cannot pose as another — and a shared frame, paid from this server's
//! own Untyped budget. Requests are `CALL`s; the answer comes with `REPLY`.
//!
//! Everything is a ramdisk except **`/data`** (since 0.41): if a block driver
//! is published as `"blk"`, that subtree lives on its disk (see `store.rs`) —
//! every change under `/data` is durable before the reply goes out.

extern crate alloc;

mod store;

use alloc::vec;
use alloc::vec::Vec;

use xstd::ipc::{self, Msg};
use xstd::vfs::{self, err, flags::*, DirEntry, Request, Stat};
use xstd::{blk, io, names, process, shm};

use store::Store;

#[global_allocator]
static HEAP: xstd::heap::Heap = xstd::heap::Heap;

/// Slots the parent fills: a badged cap to the name service, and our budget.
const NAMES: u64 = 6;
const _BUDGET: u64 = 7;
/// Our own service endpoint (created at start, published as "vfs").
const SERVICE_EP: u64 = 8;
/// A cap arriving with a message, and the reply cap of the current call.
const SCRATCH: u64 = 9;
const REPLY: u64 = 10;
/// The block driver: published cap (temporary), session cap, shared frame.
const BLK_TMP: u64 = 11;
const BLK_EP: u64 = 12;
const BLK_FRAME: u64 = 13;
/// Per-client slots: frame at `CLIENT_SLOTS + 2b`, the client's badged cap at
/// `+ 2b + 1` (kept so the server can hand it out again on a repeated SESSION).
const CLIENT_SLOTS: u64 = 16;
const MAX_CLIENTS: usize = 16;
const MAX_FDS: usize = 32;
/// Cap on one file's size, so one client cannot eat all RAM in one write.
const FILE_MAX: usize = 1 << 20;

fn log(s: &str) {
    let _ = io::write(io::STDOUT, s.as_bytes());
}

// ------------------------------------------------------------------ the tree

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
}

struct Node {
    kind: Kind,
    name: Vec<u8>,
    parent: usize,
    children: Vec<usize>,
    data: Vec<u8>,
    /// Still linked into the tree? An unlinked node lives on while open.
    linked: bool,
    open: usize,
}

struct Fs {
    nodes: Vec<Option<Node>>,
    /// The `/data` directory, when a disk backs it.
    data: Option<usize>,
    /// Something under `/data` changed since the last commit.
    dirty: bool,
}

const ROOT: usize = 0;

impl Fs {
    fn new() -> Self {
        let root = Node {
            kind: Kind::Dir,
            name: Vec::new(),
            parent: ROOT,
            children: Vec::new(),
            data: Vec::new(),
            linked: true,
            open: 0,
        };
        Self { nodes: vec![Some(root)], data: None, dirty: false }
    }

    /// Is `id` `/data` or inside it?
    fn persistent(&self, mut id: usize) -> bool {
        let Some(d) = self.data else {
            return false;
        };
        loop {
            if id == d {
                return true;
            }
            if id == ROOT {
                return false;
            }
            id = self.node(id).parent;
        }
    }

    fn touch(&mut self, id: usize) {
        if self.persistent(id) {
            self.dirty = true;
        }
    }

    /// `/data` as snapshot records (pre-order; index 0 = `/data` itself).
    fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let Some(d) = self.data else {
            return out;
        };
        let mut stack: Vec<(usize, usize)> = self.node(d).children.iter().rev().map(|&c| (c, 0)).collect();
        let mut next = 1;
        while let Some((id, parent)) = stack.pop() {
            let n = self.node(id);
            let kind = if n.kind == Kind::Dir { store::KIND_DIR } else { store::KIND_FILE };
            store::put_record(&mut out, kind, parent, &n.name, &n.data);
            let me = next;
            next += 1;
            stack.extend(n.children.iter().rev().map(|&c| (c, me)));
        }
        out
    }

    /// Bytes `serialize` would produce.
    fn serialized_len(&self) -> usize {
        let Some(d) = self.data else {
            return 0;
        };
        let mut stack = self.node(d).children.clone();
        let mut total = 0;
        while let Some(id) = stack.pop() {
            let n = self.node(id);
            total += store::RECORD_HEAD + n.name.len() + n.data.len();
            stack.extend_from_slice(&n.children);
        }
        total
    }

    /// Rebuild `/data` from records read off the disk.
    fn load(&mut self, recs: &[store::Record]) {
        let Some(d) = self.data else {
            return;
        };
        let mut ids = vec![d];
        for r in recs {
            let parent = ids[r.parent];
            let kind = if r.kind == store::KIND_DIR { Kind::Dir } else { Kind::File };
            let ok = self.node(parent).kind == Kind::Dir && self.child(parent, &r.name).is_none();
            let id = if ok { self.insert(parent, &r.name, kind) } else { parent };
            if ok && kind == Kind::File {
                self.node_mut(id).data = r.data.clone();
            }
            ids.push(id);
        }
    }

    fn node(&self, i: usize) -> &Node {
        self.nodes[i].as_ref().expect("dangling node")
    }

    fn node_mut(&mut self, i: usize) -> &mut Node {
        self.nodes[i].as_mut().expect("dangling node")
    }

    fn child(&self, dir: usize, name: &[u8]) -> Option<usize> {
        self.node(dir).children.iter().copied().find(|&c| self.node(c).name == name)
    }

    /// Resolve all but the last component: `(parent dir, last name)`.
    /// The root itself has an empty last name.
    fn split<'a>(&self, path: &'a [u8]) -> Result<(usize, &'a [u8]), i64> {
        let comps: Vec<&[u8]> = path.split(|&b| b == b'/').filter(|c| !c.is_empty() && *c != b".").collect();
        let mut dir = ROOT;
        let Some((last, init)) = comps.split_last() else {
            return Ok((ROOT, b""));
        };
        for c in init {
            dir = self.step(dir, c)?;
        }
        if *last == b".." {
            return Ok((self.node(dir).parent, b""));
        }
        if last.len() > vfs::NAME_MAX {
            return Err(err::ENAMETOOLONG);
        }
        Ok((dir, last))
    }

    fn step(&self, dir: usize, c: &[u8]) -> Result<usize, i64> {
        if self.node(dir).kind != Kind::Dir {
            return Err(err::ENOTDIR);
        }
        if c == b".." {
            return Ok(self.node(dir).parent);
        }
        let next = self.child(dir, c).ok_or(err::ENOENT)?;
        Ok(next)
    }

    fn lookup(&self, path: &[u8]) -> Result<usize, i64> {
        let (dir, name) = self.split(path)?;
        if name.is_empty() {
            return Ok(dir);
        }
        if self.node(dir).kind != Kind::Dir {
            return Err(err::ENOTDIR);
        }
        self.child(dir, name).ok_or(err::ENOENT)
    }

    fn create(&mut self, path: &[u8], kind: Kind) -> Result<usize, i64> {
        let (dir, name) = self.split(path)?;
        if name.is_empty() {
            return Err(err::EEXIST); // "/" or "x/.." always exists
        }
        if self.node(dir).kind != Kind::Dir {
            return Err(err::ENOTDIR);
        }
        if self.child(dir, name).is_some() {
            return Err(err::EEXIST);
        }
        self.touch(dir);
        Ok(self.insert(dir, name, kind))
    }

    fn insert(&mut self, dir: usize, name: &[u8], kind: Kind) -> usize {
        let n = Node {
            kind,
            name: name.to_vec(),
            parent: dir,
            children: Vec::new(),
            data: Vec::new(),
            linked: true,
            open: 0,
        };
        let id = match self.nodes.iter().position(Option::is_none) {
            Some(free) => {
                self.nodes[free] = Some(n);
                free
            }
            None => {
                self.nodes.push(Some(n));
                self.nodes.len() - 1
            }
        };
        self.node_mut(dir).children.push(id);
        id
    }

    fn unlink(&mut self, path: &[u8], want_dir: bool) -> Result<(), i64> {
        let id = self.lookup(path)?;
        if id == ROOT || Some(id) == self.data {
            return Err(err::EBUSY); // the root and the mount point stay
        }
        let n = self.node(id);
        match (n.kind, want_dir) {
            (Kind::Dir, false) => return Err(err::EISDIR),
            (Kind::File, true) => return Err(err::ENOTDIR),
            (Kind::Dir, true) if !n.children.is_empty() => return Err(err::ENOTEMPTY),
            _ => {}
        }
        let parent = n.parent;
        self.touch(parent);
        self.node_mut(parent).children.retain(|&c| c != id);
        self.node_mut(id).linked = false;
        self.collect(id);
        Ok(())
    }

    /// Free a node nobody can reach any more (unlinked and not open).
    fn collect(&mut self, id: usize) {
        let n = self.node(id);
        if !n.linked && n.open == 0 {
            self.nodes[id] = None;
        }
    }

    fn stat(&self, id: usize) -> Stat {
        let n = self.node(id);
        Stat {
            ino: id as u64 + 1,
            kind: if n.kind == Kind::Dir { vfs::KIND_DIR } else { vfs::KIND_FILE },
            size: if n.kind == Kind::Dir { n.children.len() as u64 } else { n.data.len() as u64 },
            nlink: u64::from(n.linked),
        }
    }
}

// --------------------------------------------------------------- the clients

#[derive(Clone, Copy)]
struct Fd {
    node: usize,
    flags: u64,
}

struct Client {
    frame: u64, // mapped address, 0 = no session
    fds: [Option<Fd>; MAX_FDS],
}

impl Client {
    const fn new() -> Self {
        Self { frame: 0, fds: [None; MAX_FDS] }
    }
}

const fn frame_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64
}

const fn badge_slot(b: usize) -> u64 {
    CLIENT_SLOTS + 2 * b as u64 + 1
}

struct Server {
    fs: Fs,
    clients: Vec<Client>,
    store: Option<Store>,
}

impl Server {
    fn fd(&self, b: usize, fd: u64) -> Result<Fd, i64> {
        let i = usize::try_from(fd).map_err(|_| err::EBADF)?;
        self.clients[b].fds.get(i).copied().flatten().ok_or(err::EBADF)
    }

    /// Handle one request whose header and payload sit in the client's frame.
    fn handle(&mut self, b: usize, op: u64) -> i64 {
        let base = self.clients[b].frame;
        // SAFETY: the frame is FRAME_BYTES long and mapped for this client;
        // the client may scribble on it concurrently, so every length from it
        // is clamped before use.
        let frame = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, vfs::FRAME_BYTES) };
        let req: Request = unsafe { core::ptr::read_volatile(base as *const Request) };
        let path_len = (req.path_len as usize).min(vfs::PATH_MAX);
        let path: Vec<u8> = frame[vfs::PATH_OFF..vfs::PATH_OFF + path_len].to_vec();
        let res = match op {
            vfs::OP_MKDIR | vfs::OP_OPEN if !self.room(store::RECORD_HEAD + vfs::NAME_MAX) => Err(err::ENOSPC),
            vfs::OP_OPEN => self.open(b, &path, req.flags),
            vfs::OP_CLOSE => self.close(b, req.fd),
            vfs::OP_PREAD => self.pread(b, req.fd, req.offset, req.len, &mut frame[vfs::DATA_OFF..]),
            vfs::OP_PWRITE => self.pwrite(b, req.fd, req.offset, req.len, &frame[vfs::DATA_OFF..]),
            vfs::OP_STAT => self.fs.lookup(&path).map(|id| put(frame, self.fs.stat(id))),
            vfs::OP_FSTAT => self.fd(b, req.fd).map(|f| put(frame, self.fs.stat(f.node))),
            vfs::OP_READDIR => self.readdir(b, req.fd, req.offset, frame),
            vfs::OP_MKDIR => self.fs.create(&path, Kind::Dir).map(|_| 0),
            vfs::OP_UNLINK => self.fs.unlink(&path, req.flags == vfs::UNLINK_DIR).map(|_| 0),
            vfs::OP_TRUNCATE => self.truncate(b, req.fd, req.len),
            _ => Err(err::ENOSYS),
        };
        let res = if self.fs.dirty { self.commit().and(res) } else { res };
        res.unwrap_or_else(|e| -e)
    }

    /// Would `/data` still fit on the disk with `extra` more bytes?
    fn room(&self, extra: usize) -> bool {
        self.store.as_ref().is_none_or(|st| self.fs.serialized_len() + extra <= st.capacity())
    }

    /// Write `/data` through to the disk before the reply goes out.
    fn commit(&mut self) -> Result<i64, i64> {
        self.fs.dirty = false;
        match self.store.as_mut() {
            Some(st) => st.commit(self.fs.serialize()).map(|()| 0),
            None => Ok(0),
        }
    }

    fn open(&mut self, b: usize, path: &[u8], fl: u64) -> Result<i64, i64> {
        let slot = self.clients[b].fds.iter().position(Option::is_none).ok_or(err::EMFILE)?;
        let id = match self.fs.lookup(path) {
            Ok(_) if fl & O_CREAT != 0 && fl & O_EXCL != 0 => return Err(err::EEXIST),
            Ok(id) => id,
            Err(e) if e == err::ENOENT && fl & O_CREAT != 0 => self.fs.create(path, Kind::File)?,
            Err(e) => return Err(e),
        };
        let writes = fl & O_ACCMODE != O_RDONLY;
        match self.fs.node(id).kind {
            Kind::Dir if writes => return Err(err::EISDIR),
            Kind::File if fl & O_DIRECTORY != 0 => return Err(err::ENOTDIR),
            Kind::File if fl & O_TRUNC != 0 && writes => {
                self.fs.touch(id);
                self.fs.node_mut(id).data.clear();
            }
            _ => {}
        }
        self.fs.node_mut(id).open += 1;
        self.clients[b].fds[slot] = Some(Fd { node: id, flags: fl });
        Ok(slot as i64)
    }

    fn close(&mut self, b: usize, fd: u64) -> Result<i64, i64> {
        let f = self.fd(b, fd)?;
        self.clients[b].fds[fd as usize] = None;
        self.fs.node_mut(f.node).open -= 1;
        self.fs.collect(f.node);
        Ok(0)
    }

    fn pread(&self, b: usize, fd: u64, off: u64, len: u64, out: &mut [u8]) -> Result<i64, i64> {
        let f = self.fd(b, fd)?;
        if f.flags & O_ACCMODE == O_WRONLY {
            return Err(err::EBADF);
        }
        let n = self.fs.node(f.node);
        if n.kind == Kind::Dir {
            return Err(err::EISDIR);
        }
        let start = usize::try_from(off).unwrap_or(usize::MAX).min(n.data.len());
        let len = (len as usize).min(vfs::DATA_MAX).min(n.data.len() - start);
        out[..len].copy_from_slice(&n.data[start..start + len]);
        Ok(len as i64)
    }

    fn pwrite(&mut self, b: usize, fd: u64, off: u64, len: u64, data: &[u8]) -> Result<i64, i64> {
        let f = self.fd(b, fd)?;
        if f.flags & O_ACCMODE == O_RDONLY {
            return Err(err::EBADF);
        }
        let len = (len as usize).min(vfs::DATA_MAX);
        let cur = self.fs.node(f.node).data.len();
        let start = if f.flags & O_APPEND != 0 { cur } else { usize::try_from(off).map_err(|_| err::EFBIG)? };
        let end = start.checked_add(len).ok_or(err::EFBIG)?;
        if end > FILE_MAX {
            return Err(err::EFBIG);
        }
        if self.fs.persistent(f.node) && !self.room(end.saturating_sub(cur)) {
            return Err(err::ENOSPC);
        }
        self.fs.touch(f.node);
        let node = self.fs.node_mut(f.node);
        if node.data.len() < end {
            node.data.resize(end, 0); // a hole reads back as zeros
        }
        node.data[start..end].copy_from_slice(&data[..len]);
        Ok(len as i64)
    }

    fn truncate(&mut self, b: usize, fd: u64, len: u64) -> Result<i64, i64> {
        let f = self.fd(b, fd)?;
        if f.flags & O_ACCMODE == O_RDONLY {
            return Err(err::EBADF);
        }
        let len = usize::try_from(len).map_err(|_| err::EFBIG)?;
        if len > FILE_MAX {
            return Err(err::EFBIG);
        }
        if self.fs.persistent(f.node) && !self.room(len.saturating_sub(self.fs.node(f.node).data.len())) {
            return Err(err::ENOSPC);
        }
        self.fs.touch(f.node);
        self.fs.node_mut(f.node).data.resize(len, 0);
        Ok(0)
    }

    fn readdir(&self, b: usize, fd: u64, index: u64, frame: &mut [u8]) -> Result<i64, i64> {
        let f = self.fd(b, fd)?;
        let dir = self.fs.node(f.node);
        if dir.kind != Kind::Dir {
            return Err(err::ENOTDIR);
        }
        let Some(&child) = dir.children.get(index as usize) else {
            return Ok(0);
        };
        let st = self.fs.stat(child);
        let name = &self.fs.node(child).name;
        let e = DirEntry { ino: st.ino, kind: st.kind, name_len: name.len() as u64 };
        put(frame, e);
        let at = vfs::DATA_OFF + core::mem::size_of::<DirEntry>();
        frame[at..at + name.len()].copy_from_slice(name);
        Ok(1)
    }
}

/// Write a result struct at DATA_OFF; returns 0 (the reply value).
fn put<T: Copy>(frame: &mut [u8], v: T) -> i64 {
    // SAFETY: DATA_OFF + size_of::<T>() is far inside the frame; unaligned
    // write because the frame is plain bytes to us.
    unsafe { core::ptr::write_unaligned(frame.as_mut_ptr().add(vfs::DATA_OFF).cast::<T>(), v) };
    0
}

fn seed(fs: &mut Fs) {
    for d in [&b"/bin"[..], b"/home", b"/tmp", b"/etc"] {
        let _ = fs.create(d, Kind::Dir);
    }
    if let Ok(id) = fs.create(b"/etc/motd", Kind::File) {
        fs.node_mut(id).data.extend_from_slice(b"Willkommen auf Xernel.\n");
    }
}

/// Put `/data` on the block driver, if there is one.
fn mount_data(srv: &mut Server) {
    let dev = match blk::Device::open(NAMES, b"blk", BLK_TMP, BLK_EP, BLK_FRAME) {
        Ok(d) => d,
        Err(_) => {
            log("[vfs] kein Blockgeraet \"blk\" — /data fehlt\n");
            return;
        }
    };
    let (st, recs) = match Store::mount(dev) {
        Ok(m) => m,
        Err(_) => {
            log("[vfs] /data: Platte nicht lesbar — /data fehlt\n");
            return;
        }
    };
    let Ok(d) = srv.fs.create(b"/data", Kind::Dir) else {
        return;
    };
    srv.fs.data = Some(d);
    srv.store = Some(st);
    match recs {
        Some(r) => {
            srv.fs.load(&r);
            srv.fs.dirty = false;
            log("[vfs] /data von Platte: ");
            log_u64(r.len() as u64);
            log(" Eintraege, Generation ");
            log_u64(srv.store.as_ref().map_or(0, |s| s.generation));
            log("\n");
        }
        None => {
            let ok = srv.commit().is_ok();
            log(if ok { "[vfs] /data: leere Platte, frisch angelegt\n" } else { "[vfs] /data: Formatieren FEHLGESCHLAGEN\n" });
        }
    }
}

fn log_u64(mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let _ = io::write(io::STDOUT, &buf[i..]);
}

fn answer(word: i64, cap: u64) {
    let _ = ipc::reply(REPLY, &Msg::new(word as u64), cap);
}

/// A new client: mint its badge, give it a frame from our budget.
fn open_session(srv: &mut Server) -> Result<usize, i64> {
    let b = (vfs::FIRST_CLIENT_BADGE as usize..MAX_CLIENTS)
        .find(|&b| srv.clients[b].frame == 0)
        .ok_or(err::EMFILE)?;
    ipc::mint(SERVICE_EP, badge_slot(b), b as u64).map_err(|_| err::EIO)?;
    let va = shm::alloc(vfs::FRAME_PAGES, frame_slot(b)).map_err(|_| {
        let _ = ipc::cap_delete(badge_slot(b));
        err::ENOMEM
    })?;
    srv.clients[b].frame = va;
    Ok(b)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut srv = Server { fs: Fs::new(), clients: (0..MAX_CLIENTS).map(|_| Client::new()).collect(), store: None };
    seed(&mut srv.fs);
    mount_data(&mut srv);
    if ipc::endpoint_new(SERVICE_EP).is_err() || names::register(NAMES, b"vfs", SERVICE_EP).is_err() {
        log("[vfs] konnte mich nicht beim Namensdienst anmelden — Ende\n");
        process::exit(1);
    }
    log(if srv.store.is_some() {
        "[vfs] bereit als \"vfs\": Ramdisk mit /bin /home /tmp /etc, /data auf Platte\n"
    } else {
        "[vfs] bereit als \"vfs\": Ramdisk mit /bin /home /tmp /etc\n"
    });
    let mut m = Msg::new(0);
    loop {
        let _ = ipc::cap_delete(SCRATCH);
        let _ = ipc::cap_delete(REPLY);
        if ipc::recv_msg(SERVICE_EP, &mut m, SCRATCH, REPLY).is_err() {
            log("[vfs] Empfang fehlgeschlagen — Ende\n");
            process::exit(1);
        }
        let b = m.badge as usize;
        if b == 0 {
            // The published (unbadged) cap can only open sessions.
            match m.word {
                vfs::OP_SESSION => match open_session(&mut srv) {
                    Ok(b) => answer(b as i64, badge_slot(b)),
                    Err(e) => answer(-e, ipc::NO_CAP),
                },
                _ => answer(-err::EPERM, ipc::NO_CAP),
            }
            continue;
        }
        if b >= MAX_CLIENTS || srv.clients[b].frame == 0 {
            answer(-err::EPERM, ipc::NO_CAP);
            continue;
        }
        if m.word == vfs::OP_ATTACH_FRAME {
            answer(0, frame_slot(b));
            continue;
        }
        let res = srv.handle(b, m.word);
        answer(res, ipc::NO_CAP);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log("[vfs] interner Fehler (panic)\n");
    process::exit(134)
}
