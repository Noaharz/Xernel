# Module & Konfiguration

Seit 0.56 besteht Xernel aus **Modulen**, und jedes Modul hat beim Bauen
eine **Stellung**:

| Stellung | Bedeutung |
|---|---|
| `aus` | nicht dabei |
| `prozess` | eigener, isolierter Prozess (Mikrokernel) |
| `kern` | in den Kern einkompiliert, normaler Teil des Kerns |

Alles `prozess` ist ein Mikrokernel, alles `kern` ein Makrokernel, alles
dazwischen ein Hybrid. Weniger im Kern heißt mehr Isolation, mehr im Kern
heißt weniger Prozesswechsel. Ohne eigene Wahl liegt **nichts** im Kern.
Die Grundsatzentscheidung steht in `docs/design/0002-module-und-stellungen.md`.

## Wählen

```sh
cargo xtask module                       # Module, ihre Stellungen, Vorlagen, aktuelle Wahl
cargo xtask run --vorlage hybrid         # eine Vorlage
cargo xtask run --modul names=kern       # ein Modul umstellen (mehrfach möglich)
cargo xtask run --config meine.toml      # eine eigene Datei
```

Ohne `--config` liest xtask `xernel.toml` im Workspace, wenn es sie gibt
(sie ist die eigene des Nutzers und steht nicht in git; Vorlage dafür:
`config/beispiel.toml`). Die Reihenfolge — jede Stufe überschreibt die
vorige:

1. die **Vorlage** (`--vorlage`, sonst `vorlage = "…"` in der Datei, sonst
   `standard`) aus `config/vorlagen/`;
2. die Zeilen unter `[module]` in der **Datei**;
3. `--modul name=stellung` auf der **Kommandozeile**.

```toml
vorlage = "standard"

[module]
names = "kern"   # Namensdienst im Kern
snd   = "aus"    # kein Ton
```

Vorlagen:

| Vorlage | Inhalt |
|---|---|
| `standard` | alles dabei, alles als eigener Prozess (Grundeinstellung) |
| `minimal` | nichts im Kern; GPU, Ton und Go aus |
| `hybrid` | der Namensdienst im Kern, alles andere als Prozess |

Eine eigene Vorlage ist eine Datei in `config/vorlagen/`, die **jedes**
Modul festlegt.

## Was heute geht

| Modul | Stellungen | Inhalt |
|---|---|---|
| `names` | prozess, **kern** | Namensdienst |
| `blk` | prozess | virtio-blk-Treiber (Daten-Platte) |
| `net` | prozess | Netz-Server (virtio-net, TCP/IP, Sockets) |
| `gpu` | **aus**, prozess | virtio-gpu-Treiber |
| `snd` | **aus**, prozess | virtio-sound-Treiber |
| `vfs` | prozess | Datei-Server |
| `crashd` | prozess | Absturzberichte |
| `c` | prozess | xlibc und `libctest` |
| `go` | **aus**, prozess | Go-Werkzeugkette und `gotest` |

Eine Wahl, die ein Modul noch nicht kann, lehnt xtask mit einer klaren
Meldung ab. Was noch `prozess` sein muss, braucht das System heute zum
Starten oder der Boot-Test zum Prüfen. Go und C sind Laufzeiten für
Programme, keine Dienste: sie kennen nur `aus` und `prozess` — ihre
Laufzeit im Kern gäbe jedem Programm Kernrechte.

## Wie `kern` funktioniert

Ein Modul ist **derselbe Code** in jeder Stellung: eine Bibliothek gegen
`xstd` (z. B. `servers/names/src/lib.rs`, `names::serve`), dazu ein
dünnes Programm für die Stellung `prozess`. Für `kern` baut xtask den
Kernel mit dem Feature `mod-<name>`:

- Der Kernel linkt die Bibliothek ein; `xabi` (Feature `kcall`) macht aus
  jedem Syscall einen direkten Aufruf von `syscall::dispatch`
  (`kernel/src/kmod.rs`, `__xernel_kcall`).
- Das Modul steht für sein Boot-Image: `IMAGE_FIND("names.elf")` findet es
  hinter den Boot-Modulen, `SPAWN` startet es als **Kern-Thread** — mit
  pid, eigener Capability-Tabelle und Platz im Scheduler wie ein Prozess.
  init und alle Clients bleiben unverändert.
- `SYSINFO_STR(3)` nennt die Kern-Module; der Kernel meldet sie beim Start
  (`[xernel] Kern-Module: names`).

Was das kostet, ehrlich:

- Das Modul läuft im Kernel-Modus **unter der großen Kernel-Sperre** und
  wird **nicht verdrängt** — wie jeder Kern-Code. Es gibt die CPU nur ab,
  wenn es blockiert (`RECV`, `WAIT` …) oder `YIELD` ruft. Eine Schleife
  ohne das hält das System an.
- Der Kernel **vertraut seinen Zeigern**. Ein Fehler darin ist ein Fehler
  des Kerns: ein Absturz oder `panic` hält alles an.

## Gemessen (0.56)

init misst 5 × 400 Aufrufe des Namensdienstes (Lookup eines fehlenden
Namens) und meldet die beste Runde. QEMU **ohne KVM** (alle Befehle
emuliert), daher sind die Absolutwerte keine Hardware-Werte:

| x86_64, 1 Kern | je Aufruf |
|---|---|
| `names = prozess` | ≈ 47 µs |
| `names = kern` | ≈ 42 µs |

Der Kern spart etwa 10 % — nur die Seite des Dienstes wechselt nicht mehr
Adressraum und Privilegstufe; der Client tritt weiter in den Kern ein.
Den Großteil kostet der IPC-Weg selbst. Mit mehreren Kernen kommt das
Wecken eines schlafenden Kerns hinzu (2 Kerne ≈ 78 µs, 4 Kerne ≈ 120 µs).
