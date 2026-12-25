# Go auf Xernel

Seit 0.55 übersetzt der normale Go-Compiler (`gc`) Programme für Xernel:
`GOOS=xernel`, `GOARCH=amd64` oder `arm64`. Es ist ein eigener Port, keine
Linux-Emulation: die Go-Laufzeit spricht Xernels Syscalls direkt.

## Benutzen

```sh
cd <repo>/Xernel
cargo run --package xtask --release -- run --test     # baut target/go beim ersten Mal
GOOS=xernel GOARCH=amd64 CGO_ENABLED=0 target/go/bin/go build -o prog.elf ./mein/programm
cargo run --package xtask --release -- run --test --app prog.elf
```

Die Werkzeugkette entsteht aus **Go 1.27.3** (dem `go` im `PATH` oder
`XERNEL_GOROOT_SRC=<go1.27.3-Baum>`) plus `ports/go/go1.27.3-xernel.patch`,
gebaut mit `make.bash` nach `target/go`. Ändert sich der Patch, baut xtask neu.
Go ist ein Modul (seit 0.56): `--modul go=aus` (oder die Vorlage
`minimal`) lässt Go samt Werkzeugkette weg. Siehe [Module](module.md).

Der Boot-Test startet `userland/gotest` als erste App auf beiden
Architekturen und verlangt die Zeile `[gotest] N/N Pruefungen bestanden`.

## Was geht

- Die ganze Sprache: Goroutinen, Kanäle, `select`, `defer`/`panic`/`recover`,
  Maps, Generics, Interfaces, Reflection.
- Die Laufzeit mit echten Xernel-Threads (`THREAD_CREATE`, je M einer),
  Parken über `WAIT_ON`/`WAKE` (futex), Timer über `CLOCK_NS`, Wanduhr über
  `REALTIME`, nebenläufiger Müllsammler, wachsende Stacks.
- Die Standardbibliothek, soweit sie kein Betriebssystem braucht: `fmt`,
  `strings`, `strconv`, `sort`, `sync`, `sync/atomic`, `time`, `encoding/json`,
  `math`, `regexp`, `bytes`, `bufio`, `errors`, `context`, `container/*`, …
- `os.Args` und `os.Getenv` (aus dem Startblock von `SPAWN_ENV`), `os.Exit`,
  `os.Stdout`/`os.Stderr` (Konsole), `os.Stdin` (sofort EOF).

## Wie der Port gebaut ist

| Schicht | Inhalt |
|---|---|
| Werkzeug | `xernel` in der Liste der Betriebssysteme (`internal/syslist`, `cmd/dist`, `internal/platform`), eigener Header-Typ `Hxernel` im Linker: statisches ELF ab **1 GiB** (frei von Stack bei 8 MiB und Heap bei 256 MiB), TLS über `fs` wie Linux |
| Laufzeit | `os_xernel.go`, `sys_xernel_*.s`, `rt0_xernel_*.s`: Start auf einem eigenen 256-KiB-Stack (der Kernel gibt 64 KiB), Threads, futex, Uhren; Speicher über `SBRK` wie plan9/wasm (`mem_sbrk.go`), mit 4-MiB-Arenen und 32 Adressbits, damit die Verwaltungstabellen klein bleiben — Xernel belegt Heap-Seiten sofort |
| syscall/os | die Schichten des `wasip1`-Ports (eine fd-Schnittstelle mit vorab geöffneten Verzeichnissen — Capability-Denken wie Xernel); `syscall/host_xernel.go` setzt sie auf Xernel um |

Die Laufzeit nutzt auf x86 SSE; der Kernel sichert den Zustand bei jedem
Wechsel (`fxsave`). Auf Arm liest Go den virtuellen Zähler direkt
(`CNTVCT_EL0`), was Xernel dafür seit 0.55 dem User-Mode erlaubt.

## Grenzen (ehrlich)

- **Keine Dateien:** es gibt noch keine vorab geöffneten Verzeichnisse;
  `os.Open` & Co. liefern `ENOSYS`. Der nächste Schritt ist, den Datei-Server
  (`vfs`) als Preopen `/` anzubinden.
- **Kein Netz:** `net` übersetzt, jeder Socket (`net.Listen`, `net.Dial`, …)
  scheitert mit `ENOSYS` („socket: Not implemented on xernel“,
  `errors.Is(err, errors.ErrUnsupported)`), weil die Host-Schicht den
  Netz-Server noch nicht anspricht. **Bis 0.57.1 stand das hier, stimmte aber
  nicht:** der Port übernahm Gos In-Prozess-Fake-Netz von wasip1 —
  `net.Listen` meldete Erfolg, erreichbar war der Server nur aus demselben
  Prozess. Seit 0.57.2 schlägt es sichtbar fehl (gotest prüft es). Echte
  Sockets über den Dienst `"net"` sind der nächste Schritt (mit `net/http`,
  B8). `net.Pipe` (rein im Speicher) funktioniert.
- **Keine Zufallsquelle:** `crypto/rand` scheitert mit `ENOSYS`; die
  Laufzeit selbst nimmt einen Startwert aus der Uhr.
- **Keine Signale:** keine asynchrone Verdrängung (Goroutinen wechseln an
  Funktionsaufrufen; eine Schleife ohne Aufrufe hält ihren Thread fest), kein
  CPU-Profiler. Ein Hardwarefehler (nil-Zeiger, Division durch null) beendet
  den Prozess, statt ein `panic` zu werden.
- **Speicher:** höchstens 256 MiB Heap (`SBRK`-Fenster), sofort belegt;
  höchstens 16 Threads pro Prozess (Xernel-Grenze) — Go startet pro
  blockierendem Syscall einen weiteren.
- Kein cgo, kein `os/exec`, kein `-race`, keine Plugins/Shared Libraries;
  nur Go 1.27.3 (der Patch ist an diese Version gebunden).

Der Patch ändert Go-Quellen und steht darum unter der BSD-Lizenz von Go
(`LICENSE` im Go-Baum); neue Dateien tragen deren Kopfzeile.
