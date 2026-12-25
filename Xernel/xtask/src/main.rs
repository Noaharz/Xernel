//! Xernel build & run automation.
//!
//! Run via `cargo xtask <subcommand>` from the workspace root.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

mod module;
use module::{Config, ModArgs, Pos};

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
        #[command(flatten)]
        modules: ModArgs,
    },
    /// Show the modules, the positions each supports, the templates and
    /// what the module configuration resolves to.
    Module {
        #[command(flatten)]
        modules: ModArgs,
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
        #[command(flatten)]
        modules: ModArgs,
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
        #[command(flatten)]
        modules: ModArgs,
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
        Cmd::Build { arch, release, modules } => {
            let cfg = configure(&workspace, &modules)?;
            build_kernel(&workspace, arch, release, false, &cfg).map(|_| ())
        }
        Cmd::Module { modules } => module::show(&workspace, &modules),
        Cmd::Iso { arch, release, init, apps, modules } => {
            let cfg = configure(&workspace, &modules)?;
            build_iso(&workspace, arch, release, false, init.as_deref(), &apps, &cfg).map(|_| ())
        }
        Cmd::Run { arch, release, gdb, kvm, test, init, apps, modules } => {
            let cfg = configure(&workspace, &modules)?;
            run_qemu(&workspace, arch, release, gdb, kvm, test, init.as_deref(), &apps, &cfg)
        }
        Cmd::FetchLimine => fetch_limine(&workspace),
        Cmd::Clean => clean(&workspace),
    }
}

/// Resolve the module configuration and say what it is.
fn configure(workspace: &Path, args: &ModArgs) -> Result<Config> {
    let cfg = module::load(workspace, args)?;
    println!("xtask: Module ({}): {}", cfg.origin, cfg.summary());
    let k = cfg.in_kernel();
    println!("xtask: im Kern: {}", if k.is_empty() { "nichts (reiner Mikrokernel)".to_string() } else { k.join(", ") });
    Ok(cfg)
}

fn workspace_root() -> Result<PathBuf> {
    // `cargo xtask` runs the xtask binary with CWD = workspace root.
    let cwd = std::env::current_dir().context("read current dir")?;
    Ok(cwd)
}

fn build_kernel(workspace: &Path, arch: Arch, release: bool, test: bool, cfg: &Config) -> Result<PathBuf> {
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
    // Modules in position `kern` are cargo features of the kernel.
    let mut features = cfg.kernel_features();
    if test {
        features.push("boot-test".into());
    }
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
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
        .args(["--package", "init", "--package", "xlibc", "--package", "vfs", "--package", "names", "--package", "virtio", "--package", "netstack", "--package", "gpu", "--package", "snd"])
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

/// The Go port (since 0.55): Go with `ports/go/<GO_VERSION>-xernel.patch`
/// (`GOOS=xernel`), built once into `target/go`.
const GO_VERSION: &str = "go1.27.3";
/// What `userland/gotest` prints when every check passed.
const GO_MARKER: &str = "Pruefungen bestanden";

/// FNV-1a: a fingerprint of the patch, so `target/go` is rebuilt when it
/// changes.
fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd.status().with_context(|| format!("invoke {what}"))?;
    if !status.success() {
        bail!("{what} failed ({status})");
    }
    Ok(())
}

/// The Go toolchain for `GOOS=xernel`: a copy of the Go sources (the host
/// `go`'s GOROOT, or `XERNEL_GOROOT_SRC`; it must be exactly [`GO_VERSION`],
/// the patch is made against it), patched and built with `make.bash`.
/// Returns its `go` binary.
fn go_toolchain(workspace: &Path) -> Result<PathBuf> {
    let patch_path = workspace.join("ports").join("go").join(format!("{GO_VERSION}-xernel.patch"));
    let patch = fs_err::read(&patch_path)?;
    let stamp_want = format!("{GO_VERSION} {:016x}\n", fnv1a(&patch));
    let root = workspace.join("target").join("go");
    let stamp = root.join(".xernel-stamp");
    let go_bin = root.join("bin").join("go");
    if go_bin.exists() && std::fs::read_to_string(&stamp).ok().as_deref() == Some(stamp_want.as_str()) {
        return Ok(go_bin);
    }
    let src = match std::env::var_os("XERNEL_GOROOT_SRC") {
        Some(p) => PathBuf::from(p),
        None => {
            let go = which::which("go").context(
                "go not found in PATH — the Go port needs Go 1.27.3 to start from (or XERNEL_GOROOT_SRC; --modul go=aus leaves Go out)",
            )?;
            let out = Command::new(go).args(["env", "GOROOT"]).output().context("go env GOROOT")?;
            PathBuf::from(String::from_utf8(out.stdout)?.trim())
        }
    };
    let version = fs_err::read_to_string(src.join("VERSION"))?;
    if version.lines().next() != Some(GO_VERSION) {
        bail!(
            "Go-Port: {} ist {}, der Patch passt nur auf {GO_VERSION} (XERNEL_GOROOT_SRC=<{GO_VERSION}-Baum> setzen)",
            src.display(),
            version.lines().next().unwrap_or("?")
        );
    }
    println!("xtask: Go-Port: baue die Werkzeugkette ({GO_VERSION} + Xernel-Patch) nach target/go — einmalig");
    let _ = fs_err::remove_dir_all(&root);
    run(Command::new("cp").arg("-R").arg(&src).arg(&root), "cp (Go-Quellen)")?;
    run(Command::new("chmod").args(["-R", "u+w"]).arg(&root), "chmod")?;
    let _ = fs_err::remove_dir_all(root.join("bin"));
    let _ = fs_err::remove_dir_all(root.join("pkg").join("tool"));
    run(Command::new("patch").args(["-p1", "-s", "--forward", "-i"]).arg(&patch_path).current_dir(&root), "patch (Go-Port)")?;
    run(
        Command::new("bash")
            .arg("make.bash")
            .current_dir(root.join("src"))
            .env("GOROOT_BOOTSTRAP", &src)
            .env("GOTOOLCHAIN", "local")
            .env_remove("GOROOT")
            .env_remove("GOOS")
            .env_remove("GOARCH")
            .env_remove("GOFLAGS"),
        "make.bash (Go-Port)",
    )?;
    fs_err::write(&stamp, stamp_want)?;
    Ok(go_bin)
}

/// Build the Go program in `userland/<dir>` for `arch` with the Go port.
fn build_go_program(workspace: &Path, arch: Arch, dir: &str) -> Result<PathBuf> {
    let goarch = match arch {
        Arch::X86_64 => "amd64",
        Arch::Aarch64 => "arm64",
        Arch::Riscv64 => bail!("Go-Port: kein riscv64 (--modul go=aus laesst Go weg)"),
    };
    let go = go_toolchain(workspace)?;
    let out = workspace.join("target").join(format!("{dir}-{goarch}.elf"));
    run(
        Command::new(go)
            .args(["build", "-trimpath", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(workspace.join("userland").join(dir))
            .env("GOOS", "xernel")
            .env("GOARCH", goarch)
            .env("CGO_ENABLED", "0")
            .env("GOTOOLCHAIN", "local")
            .env("GOCACHE", workspace.join("target").join("go-cache"))
            .env_remove("GOROOT")
            .env_remove("GOFLAGS"),
        "go build (userland/gotest)",
    )?;
    Ok(out)
}

/// Kernel command line of a test boot (see `build_iso`).
/// `selbsttest` (0.57.3): init runs its self-tests only then; a normal boot
/// starts just the services and the apps.
const TEST_CMDLINE: &str = "net_drop=7 selbsttest";
/// What the network server prints when that loss is active.
const TEST_NET_DROP_LINE: &str = "Fehlerinjektion: jedes 7. Datensegment geht verloren";

fn build_iso(
    workspace: &Path,
    arch: Arch,
    release: bool,
    test: bool,
    init_override: Option<&Path>,
    apps: &[PathBuf],
    cfg: &Config,
) -> Result<PathBuf> {
    let elf = build_kernel(workspace, arch, release, test, cfg)?;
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
    // The Go test (since 0.55) runs first among the apps — in a test boot
    // only (0.57.3): a normal boot runs just the apps it was given.
    let mut apps = apps.to_vec();
    if test && cfg.pos("go") == Pos::Prozess {
        apps.insert(0, build_go_program(workspace, arch, "gotest")?);
    } else if test {
        println!("xtask: Modul go = aus — kein Go-Test");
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
    // The name service (since 0.34): how programs find each other. In
    // position `kern` (0.56) the kernel brings it along instead.
    if cfg.pos("names") == Pos::Prozess {
        fs_err::copy(user_dir.join("names"), iso_root.join("boot").join("names.elf"))?;
    }
    fs_err::copy(&crashd_elf, iso_root.join("boot").join("crashd.elf"))?;
    // The virtio-blk driver (since 0.41): its own process, serves "blk".
    fs_err::copy(user_dir.join("virtio"), iso_root.join("boot").join("virtio.elf"))?;
    // The network server (since 0.42): NIC + TCP/IP, serves sockets as "net".
    fs_err::copy(user_dir.join("netstack"), iso_root.join("boot").join("netstack.elf"))?;
    // The display driver (since 0.51): virtio-gpu, serves the screen as "gpu".
    if cfg.pos("gpu") == Pos::Prozess {
        fs_err::copy(user_dir.join("gpu"), iso_root.join("boot").join("gpu.elf"))?;
    }
    // The sound driver (since 0.52): virtio-sound, serves audio as "snd".
    if cfg.pos("snd") == Pos::Prozess {
        fs_err::copy(user_dir.join("snd"), iso_root.join("boot").join("snd.elf"))?;
    }
    // Applications: appN.elf, found by init through IMAGE_FIND.
    let mut cfg = fs_err::read_to_string(workspace.join("boot").join("limine.cfg"))?;
    // Images the module configuration left out (or built into the kernel)
    // are not on the ISO: the boot loader must not ask for them.
    cfg = cfg
        .lines()
        .filter(|l| {
            l.trim().strip_prefix("MODULE_PATH=boot:///").is_none_or(|f| iso_root.join(f).exists())
        })
        .map(|l| format!("{l}\n"))
        .collect();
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
    cfg: &Config,
) -> Result<()> {
    let iso = build_iso(workspace, arch, release, test, init_override, apps, cfg)?;
    if !test {
        let data = data_disk(workspace, false)?;
        let status = qemu_command(workspace, arch, &iso, &data, gdb, kvm, false, None)?.status().context("invoke qemu")?;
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
        let wav = workspace.join("target").join(format!("audio-{}-{boot}.wav", arch.triple()));
        let cmd = qemu_command(workspace, arch, &iso, &data, gdb, kvm, true, Some(&wav))?;
        let shot = workspace.join("target").join(format!("screen-{}-{boot}.ppm", arch.triple()));
        let _ = fs_err::remove_file(&shot);
        let (code, output, shot_result) = run_captured(cmd, &qmp_socket(workspace, arch), &shot)?;
        let success = match arch {
            Arch::X86_64 => QEMU_TEST_SUCCESS,
            _ => 0, // PSCI SYSTEM_OFF: QEMU ends normally
        };
        if code != Some(success) {
            bail!("boot-test FAILED (qemu exit code {code:?}, Start {boot})");
        }
        // The kernel's own verdict (on Arm the only one: PSCI has no status).
        if !output.lines().any(|l| l.trim_end() == "[xernel] boot-test: ok") {
            bail!("boot-test FAILED (Start {boot}: \"[xernel] boot-test: ok\" fehlt)");
        }
        // The test must have run WITH packet loss, or it proves nothing
        // about retransmission (the parameter travels via the command line).
        if !output.contains(TEST_NET_DROP_LINE) {
            bail!("boot-test FAILED (Start {boot}: \"{TEST_NET_DROP_LINE}\" fehlt — Netz lief ohne Fehlerinjektion)");
        }
        // The system that ran is the one configured (0.56).
        check_modules(&output, cfg).with_context(|| format!("boot-test FAILED (Start {boot}: Module)"))?;
        // The display driver drew the test picture and the screen shows it:
        // QEMU's own screenshot of the virtio-gpu output, pixel by pixel.
        if cfg.pos("gpu") == Pos::Prozess {
            if !output.contains(GPU_MARKER) {
                bail!("boot-test FAILED (Start {boot}: \"{GPU_MARKER}\" fehlt — kein Testbild auf virtio-gpu)");
            }
            shot_result.and_then(|()| check_screen(&shot)).with_context(|| format!("boot-test FAILED (Start {boot}: Bildschirm)"))?;
            eprintln!("xtask: Start {boot}: Bildschirm-Aufnahme von virtio-gpu zeigt das Testbild ({})", shot.display());
        }
        // The sound driver played the test tone: QEMU recorded it, and the
        // recording must hold it — frequency, level, length per channel.
        if cfg.pos("snd") == Pos::Prozess {
            if !output.contains(SND_MARKER) {
                bail!("boot-test FAILED (Start {boot}: \"{SND_MARKER}\" fehlt — kein Testton auf virtio-sound)");
            }
            let tone = check_audio(&wav).with_context(|| format!("boot-test FAILED (Start {boot}: Ton)"))?;
            eprintln!("xtask: Start {boot}: Aufnahme von virtio-sound: {tone}");
        }
        // Go programs run (since 0.55): the Go test passed every check.
        if cfg.pos("go") == Pos::Prozess && !output.lines().any(|l| l.contains("[gotest]") && l.trim_end().ends_with(GO_MARKER)) {
            bail!("boot-test FAILED (Start {boot}: \"[gotest] … {GO_MARKER}\" fehlt — das Go-Programm lief nicht durch)");
        }
        let want = format!("Startzaehler /data/boots: {boot} ");
        if !output.contains(&want) {
            bail!("boot-test FAILED (Start {boot}: \"{}\" fehlt — /data hat den Neustart nicht ueberlebt)", want.trim_end());
        }
        eprintln!("xtask: Start {boot}: /data/boots = {boot} — wie erwartet");
        if boot == 2 {
            let want = format!(
                "Bestand /data: {BALLAST_FILES} Ballast-Dateien, {} Bytes, {BALLAST_FILES} unversehrt",
                BALLAST_FILES * BALLAST_BYTES
            );
            if !output.contains(&want) {
                bail!("boot-test FAILED (Start 2: \"{want}\" fehlt — Start mit gefuelltem /data)");
            }
            eprintln!("xtask: Start 2: {want}");
        }
        if boot == 1 {
            let n = add_ballast(&data)?;
            eprintln!(
                "xtask: /data gefuellt: {BALLAST_FILES} Dateien, Schnappschuss jetzt {} KiB",
                n / 1024
            );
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

/// The boot must show the configured system (since 0.56): the kernel and
/// init both report exactly the configured kernel modules, every module in
/// the kernel was started there, every driver left out was skipped — and
/// the name service answered the measured calls.
fn check_modules(output: &str, cfg: &Config) -> Result<()> {
    let k = cfg.in_kernel();
    let list = if k.is_empty() { "keine".to_string() } else { k.join(",") };
    for want in [format!("[xernel] Kern-Module: {list}"), format!("   Kern-Module: {list}")] {
        if !output.lines().any(|l| l.trim_end() == want) {
            bail!("\"{want}\" fehlt — der Kern hat nicht die konfigurierten Module");
        }
    }
    for name in &k {
        let want = format!("[kmod] {name} laeuft im Kern");
        if !output.contains(&want) {
            bail!("\"{want}\" fehlt — Modul {name} wurde nicht im Kern gestartet");
        }
    }
    for (name, label) in [("gpu", "Grafiktreiber (gpu.elf)"), ("snd", "Tontreiber (snd.elf)")] {
        let skipped = format!("{label}: kein Image (Modul aus)");
        if (cfg.pos(name) == Pos::Aus) != output.contains(&skipped) {
            bail!("{name}: konfiguriert {}, aber der Start meldet es anders", cfg.pos(name).name());
        }
    }
    let Some(bench) = output.lines().find(|l| l.contains("Namensdienst-Messung:")) else {
        bail!("\"Namensdienst-Messung\" fehlt");
    };
    if bench.contains("FEHLER") {
        bail!("{}", bench.trim());
    }
    eprintln!("xtask: {} (im Kern: {list})", bench.trim());
    Ok(())
}

/// Run QEMU with stdout passed through AND captured, bounded by the test
/// timeout. Returns the exit code and everything the guest printed.
/// What init prints once the test tone has been played.
const SND_MARKER: &str = "[snd-test] Ton gespielt";

/// Check the recording of the test tone (`snd_demo` in init): 0.5 s, left
/// 440 Hz, right 880 Hz, half amplitude — sample by sample against the
/// computed sine, so nothing may be lost, repeated or shifted. Returns a
/// summary.
fn check_audio(path: &Path) -> Result<String> {
    let d = fs_err::read(path)?;
    if d.len() < 12 || &d[..4] != b"RIFF" || &d[8..12] != b"WAVE" {
        bail!("{}: keine WAV-Datei", path.display());
    }
    let (mut channels, mut rate, mut bits, mut data) = (0usize, 0usize, 0u16, None);
    let mut at = 12;
    while at + 8 <= d.len() {
        let id = &d[at..at + 4];
        let len = u32::from_le_bytes(d[at + 4..at + 8].try_into()?) as usize;
        let body = at + 8;
        if id == b"fmt " && body + 16 <= d.len() {
            channels = usize::from(u16::from_le_bytes(d[body + 2..body + 4].try_into()?));
            rate = u32::from_le_bytes(d[body + 4..body + 8].try_into()?) as usize;
            bits = u16::from_le_bytes(d[body + 14..body + 16].try_into()?);
        } else if id == b"data" {
            // QEMU may end without fixing the size field: take what is there.
            let end = if len == 0 || body + len > d.len() { d.len() } else { body + len };
            data = Some(&d[body..end]);
            break;
        }
        at = body + len + (len & 1);
    }
    let data = data.context("WAV ohne data-Block")?;
    if channels != 2 || bits != 16 || rate == 0 {
        bail!("WAV-Format {channels} Kanaele, {bits} Bit, {rate} Hz — erwartet 2 Kanaele, 16 Bit");
    }
    let frames = data.len() / 4;
    let sample = |f: usize, c: usize| i32::from(i16::from_le_bytes([data[4 * f + 2 * c], data[4 * f + 2 * c + 1]]));
    let mut report = Vec::new();
    for (c, hz, name) in [(0usize, 440.0f64, "links"), (1, 880.0, "rechts")] {
        // The tone starts with sin(0) = 0: the sample before the first
        // non-zero one. From there every sample must be what init computed —
        // a lost, repeated or shifted period, a gap or a swapped channel
        // breaks the comparison at once.
        let first = (0..frames).find(|&f| sample(f, c) != 0).context(format!("Kanal {name}: kein Ton in der Aufnahme"))?;
        let start = first.saturating_sub(1);
        let want_len = rate / 2;
        // QEMU may stop before the end of the tone is written out.
        let n = want_len.min(frames - start);
        if n < rate * 45 / 100 {
            bail!("Kanal {name}: nur {n} Samples Ton aufgenommen, erwartet {want_len}");
        }
        let mut worst = 0i32;
        for i in 0..n {
            let want = ((2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() * 16384.0) as i32;
            let got = sample(start + i, c);
            if (got - want).abs() > 8 {
                bail!("Kanal {name}: Sample {i} des Tons ist {got}, erwartet {want} ({hz} Hz) — Ton nicht lueckenlos");
            }
            worst = worst.max((got - want).abs());
        }
        // After the tone: silence (nothing played twice).
        if let Some(f) = (start + want_len..frames).find(|&f| sample(f, c) != 0) {
            bail!("Kanal {name}: nach dem Ton noch Signal bei Sample {}", f - start);
        }
        report.push(format!("{name} {hz} Hz, {n}/{want_len} Samples exakt (Abweichung <= {worst})"));
    }
    Ok(format!("{} ({rate} Hz)", report.join("; ")))
}

/// What init prints once the test picture is on the virtio-gpu screen.
const GPU_MARKER: &str = "[gpu-test] Testbild steht";

fn qmp_socket(workspace: &Path, arch: Arch) -> PathBuf {
    workspace.join("target").join(format!("qmp-{}.sock", arch.triple()))
}

/// Run QEMU, echo and collect its serial output. When the guest prints
/// [`GPU_MARKER`], take a screenshot of the virtio-gpu output (`gpu0`) over
/// QMP into `shot`, while the guest goes on. Returns exit code, output and
/// whether the screenshot was taken.
fn run_captured(mut cmd: Command, qmp: &Path, shot: &Path) -> Result<(Option<i32>, String, Result<()>)> {
    use std::io::{Read, Write};
    cmd.stdout(Stdio::piped());
    let mut child = cmd.spawn().context("invoke qemu")?;
    let mut pipe = child.stdout.take().context("qemu stdout")?;
    let (qmp, shot) = (qmp.to_path_buf(), shot.to_path_buf());
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        let mut out = std::io::stdout();
        let mut shot_result: Result<()> = Err(anyhow::anyhow!("keine Bildschirm-Aufnahme (Markierung nie gesehen)"));
        let mut shot_taken = false;
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = out.write_all(&buf[..n]);
            let _ = out.flush();
            all.extend_from_slice(&buf[..n]);
            if !shot_taken && all.windows(GPU_MARKER.len()).any(|w| w == GPU_MARKER.as_bytes()) {
                shot_taken = true;
                shot_result = qmp_screendump(&qmp, &shot);
            }
        }
        (String::from_utf8_lossy(&all).into_owned(), shot_result)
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
    let (output, shot_result) = reader.join().unwrap_or_else(|_| (String::new(), Err(anyhow::anyhow!("Leser abgestuerzt"))));
    Ok((status.code(), output, shot_result))
}

/// `screendump` of the display `gpu0` over QEMU's QMP socket.
fn qmp_screendump(sock: &Path, out: &Path) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let s = UnixStream::connect(sock).with_context(|| format!("QMP {}", sock.display()))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(20)))?;
    let mut w = s.try_clone()?;
    let mut r = BufReader::new(s);
    // Read lines until the answer to the last command (events are skipped).
    let answer = |r: &mut BufReader<UnixStream>| -> Result<String> {
        loop {
            let mut line = String::new();
            if r.read_line(&mut line)? == 0 {
                bail!("QMP: Verbindung zu");
            }
            if line.contains("\"return\"") || line.contains("\"error\"") || line.contains("\"QMP\"") {
                return Ok(line);
            }
        }
    };
    answer(&mut r)?; // greeting
    writeln!(w, r#"{{"execute":"qmp_capabilities"}}"#)?;
    answer(&mut r)?;
    let file = out.to_str().context("Pfad")?.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(w, r#"{{"execute":"screendump","arguments":{{"filename":"{file}","device":"gpu0"}}}}"#)?;
    let line = answer(&mut r)?;
    if !line.contains("\"return\"") {
        bail!("QMP screendump: {}", line.trim());
    }
    Ok(())
}

/// The test picture init draws (`gpu_check`): four quadrants red, green,
/// blue, white; a yellow 64x64 square in the middle, flushed on its own;
/// a magenta 16x16 corner at the top left that was drawn but NOT flushed —
/// the screen must still show red there.
fn check_screen(path: &Path) -> Result<()> {
    let data = fs_err::read(path)?;
    // P6 header: "P6\n<w> <h>\n255\n", then RGB triples.
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 && i < data.len() {
        while i < data.len() && data[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < data.len() && !data[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(String::from_utf8_lossy(&data[start..i]).into_owned());
    }
    if fields.len() < 4 || fields[0] != "P6" || fields[3] != "255" {
        bail!("{}: kein P6-Bild", path.display());
    }
    let (w, h): (usize, usize) = (fields[1].parse()?, fields[2].parse()?);
    let pix = &data[i + 1..];
    if pix.len() < w * h * 3 {
        bail!("{}: Bild zu kurz", path.display());
    }
    let at = |x: usize, y: usize| -> [u8; 3] {
        let o = (y * w + x) * 3;
        [pix[o], pix[o + 1], pix[o + 2]]
    };
    let want = [
        ("oben links (rot)", w / 4, h / 4, [255, 0, 0]),
        ("oben rechts (gruen)", 3 * w / 4, h / 4, [0, 255, 0]),
        ("unten links (blau)", w / 4, 3 * h / 4, [0, 0, 255]),
        ("unten rechts (weiss)", 3 * w / 4, 3 * h / 4, [255, 255, 255]),
        ("Mitte (gelb, eigener Flush)", w / 2, h / 2, [255, 255, 0]),
        ("Ecke (nicht geflusht, muss rot bleiben)", 4, 4, [255, 0, 0]),
    ];
    for (what, x, y, rgb) in want {
        let got = at(x, y);
        if got != rgb {
            bail!("Pixel {what} bei ({x},{y}) ist {got:?}, erwartet {rgb:?}");
        }
    }
    Ok(())
}

/// `audio`: in the test, the WAV file QEMU records the sound output into.
#[allow(clippy::too_many_arguments)]
fn qemu_command(workspace: &Path, arch: Arch, iso: &Path, data: &Path, gdb: bool, kvm: bool, test: bool, audio: Option<&Path>) -> Result<Command> {
    let qemu = match arch {
        Arch::X86_64 => "qemu-system-x86_64",
        Arch::Aarch64 => "qemu-system-aarch64",
        Arch::Riscv64 => "qemu-system-riscv64",
    };
    let qemu = which::which(qemu).with_context(|| format!("{qemu} not in PATH"))?;
    let mut cmd = Command::new(qemu);
    // The data disk: served by the block driver process (since 0.41). In a
    // test boot it comes after the demo disk disk0 (init's own virtio-blk
    // self-test), so it is the second virtio-blk function on the bus; a
    // normal boot has no demo disk (0.57.3).
    let data_drive = format!("file={},if=none,id=disk1,format=raw", data.display());
    // CPUs: 2 by default (since 0.48 all of them run processes);
    // `XERNEL_CPUS=<n>` for more (Xernel drives up to 8).
    let cpus = std::env::var("XERNEL_CPUS").unwrap_or_else(|_| "2".into());
    match arch {
        Arch::X86_64 => {
            cmd.args(["-M", "q35", "-m", "512M", "-smp", &cpus, "-cdrom"])
                .arg(iso)
                .args(["-serial", "stdio", "-no-reboot"]);
            if test {
                // The demo disk for init's virtio-blk self-test.
                let disk = ensure_disk(workspace)?;
                cmd.arg("-drive")
                    .arg(format!("file={},if=none,id=disk0,format=raw", disk.display()))
                    .args(["-device", "virtio-blk-pci,drive=disk0"]);
            }
            cmd.arg("-drive")
                .arg(&data_drive)
                .args(["-device", "virtio-blk-pci,drive=disk1"])
                // A virtio-net NIC on QEMU's user-mode (SLIRP) network, for the
                // user-space network driver. SLIRP answers ARP/ICMP/DHCP for the
                // gateway offline; `guestfwd` runs `cat` as a TCP echo server at
                // 10.0.2.100:9, so the driver can do a real, offline TCP exchange.
                .args(["-netdev", "user,id=net0,guestfwd=tcp:10.0.2.100:9-cmd:cat"])
                .args(["-device", "virtio-net-pci,netdev=net0"])
                // A virtio-gpu display (since 0.51) for the user-space display
                // driver. Without -display it still has a screen QEMU can
                // photograph (QMP screendump, see run_captured).
                .args(["-device", "virtio-gpu-pci,id=gpu0"])
                .args(["-device", "virtio-sound-pci,audiodev=snd0,streams=1"]);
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
            // BOOTAA64.EFI from the ISO. The test ends with PSCI SYSTEM_OFF
            // (since 0.57; semihosting does not exist under hvf/KVM), so
            // the verdict is the kernel's "boot-test: ok" line.
            // `highmem=off` keeps the PCIe ECAM in the low 1 GiB the kernel
            // maps as device memory. Disk and NIC as on x86 (virtio-pci).
            let firmware = find_aarch64_firmware()?;
            cmd.args(["-M", "virt,gic-version=3,highmem=off", "-cpu", "cortex-a72", "-m", "512M", "-smp", &cpus])
                .arg("-bios")
                .arg(&firmware)
                .args(["-device", "virtio-scsi-pci,id=scsi0"])
                .arg("-drive")
                .arg(format!("file={},if=none,id=cd0,format=raw,media=cdrom,readonly=on", iso.display()))
                .args(["-device", "scsi-cd,drive=cd0,bus=scsi0.0"]);
            if test {
                // The demo disk for init's virtio-blk self-test.
                let disk = ensure_disk(workspace)?;
                cmd.arg("-drive")
                    .arg(format!("file={},if=none,id=disk0,format=raw", disk.display()))
                    .args(["-device", "virtio-blk-pci,drive=disk0"]);
            }
            cmd.arg("-drive")
                .arg(&data_drive)
                .args(["-device", "virtio-blk-pci,drive=disk1"])
                .args(["-netdev", "user,id=net0,guestfwd=tcp:10.0.2.100:9-cmd:cat"])
                .args(["-device", "virtio-net-pci,netdev=net0"])
                .args(["-device", "virtio-gpu-pci,id=gpu0"])
                .args(["-device", "virtio-sound-pci,audiodev=snd0,streams=1"])
                .args(["-serial", "stdio", "-no-reboot", "-display", "none"]);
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
    // Sound (since 0.52): in the test into a WAV file, for checking;
    // otherwise to the backend in XERNEL_AUDIO (e.g. coreaudio, pa), else
    // nowhere.
    match audio {
        Some(wav) => {
            let _ = fs_err::remove_file(wav);
            cmd.arg("-audiodev").arg(format!("wav,id=snd0,path={},out.frequency=48000", wav.display()));
        }
        None => {
            let backend = std::env::var("XERNEL_AUDIO").unwrap_or_else(|_| "none".into());
            cmd.arg("-audiodev").arg(format!("{backend},id=snd0"));
        }
    }
    if test {
        // QMP for the screenshot of the test picture.
        let sock = qmp_socket(workspace, arch);
        let _ = fs_err::remove_file(&sock);
        cmd.arg("-qmp").arg(format!("unix:{},server=on,wait=off", sock.display()));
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

/// Files and bytes [`add_ballast`] puts into `/data` (must match
/// `test_persistence` in libctest).
const BALLAST_FILES: usize = 4;
const BALLAST_BYTES: usize = 1000 * 1024;

/// Fill `/data` between the boots (since 0.57): append `BALLAST_FILES`
/// files of `BALLAST_BYTES` (byte i of file k = (i * 7 + k) & 0xff) to the
/// current snapshot, with a correct checksum. The second boot must come up
/// with a full disk — which it did not before 0.57: init gave the file
/// server a fixed number of tries to start, and loading a few MiB took
/// longer.
fn add_ballast(path: &Path) -> Result<usize> {
    const SECTOR: usize = 512;
    let mut disk = fs_err::read(path)?;
    let region = disk.len() / SECTOR / 2 * SECTOR;
    let header = |r: usize| -> Option<u64> {
        let h = &disk[r * region..r * region + 32];
        (&h[..8] == b"XERNFS02").then(|| u64::from_le_bytes(h[8..16].try_into().unwrap()))
    };
    let active = match (header(0), header(1)) {
        (Some(a), Some(b)) => usize::from(b > a),
        (Some(_), None) => 0,
        (None, Some(_)) => 1,
        (None, None) => bail!("Daten-Platte ohne Schnappschuss nach Start 1"),
    };
    let base = active * region;
    let len = u64::from_le_bytes(disk[base + 16..base + 24].try_into().unwrap()) as usize;
    let mut payload = disk[base + SECTOR..base + SECTOR + len].to_vec();
    for k in 0..BALLAST_FILES {
        let name = format!("ballast{k}");
        let data: Vec<u8> = (0..BALLAST_BYTES).map(|i| ((i * 7 + k) & 0xff) as u8).collect();
        payload.push(1); // a file
        payload.extend_from_slice(&(name.len() as u16).to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes()); // parent: /data
        payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&data);
    }
    if SECTOR + payload.len() > region {
        bail!("Ballast passt nicht in eine Region der Daten-Platte");
    }
    disk[base + 16..base + 24].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    disk[base + 24..base + 32].copy_from_slice(&fnv1a(&payload).to_le_bytes());
    disk[base + SECTOR..base + SECTOR + payload.len()].copy_from_slice(&payload);
    fs_err::write(path, &disk)?;
    Ok(payload.len())
}

/// The data disk (16 MiB since 0.57, zeroed when created). `fresh`: recreate it, so a
/// test starts from an empty disk.
fn data_disk(workspace: &Path, fresh: bool) -> Result<PathBuf> {
    let path = workspace.join("target").join("data.img");
    if fresh || !path.exists() {
        fs_err::create_dir_all(path.parent().unwrap())?;
        fs_err::write(&path, vec![0u8; 16 * 1024 * 1024])?;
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
