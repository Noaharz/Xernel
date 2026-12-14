//! The module configuration (since 0.56).
//!
//! Xernel is built from modules. Each one gets a **position**:
//!
//! - `aus`     — not part of this system;
//! - `prozess` — its own isolated process (the microkernel default);
//! - `kern`    — built into the kernel: the same code, linked into the
//!   kernel image, running in kernel mode (see `kernel/src/kmod.rs`).
//!
//! All `prozess` is a microkernel, all `kern` a monolithic kernel, anything
//! between a hybrid. Fewer modules in the kernel means more isolation; more
//! means fewer process switches. The choice is the user's.
//!
//! Where the choice comes from, in order (each step overrides the one
//! before):
//!
//! 1. a template from `config/vorlagen/<name>.toml` — `--vorlage`, else the
//!    `vorlage = "…"` line of the configuration file, else `standard`;
//! 2. the configuration file — `--config <file>`, else `xernel.toml` in the
//!    workspace if it exists (it is the user's own and not in git);
//! 3. `--modul <name>=<position>` on the command line (repeatable).
//!
//! Not every module supports every position yet; [`MODULES`] says which do,
//! and a configuration that asks for more is refused with a clear message.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Pos {
    Aus,
    Prozess,
    Kern,
}

impl Pos {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "aus" => Some(Self::Aus),
            "prozess" => Some(Self::Prozess),
            "kern" => Some(Self::Kern),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Aus => "aus",
            Self::Prozess => "prozess",
            Self::Kern => "kern",
        }
    }
}

/// A module of the system and the positions it supports today.
pub struct ModDef {
    pub name: &'static str,
    pub what: &'static str,
    pub positions: &'static [Pos],
}

use Pos::{Aus, Kern, Prozess};

/// Every module, in boot order. A module that cannot be `aus` yet is one the
/// rest of the system (init's start-up, the boot test) still needs.
pub const MODULES: &[ModDef] = &[
    ModDef { name: "names", what: "Namensdienst: Programme finden sich ueber Namen", positions: &[Prozess, Kern] },
    ModDef { name: "blk", what: "virtio-blk-Treiber: die Daten-Platte", positions: &[Prozess] },
    ModDef { name: "net", what: "Netz-Server: virtio-net, TCP/IP, Sockets", positions: &[Prozess] },
    ModDef { name: "gpu", what: "virtio-gpu-Treiber: der Bildschirm", positions: &[Aus, Prozess] },
    ModDef { name: "snd", what: "virtio-sound-Treiber: Ton", positions: &[Aus, Prozess] },
    ModDef { name: "vfs", what: "Datei-Server: / und /data", positions: &[Prozess] },
    ModDef { name: "crashd", what: "Absturzberichte (ein C-Programm)", positions: &[Prozess] },
    ModDef { name: "c", what: "C auf Xernel: xlibc und das Testprogramm libctest", positions: &[Prozess] },
    ModDef { name: "go", what: "Go auf Xernel: Werkzeugkette und das Testprogramm gotest", positions: &[Aus, Prozess] },
];

/// The template used when nothing else is chosen.
pub const DEFAULT_TEMPLATE: &str = "standard";

/// A resolved configuration: one position per module of [`MODULES`].
pub struct Config {
    pos: Vec<Pos>,
    /// Where it came from, for the build log.
    pub origin: String,
}

impl Config {
    pub fn pos(&self, name: &str) -> Pos {
        let i = MODULES.iter().position(|m| m.name == name).expect("unknown module");
        self.pos[i]
    }

    /// The kernel's cargo features: `mod-<name>` per module in the kernel.
    pub fn kernel_features(&self) -> Vec<String> {
        self.in_kernel().iter().map(|n| format!("mod-{n}")).collect()
    }

    /// Modules in the kernel, in [`MODULES`] order (as the kernel lists them).
    pub fn in_kernel(&self) -> Vec<&'static str> {
        MODULES.iter().zip(&self.pos).filter(|(_, &p)| p == Kern).map(|(m, _)| m.name).collect()
    }

    /// `names=kern blk=prozess …`
    pub fn summary(&self) -> String {
        MODULES
            .iter()
            .zip(&self.pos)
            .map(|(m, p)| format!("{}={}", m.name, p.name()))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The module options shared by `build`, `iso` and `run`.
#[derive(clap::Args, Debug, Default)]
pub struct ModArgs {
    /// Module configuration file (default: `xernel.toml` in the workspace,
    /// if there is one).
    #[arg(long, value_name = "DATEI")]
    pub config: Option<PathBuf>,
    /// Start from this template in `config/vorlagen/` (e.g. `minimal`,
    /// `standard`, `hybrid`).
    #[arg(long, value_name = "NAME")]
    pub vorlage: Option<String>,
    /// Set one module's position, e.g. `--modul names=kern` (aus, prozess,
    /// kern). Overrides template and file. May be given several times.
    #[arg(long = "modul", value_name = "NAME=STELLUNG")]
    pub modul: Vec<String>,
}

/// One `key = value` line of a configuration file.
struct Entry {
    key: String,
    value: String,
    line: usize,
}

/// A parsed file: the `vorlage` line (if any) and the `[module]` entries.
struct File {
    vorlage: Option<String>,
    modules: Vec<Entry>,
}

/// The small TOML subset the configuration uses: `# comments`, a top-level
/// `vorlage = "name"`, a `[module]` section of `name = "position"`.
fn parse(text: &str, origin: &Path) -> Result<File> {
    let mut file = File { vorlage: None, modules: Vec::new() };
    let mut section = String::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let at = || format!("{}:{}", origin.display(), i + 1);
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if name.trim() != "module" {
                bail!("{}: unbekannter Abschnitt [{}] — erlaubt ist nur [module]", at(), name.trim());
            }
            section = "module".into();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            bail!("{}: erwartet `name = \"wert\"`, gefunden: {line}", at());
        };
        let key = key.trim().to_string();
        let value = value.trim().trim_matches('"').to_string();
        match (section.as_str(), key.as_str()) {
            ("", "vorlage") => file.vorlage = Some(value),
            ("", _) => bail!("{}: unbekannter Schluessel `{key}` (Module stehen unter [module])", at()),
            _ => file.modules.push(Entry { key, value, line: i + 1 }),
        }
    }
    Ok(file)
}

fn set(pos: &mut [Pos], key: &str, value: &str, at: &str) -> Result<()> {
    let Some(i) = MODULES.iter().position(|m| m.name == key) else {
        let names: Vec<_> = MODULES.iter().map(|m| m.name).collect();
        bail!("{at}: unbekanntes Modul `{key}` (es gibt: {})", names.join(", "));
    };
    let Some(p) = Pos::parse(value) else {
        bail!("{at}: unbekannte Stellung `{value}` fuer {key} (aus, prozess oder kern)");
    };
    let m = &MODULES[i];
    if !m.positions.contains(&p) {
        let ok: Vec<_> = m.positions.iter().map(|p| p.name()).collect();
        bail!(
            "{at}: {key} = {value} geht noch nicht — {key} ({}) kann heute nur: {}",
            m.what,
            ok.join(", ")
        );
    }
    pos[i] = p;
    Ok(())
}

pub fn template_dir(workspace: &Path) -> PathBuf {
    workspace.join("config").join("vorlagen")
}

/// A template: must set every module, and names no other template.
fn template(workspace: &Path, name: &str) -> Result<Vec<Pos>> {
    let path = template_dir(workspace).join(format!("{name}.toml"));
    let text = fs_err::read_to_string(&path).with_context(|| {
        format!("Vorlage `{name}` nicht gefunden (vorhanden: {})", templates(workspace).join(", "))
    })?;
    let file = parse(&text, &path)?;
    if file.vorlage.is_some() {
        bail!("{}: eine Vorlage kann nicht selbst auf einer Vorlage aufbauen", path.display());
    }
    let mut pos: Vec<Option<Pos>> = vec![None; MODULES.len()];
    for e in &file.modules {
        let mut one = vec![Prozess; MODULES.len()];
        set(&mut one, &e.key, &e.value, &format!("{}:{}", path.display(), e.line))?;
        let i = MODULES.iter().position(|m| m.name == e.key).expect("checked by set");
        pos[i] = Some(one[i]);
    }
    let missing: Vec<_> = MODULES.iter().zip(&pos).filter(|(_, p)| p.is_none()).map(|(m, _)| m.name).collect();
    if !missing.is_empty() {
        bail!("{}: die Vorlage muss jedes Modul festlegen, es fehlt: {}", path.display(), missing.join(", "));
    }
    Ok(pos.into_iter().map(|p| p.expect("checked")).collect())
}

/// The names of all templates.
pub fn templates(workspace: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs_err::read_dir(template_dir(workspace))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".toml")).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Resolve the configuration (template, then file, then `--modul`).
pub fn load(workspace: &Path, args: &ModArgs) -> Result<Config> {
    let file_path = match &args.config {
        Some(p) => {
            if !p.exists() {
                bail!("--config: Datei {} gibt es nicht", p.display());
            }
            Some(p.clone())
        }
        None => Some(workspace.join("xernel.toml")).filter(|p| p.exists()),
    };
    let file = match &file_path {
        Some(p) => Some(parse(&fs_err::read_to_string(p)?, p)?),
        None => None,
    };
    let base = args
        .vorlage
        .clone()
        .or_else(|| file.as_ref().and_then(|f| f.vorlage.clone()))
        .unwrap_or_else(|| DEFAULT_TEMPLATE.to_string());
    let mut pos = template(workspace, &base)?;
    let mut origin = format!("Vorlage {base}");
    if let (Some(f), Some(p)) = (&file, &file_path) {
        for e in &f.modules {
            set(&mut pos, &e.key, &e.value, &format!("{}:{}", p.display(), e.line))?;
        }
        let shown = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        origin.push_str(&format!(" + {shown}"));
    }
    for m in &args.modul {
        let Some((k, v)) = m.split_once('=') else {
            bail!("--modul {m}: erwartet NAME=STELLUNG, z. B. --modul names=kern");
        };
        set(&mut pos, k.trim(), v.trim(), &format!("--modul {m}"))?;
        origin.push_str(&format!(" + --modul {m}"));
    }
    Ok(Config { pos, origin })
}

/// `xtask module`: what there is, what each module can do, the templates
/// and what the current configuration resolves to.
pub fn show(workspace: &Path, args: &ModArgs) -> Result<()> {
    println!("Module (Stellungen: aus = nicht dabei, prozess = eigener Prozess, kern = im Kern):\n");
    for m in MODULES {
        let ok: Vec<_> = m.positions.iter().map(|p| p.name()).collect();
        println!("  {:<7} {:<24} {}", m.name, ok.join(", "), m.what);
    }
    println!("\nVorlagen (config/vorlagen/):");
    for t in templates(workspace) {
        let pos = template(workspace, &t)?;
        let cfg = Config { pos, origin: String::new() };
        println!("  {t:<9} {}", cfg.summary());
    }
    let cfg = load(workspace, args)?;
    println!("\nDiese Konfiguration ({}):\n  {}", cfg.origin, cfg.summary());
    let k = cfg.in_kernel();
    println!("  im Kern: {}", if k.is_empty() { "nichts (reiner Mikrokernel)".to_string() } else { k.join(", ") });
    Ok(())
}
