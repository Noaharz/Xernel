//! Xernel build & run automation.
//!
//! Run via `cargo xtask <subcommand>` from the workspace root.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser, Debug)]
#[command(
    name = "xtask",
    about = "Xernel build & run automation",
    version,
    propagate_version = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Build the kernel for the given architecture.
    Build {
        #[arg(long, value_enum, default_value_t = Arch::X86_64)]
        arch: Arch,
        #[arg(long)]
        release: bool,
    },
    /// Build a bootable ISO image with the Limine bootloader.
    Iso {
        #[arg(long, value_enum, default_value_t = Arch::X86_64)]
        arch: Arch,
        #[arg(long)]
        release: bool,
        /// Use this external ELF as the `init.elf` boot module instead of
        /// building `userland/init`. Lets a separate userland (e.g. XOS) boot
        /// without touching the kernel tree.
        #[arg(long, value_name = "PATH")]
        init: Option<PathBuf>,
        /// Run this ELF as an application under the full system (name
        /// service, file server, crash service, budget): it is put on the ISO
        /// as `appN.elf`, started by init with `XERNEL_NAMES=6` and 4 KiB of
        /// Untyped in slot 7, and its exit status decides the boot test.
        /// May be given several times; apps run one after another.
        #[arg(long = "app", value_name = "PATH")]
        apps: Vec<PathBuf>,
    },
    /// Build the ISO and launch QEMU.
    Run {
        #[arg(long, value_enum, default_value_t = Arch::X86_64)]
        arch: Arch,
        #[arg(long)]
        release: bool,
        /// Wait for a GDB connection on :1234 before starting execution.
        #[arg(long)]
        gdb: bool,
        /// Enable KVM acceleration (host must support it).
        #[arg(long)]
        kvm: bool,
        /// Build with the `boot-test` feature, wire up isa-debug-exit, run
        /// headless, and turn the QEMU exit status into a pass/fail result.
        #[arg(long)]
        test: bool,
        /// Use this external ELF as the `init.elf` boot module instead of
        /// building `userland/init`.
        #[arg(long, value_name = "PATH")]
        init: Option<PathBuf>,
        /// Run this ELF as an application under the full system (name
        /// service, file server, crash service, budget): it is put on the ISO
        /// as `appN.elf`, started by init with `XERNEL_NAMES=6` and 4 KiB of
        /// Untyped in slot 7, and its exit status decides the boot test.
        /// May be given several times; apps run one after another.
        #[arg(long = "app", value_name = "PATH")]
        apps: Vec<PathBuf>,
    },
    /// Fetch the Limine bootloader binaries into `boot/limine/`.
    FetchLimine,
    /// Remove all build artifacts.
    Clean,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum Arch {
    X86_64,
    Aarch64,
    Riscv64,
}

impl Arch {
    fn triple(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-xernel",
            Self::Aarch64 => "aarch64-xernel",
            Self::Riscv64 => "riscv64-xernel",
        }
    }

    fn target_json(self, workspace: &Path) -> PathBuf {
        workspace.join("targets").join(format!("{}.json", self.triple()))
    }

    /// The target for user programs (Rust and xlibc): unlike the kernel's,
    /// it may use the FPU where the architecture's ABI expects it (AArch64).
    fn user_triple(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-xernel-user",
            Self::Aarch64 => "aarch64-xernel-user",
            Self::Riscv64 => "riscv64-xernel-user",
        }
    }

    /// clang flags matching [`Arch::user_triple`] for the C programs.
    fn clang_flags(self) -> &'static [&'static str] {
        match self {
            // No red zone, no SSE/x87 (soft-float), like x86_64-xernel-user.
            Self::X86_64 => &["--target=x86_64-unknown-none-elf", "-mgeneral-regs-only", "-mno-red-zone"],
            // Hardware FP (the AAPCS64 hard-float ABI), no outline atomics
            // (they would need a runtime helper library).
            Self::Aarch64 => &["--target=aarch64-unknown-none-elf", "-march=armv8-a", "-mno-outline-atomics"],
            Self::Riscv64 => &["--target=riscv64-unknown-none-elf"],
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let workspace = workspace_root()?;
    match cli.cmd {
        Cmd::Build { arch, release } => build_kernel(&workspace, arch, release, false).map(|_| ()),
        Cmd::Iso { arch, release, init, apps } => {
            build_iso(&workspace, arch, release, false, init.as_deref(), &apps).map(|_| ())
        }
        Cmd::Run { arch, release, gdb, kvm, test, init, apps } => {
            run_qemu(&workspace, arch, release, gdb, kvm, test, init.as_deref(), &apps)
        }
        Cmd::FetchLimine => fetch_limine(&workspace),
        Cmd::Clean => clean(&workspace),
    }
}

fn workspace_root() -> Result<PathBuf> {
    // `cargo xtask` runs the xtask binary with CWD = workspace root.
    let cwd = std::env::current_dir().context("read current dir")?;
    Ok(cwd)
}

fn build_kernel(workspace: &Path, arch: Arch, release: bool, test: bool) -> Result<PathBuf> {
    let target_json = arch.target_json(workspace);
    if !target_json.exists() {
        bail!(
            "target JSON for {:?} not found at {}",
            arch,
            target_json.display()
        );
    }
    let mut cmd = Command::new("cargo");
    cmd.current_dir(workspace)
        .arg("build")
        .arg("--package")
        .arg("kernel")
        .arg("--target")
        .arg(&target_json)
        .arg("-Z")
        .arg("json-target-spec")
        .arg("-Z")
        .arg("build-std=core,compiler_builtins,alloc")
        .arg("-Z")
        .arg("build-std-features=compiler-builtins-mem");
    if test {
        cmd.arg("--features").arg("boot-test");
    }
    if release {
        cmd.arg("--release");
    }
    let status = cmd.status().context("invoke cargo")?;
    if !status.success() {
        bail!("kernel build failed");
    }
    let profile = if release { "release" } else { "debug" };
    let elf = workspace
        .join("target")
        .join(arch.triple())
        .join(profile)
        .join("kernel");
    Ok(elf)
}

/// Build the Rust user programs (`init`) and `xlibc` into the user target. The
/// linker script (placing programs at a fixed base) is passed via RUSTFLAGS so
/// the crates need no build.rs and the path stays unambiguous. Both packages go
/// through ONE cargo invocation so they share a single build-std of `core`.
fn build_user(workspace: &Path, arch: Arch, release: bool) -> Result<PathBuf> {
    let target_json = workspace.join("targets").join(format!("{}.json", arch.user_triple()));
    if !target_json.exists() {
        bail!("user target JSON for {:?} not found at {}", arch, target_json.display());
    }
    let linker = workspace.join("userland").join("init").join("linker.ld");
    let mut cmd = Command::new("cargo");
    cmd.current_dir(workspace)
        .env("RUSTFLAGS", format!("-C link-arg=-T{}", linker.display()))
        .arg("build")
        .args(["--package", "init", "--package", "xlibc", "--package", "vfs", "--package", "names", "--package", "virtio", "--package", "netstack"])
        .arg("--target")
        .arg(&target_json)
        .arg("-Z")
        .arg("json-target-spec")
        .arg("-Z")
        .arg("build-std=core,compiler_builtins,alloc")
        .arg("-Z")
        .arg("build-std-features=compiler-builtins-mem");
    if release {
        cmd.arg("--release");
    }
    let status = cmd.status().context("invoke cargo (user space)")?;
    if !status.success() {
        bail!("user-space build failed");
    }
    let profile = if release { "release" } else { "debug" };
    Ok(workspace.join("target").join(arch.user_triple()).join(profile))
}

/// `rust-lld` ships with the toolchain (component `llvm-tools`/default). Find
/// it in the active sysroot so linking C needs no system-wide LLVM.
fn find_rust_lld() -> Result<PathBuf> {
    let out = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .context("invoke rustc --print sysroot")?;
    let sysroot = PathBuf::from(String::from_utf8(out.stdout)?.trim());
    for entry in fs_err::read_dir(sysroot.join("lib").join("rustlib"))? {
        let candidate = entry?.path().join("bin").join("rust-lld");
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!("rust-lld not found in {}", sysroot.display())
}

/// Compile a C program freestanding against xlibc's headers and link it with
/// `libxlibc.a` into a static Xernel ELF. The flags mirror the Rust user target
/// (`x86_64-xernel-user.json`): no red zone, no SSE/x87 (soft-float), static,
/// non-PIC, linked by the same linker script as `init`.
/// `src_dir` is relative to the workspace (e.g. `userland/libctest`); the
/// program is its `main.c`.
fn build_c_program(workspace: &Path, arch: Arch, user_dir: &Path, src_dir: &str, name: &str) -> Result<PathBuf> {
    let clang = which::which("clang")
        .context("clang not found in PATH — needed to build the C programs on xlibc")?;
    let src = workspace.join(src_dir).join("main.c");
    let include = workspace.join("libs").join("xlibc").join("include");
    let obj_dir = user_dir.join(name);
    fs_err::create_dir_all(&obj_dir)?;
    let obj = obj_dir.join("main.o");
    let status = Command::new(clang)
        .args(arch.clang_flags())
        .args([
            "-std=c11",
            "-ffreestanding",
            "-fno-builtin",
            "-nostdlib",
            "-fno-pic",
            "-fno-stack-protector",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
        ])
        .arg("-I")
        .arg(&include)
        .arg("-c")
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .status()
        .context("invoke clang")?;
    if !status.success() {
        bail!("compiling {} failed", src.display());
    }
    let elf = obj_dir.join(format!("{name}.elf"));
    let linker_script = workspace.join("userland").join("init").join("linker.ld");
    let status = Command::new(find_rust_lld()?)
        .args(["-flavor", "gnu", "-static", "-nostdlib", "--gc-sections", "-zmax-page-size=0x1000"])
        .arg("-T")
        .arg(&linker_script)
        .arg(&obj)
        .arg(user_dir.join("libxlibc.a"))
        .arg("-o")
        .arg(&elf)
        .status()
        .context("invoke rust-lld")?;
    if !status.success() {
        bail!("linking {name} against libxlibc.a failed");
    }
    Ok(elf)
}

/// Kernel command line of a test boot (see `build_iso`).
const TEST_CMDLINE: &str = "net_drop=7";
/// What the network server prints when that loss is active.
const TEST_NET_DROP_LINE: &str = "Fehlerinjektion: jedes 7. Datensegment geht verloren";

fn build_iso(
    workspace: &Path,
    arch: Arch,
    release: bool,
    test: bool,
    init_override: Option<&Path>,
    apps: &[PathBuf],
) -> Result<PathBuf> {
    let elf = build_kernel(workspace, arch, release, test)?;
    // Always build the user-space crates: xlibc is needed for the C program
    // even when an external init replaces `userland/init`.
    let user_dir = build_user(workspace, arch, release)?;
    // Either use the caller-supplied external init ELF, or the one just built.
    let init_elf = match init_override {
        Some(path) => {
            if !path.exists() {
                bail!("--init path does not exist: {}", path.display());
            }
            println!("xtask: using external init module: {}", path.display());
            path.to_path_buf()
        }
        None => user_dir.join("init"),
    };
    // The first C program: proves xlibc end to end. Booted as a second module;
    // init spawns it by image index and checks its exit status.
    let libctest_elf = build_c_program(workspace, arch, &user_dir, "userland/libctest", "libctest")?;
    // The crash-report service, itself a C program on xlibc (since 0.35).
    let crashd_elf = build_c_program(workspace, arch, &user_dir, "servers/crashd", "crashd")?;
    for app in apps {
        if !app.exists() {
            bail!("--app path does not exist: {}", app.display());
        }
    }
    let limine_dir = workspace.join("boot").join("limine");
    if !limine_dir.exists() {
        bail!(
            "Limine binaries missing — run `cargo xtask fetch-limine` first ({} not found)",
            limine_dir.display()
        );
    }
    // One staging tree and image per architecture, so builds never mix.
    let suffix = match arch {
        Arch::X86_64 => String::new(),
        other => format!("-{}", other.triple().trim_end_matches("-xernel")),
    };
    let iso_root = workspace.join("target").join(format!("iso_root{suffix}"));
    let _ = fs_err::remove_dir_all(&iso_root);
    fs_err::create_dir_all(iso_root.join("boot"))?;
    fs_err::copy(&elf, iso_root.join("boot").join("xernel.elf"))?;
    fs_err::copy(&init_elf, iso_root.join("boot").join("init.elf"))?;
    fs_err::copy(&libctest_elf, iso_root.join("boot").join("libctest.elf"))?;
    // The file server: its own image since 0.33 (servers/vfs).
    fs_err::copy(user_dir.join("vfs"), iso_root.join("boot").join("vfs.elf"))?;
    // The name service (since 0.34): how programs find each other.
    fs_err::copy(user_dir.join("names"), iso_root.join("boot").join("names.elf"))?;
    fs_err::copy(&crashd_elf, iso_root.join("boot").join("crashd.elf"))?;
    // The virtio-blk driver (since 0.41): its own process, serves "blk".
    fs_err::copy(user_dir.join("virtio"), iso_root.join("boot").join("virtio.elf"))?;
    // The network server (since 0.42): NIC + TCP/IP, serves sockets as "net".
    fs_err::copy(user_dir.join("netstack"), iso_root.join("boot").join("netstack.elf"))?;
    // Applications: appN.elf, found by init through IMAGE_FIND.
    let mut cfg = fs_err::read_to_string(workspace.join("boot").join("limine.cfg"))?;
    // Boot parameters for the test only (kernel command line, read by init
    // through SYSINFO_STR(2)): lose every 7th TCP data segment, so the
    // network test proves retransmission. A normal boot runs loss-free.
    if test {
        let kernel = "    KERNEL_PATH=boot:///boot/xernel.elf\n";
        if !cfg.contains(kernel) {
            bail!("limine.cfg: KERNEL_PATH line not found, cannot set the test command line");
        }
        cfg = cfg.replacen(kernel, &format!("{kernel}    CMDLINE={TEST_CMDLINE}\n"), 1);
    }
    for (i, app) in apps.iter().enumerate() {
        let name = format!("app{i}.elf");
        println!("xtask: app {} -> {name}", app.display());
        fs_err::copy(app, iso_root.join("boot").join(&name))?;
        cfg.push_str(&format!("    MODULE_PATH=boot:///boot/{name}\n"));
    }
    fs_err::write(iso_root.join("limine.cfg"), cfg)?;
    for f in ["limine-bios.sys", "limine-bios-cd.bin", "limine-uefi-cd.bin"] {
        let src = limine_dir.join(f);
        if src.exists() {
            fs_err::copy(&src, iso_root.join(f))?;
        }
    }
    // limine-uefi-cd.bin carries BOOTX64.EFI *and* BOOTAA64.EFI: the same
    // hybrid image boots on either architecture's UEFI.
    let iso_out = workspace.join("target").join(format!("xernel{suffix}.iso"));
    let xorriso = which::which("xorriso").context("xorriso not found in PATH")?;
    let status = Command::new(xorriso)
        .args([
            "-as",
            "mkisofs",
            "-b",
            "limine-bios-cd.bin",
            "-no-emul-boot",
            "-boot-load-size",
            "4",
            "-boot-info-table",
            "--efi-boot",
            "limine-uefi-cd.bin",
            "-efi-boot-part",
            "--efi-boot-image",
            "--protective-msdos-label",
        ])
        .arg(&iso_root)
        .arg("-o")
        .arg(&iso_out)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("invoke xorriso")?;
    if !status.success() {
        bail!("xorriso failed");
    }
    Ok(iso_out)
}

/// Upper bound for one `--test` run; override with `XERNEL_TEST_TIMEOUT`
/// (seconds).
fn test_timeout_secs() -> u64 {
    std::env::var("XERNEL_TEST_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(300)
}

/// Exit status QEMU reports when the kernel writes `ExitCode::Success` (0x10)
/// to the isa-debug-exit port: `(0x10 << 1) | 1`.
const QEMU_TEST_SUCCESS: i32 = 33;

fn run_qemu(
    workspace: &Path,
    arch: Arch,
    release: bool,
    gdb: bool,
    kvm: bool,
    test: bool,
    init_override: Option<&Path>,
    apps: &[PathBuf],
) -> Result<()> {
    let iso = build_iso(workspace, arch, release, test, init_override, apps)?;
    if !test {
        let data = data_disk(workspace, false)?;
        let status = qemu_command(workspace, arch, &iso, &data, gdb, kvm, false)?.status().context("invoke qemu")?;
        if !status.success() {
            bail!("qemu exited with {status}");
        }
        return Ok(());
    }
    // The boot test runs TWICE on the same data disk, freshly zeroed before
    // the first: what the first boot stored under /data must be there in the
    // second. libctest counts its starts in /data/boots.
    let data = data_disk(workspace, true)?;
    for boot in 1..=2u32 {
        eprintln!("xtask: boot-test, Start {boot} von 2 (dieselbe Daten-Platte)");
        let cmd = qemu_command(workspace, arch, &iso, &data, gdb, kvm, true)?;
        let (code, output) = run_captured(cmd)?;
        let success = match arch {
            Arch::X86_64 => QEMU_TEST_SUCCESS,
            _ => 0, // semihosting SYS_EXIT passes the code through as is
        };
        if code != Some(success) {
            bail!("boot-test FAILED (qemu exit code {code:?}, Start {boot})");
        }
        // The test must have run WITH packet loss, or it proves nothing
        // about retransmission (the parameter travels via the command line).
        if !output.contains(TEST_NET_DROP_LINE) {
            bail!("boot-test FAILED (Start {boot}: \"{TEST_NET_DROP_LINE}\" fehlt — Netz lief ohne Fehlerinjektion)");
        }
        let want = format!("Startzaehler /data/boots: {boot} ");
        if !output.contains(&want) {
            bail!("boot-test FAILED (Start {boot}: \"{}\" fehlt — /data hat den Neustart nicht ueberlebt)", want.trim_end());
        }
        eprintln!("xtask: Start {boot}: /data/boots = {boot} — wie erwartet");
        if boot == 1 {
            let g = simulate_torn_commit(&data)?;
            eprintln!(
                "xtask: abgebrochener Commit simuliert: Generation {} mit falscher Pruefsumme (Inhalt: boots = 99)",
                g + 1
            );
        }
    }
    eprintln!("xtask: boot-test PASSED");
    Ok(())
}

/// Run QEMU with stdout passed through AND captured, bounded by the test
/// timeout. Returns the exit code and everything the guest printed.
fn run_captured(mut cmd: Command) -> Result<(Option<i32>, String)> {
    use std::io::{Read, Write};
    cmd.stdout(Stdio::piped());
    let mut child = cmd.spawn().context("invoke qemu")?;
    let mut pipe = child.stdout.take().context("qemu stdout")?;
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        let mut out = std::io::stdout();
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = out.write_all(&buf[..n]);
            let _ = out.flush();
            all.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    // A hung guest must fail the test, not hang it: bounded wait.
    let limit = std::time::Duration::from_secs(test_timeout_secs());
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().context("wait for qemu")? {
            break st;
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("boot-test FAILED (timeout after {} s — guest hung)", limit.as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let output = reader.join().unwrap_or_default();
    Ok((status.code(), output))
}

fn qemu_command(workspace: &Path, arch: Arch, iso: &Path, data: &Path, gdb: bool, kvm: bool, test: bool) -> Result<Command> {
    let qemu = match arch {
        Arch::X86_64 => "qemu-system-x86_64",
        Arch::Aarch64 => "qemu-system-aarch64",
        Arch::Riscv64 => "qemu-system-riscv64",
    };
    let qemu = which::which(qemu).with_context(|| format!("{qemu} not in PATH"))?;
    let mut cmd = Command::new(qemu);
    // The data disk: a second virtio-blk device, served by the block driver
    // process (since 0.41). It comes after disk0, so it is the second
    // virtio-blk function on the bus.
    let data_drive = format!("file={},if=none,id=disk1,format=raw", data.display());
    // CPUs: 2 by default (since 0.48 all of them run processes);
    // `XERNEL_CPUS=<n>` for more (Xernel drives up to 8).
    let cpus = std::env::var("XERNEL_CPUS").unwrap_or_else(|_| "2".into());
    match arch {
        Arch::X86_64 => {
            let disk = ensure_disk(workspace)?;
            cmd.args(["-M", "q35", "-m", "512M", "-smp", &cpus, "-cdrom"])
                .arg(iso)
                .args(["-serial", "stdio", "-no-reboot"])
                // A virtio-blk disk for the user-space block driver to discover.
                .arg("-drive")
                .arg(format!(
                    "file={},if=none,id=disk0,format=raw",
                    disk.display()
                ))
                .args(["-device", "virtio-blk-pci,drive=disk0"])
                .arg("-drive")
                .arg(&data_drive)
                .args(["-device", "virtio-blk-pci,drive=disk1"])
                // A virtio-net NIC on QEMU's user-mode (SLIRP) network, for the
                // user-space network driver. SLIRP answers ARP/ICMP/DHCP for the
                // gateway offline; `guestfwd` runs `cat` as a TCP echo server at
                // 10.0.2.100:9, so the driver can do a real, offline TCP exchange.
                .args(["-netdev", "user,id=net0,guestfwd=tcp:10.0.2.100:9-cmd:cat"])
                .args(["-device", "virtio-net-pci,netdev=net0"]);
            if test {
                cmd.args([
                    "-device",
                    "isa-debug-exit,iobase=0xf4,iosize=0x04",
                    "-display",
                    "none",
                ]);
            } else {
                cmd.args(["-no-shutdown", "-d", "int,guest_errors", "-D", "qemu.log"]);
            }
            if kvm {
                cmd.args(["-accel", "kvm", "-cpu", "host"]);
            }
        }
        Arch::Aarch64 => {
            // QEMU `virt` with GICv3, booted through UEFI (edk2) and Limine's
            // BOOTAA64.EFI from the ISO. The test exit goes through Arm
            // semihosting (SYS_EXIT), which QEMU turns into its exit status.
            // `highmem=off` keeps the PCIe ECAM in the low 1 GiB the kernel
            // maps as device memory. Disk and NIC as on x86 (virtio-pci).
            let firmware = find_aarch64_firmware()?;
            let disk = ensure_disk(workspace)?;
            cmd.args(["-M", "virt,gic-version=3,highmem=off", "-cpu", "cortex-a72", "-m", "512M", "-smp", &cpus])
                .arg("-bios")
                .arg(&firmware)
                .args(["-device", "virtio-scsi-pci,id=scsi0"])
                .arg("-drive")
                .arg(format!("file={},if=none,id=cd0,format=raw,media=cdrom,readonly=on", iso.display()))
                .args(["-device", "scsi-cd,drive=cd0,bus=scsi0.0"])
                .arg("-drive")
                .arg(format!("file={},if=none,id=disk0,format=raw", disk.display()))
                .args(["-device", "virtio-blk-pci,drive=disk0"])
                .arg("-drive")
                .arg(&data_drive)
                .args(["-device", "virtio-blk-pci,drive=disk1"])
                .args(["-netdev", "user,id=net0,guestfwd=tcp:10.0.2.100:9-cmd:cat"])
                .args(["-device", "virtio-net-pci,netdev=net0"])
                .args(["-serial", "stdio", "-no-reboot", "-display", "none"])
                .args(["-semihosting-config", "enable=on,target=native"]);
            if !test {
                cmd.args(["-d", "int,guest_errors", "-D", "qemu.log"]);
            }
            if kvm {
                cmd.args(["-accel", "hvf", "-cpu", "host"]);
            }
        }
        Arch::Riscv64 => {
            bail!("QEMU launch for {:?} not yet implemented", arch);
        }
    }
    if gdb {
        cmd.args(["-s", "-S"]);
    }
    Ok(cmd)
}

/// Simulate a commit that crashed before it was complete: into the region
/// that does NOT hold the newest snapshot, write a header one generation
/// newer whose checksum does not match, over a payload that parses fine and
/// says `/data/boots` = 99. A file server that trusted it would count 100.
/// Format: `servers/vfs/src/store.rs`. Returns the newest valid generation.
fn simulate_torn_commit(path: &Path) -> Result<u64> {
    const SECTOR: usize = 512;
    let mut disk = fs_err::read(path)?;
    let region = disk.len() / SECTOR / 2 * SECTOR;
    let header = |r: usize| -> Option<u64> {
        let h = &disk[r * region..r * region + 32];
        (&h[..8] == b"XERNFS02").then(|| u64::from_le_bytes(h[8..16].try_into().unwrap()))
    };
    let (active, gen) = match (header(0), header(1)) {
        (Some(a), Some(b)) if b > a => (1, b),
        (Some(a), _) => (0, a),
        (None, Some(b)) => (1, b),
        (None, None) => bail!("Daten-Platte ohne Schnappschuss nach Start 1"),
    };
    let mut payload = vec![1u8]; // a file
    payload.extend_from_slice(&5u16.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes()); // parent: /data
    payload.extend_from_slice(&3u32.to_le_bytes());
    payload.extend_from_slice(b"boots99\n");
    let base = (1 - active) * region;
    disk[base..base + 8].copy_from_slice(b"XERNFS02");
    disk[base + 8..base + 16].copy_from_slice(&(gen + 1).to_le_bytes());
    disk[base + 16..base + 24].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    disk[base + 24..base + 32].copy_from_slice(&0xdead_beefu64.to_le_bytes());
    disk[base + SECTOR..base + SECTOR + payload.len()].copy_from_slice(&payload);
    fs_err::write(path, &disk)?;
    Ok(gen)
}

/// The data disk (4 MiB, zeroed when created). `fresh`: recreate it, so a
/// test starts from an empty disk.
fn data_disk(workspace: &Path, fresh: bool) -> Result<PathBuf> {
    let path = workspace.join("target").join("data.img");
    if fresh || !path.exists() {
        fs_err::create_dir_all(path.parent().unwrap())?;
        fs_err::write(&path, vec![0u8; 4 * 1024 * 1024])?;
    }
    Ok(path)
}

/// UEFI firmware for QEMU `virt`: `XERNEL_AARCH64_FW` if set, else the edk2
/// build QEMU ships (Homebrew, then common Linux paths).
fn find_aarch64_firmware() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("XERNEL_AARCH64_FW") {
        return Ok(PathBuf::from(p));
    }
    let candidates = [
        "/opt/homebrew/share/qemu/edk2-aarch64-code.fd",
        "/usr/local/share/qemu/edk2-aarch64-code.fd",
        "/usr/share/qemu/edk2-aarch64-code.fd",
        "/usr/share/AAVMF/AAVMF_CODE.fd",
        "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Ok(PathBuf::from(c));
        }
    }
    // Next to the qemu binary: <prefix>/bin/qemu-system-aarch64 -> <prefix>/share/qemu.
    if let Ok(q) = which::which("qemu-system-aarch64") {
        if let Some(prefix) = q.parent().and_then(Path::parent) {
            let p = prefix.join("share").join("qemu").join("edk2-aarch64-code.fd");
            if p.exists() {
                return Ok(p);
            }
        }
    }
    bail!("no AArch64 UEFI firmware found — set XERNEL_AARCH64_FW to an edk2 .fd")
}

/// Ensure a small raw disk image exists for the virtio-blk device, with a
/// recognisable magic string in sector 0 (so block reads can be verified).
fn ensure_disk(workspace: &Path) -> Result<PathBuf> {
    let path = workspace.join("target").join("disk.img");
    if !path.exists() {
        let mut data = vec![0u8; 1024 * 1024]; // 1 MiB
        let magic = b"XERNEL-DISK: hello from virtio-blk sector 0!";
        data[..magic.len()].copy_from_slice(magic);
        fs_err::create_dir_all(path.parent().unwrap())?;
        fs_err::write(&path, &data)?;
    }
    Ok(path)
}

fn fetch_limine(workspace: &Path) -> Result<()> {
    let target = workspace.join("boot").join("limine");
    if target.exists() {
        eprintln!("limine already present at {} — skipping", target.display());
        return Ok(());
    }
    let git = which::which("git").context("git not in PATH")?;
    let status = Command::new(git)
        .args([
            "clone",
            "https://github.com/limine-bootloader/limine.git",
            "--branch=v7.x-binary",
            "--depth=1",
        ])
        .arg(&target)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("invoke git clone")?;
    if !status.success() {
        bail!("git clone failed");
    }
    Ok(())
}

fn clean(workspace: &Path) -> Result<()> {
    let target = workspace.join("target");
    if target.exists() {
        fs_err::remove_dir_all(&target).context("remove target/")?;
    }
    Ok(())
}
