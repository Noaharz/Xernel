# AGENTS.md — Handbuch für KI-Agents an Xernel

Dieses Dokument ist für **dich, den nächsten KI-Agenten**, der an Xernel
weiterarbeitet. Es fasst alles zusammen, was nicht aus dem Code allein ersichtlich
ist: die Regeln, den Build/Test-Loop, die Architektur und — am wichtigsten —
**Schritt-für-Schritt-Rezepte**, mit denen du Features hinzufügst, ohne dir das
große Ganze neu herleiten zu müssen. Lies das einmal ganz, bevor du etwas änderst.

> Faustregel: Der schwere konzeptionelle Teil (Capability-Modell, IPC, geteilter
> Speicher, der Netz-Stack) ist **schon gebaut und in QEMU verifiziert**. Deine
> Aufgabe ist meistens *additiv und nach Muster*: ein Rezept unten befolgen, bauen,
> testen, dokumentieren. Erfinde nichts neu, kopiere das nächstgelegene Vorbild.

---

## 0. Was Xernel ist (in drei Sätzen)

Xernel ist ein **Capability-basierter Mikrokernel** in Rust (x86_64, Limine-Boot),
im Stil von seL4: jede Autorität ist eine unfälschbare Capability, es gibt **keine
ambiente Berechtigung**. Treiber, Dateisystem und Netz-Stack laufen in **Ring 3**;
der Kernel liefert nur Primitive (Speicher, Adressräume, IPC, Port-/MMIO-/DMA-
Zugang hinter Capabilities). Ziel ist ein **universelles** Fundament, das überall
läuft — aber bewusst **nicht** Linux-ABI-kompatibel (eine eigene POSIX-Schicht
käme später in den User-Space).

---

## 1. Goldene Regeln (NICHT verletzen)

1. **Code nur in `Xernel/Xernel/`, Doku nur in `Xernel/docs/`.** Strikt getrennt.
2. **0 Warnungen.** `cargo` muss warnungsfrei bauen. (Ausnahme: eine *vorbestehende*
   `unused_unsafe`-Warnung in `kernel/src/arch/x86_64/syscall.rs:127` wurde bewusst
   stehen gelassen — fass sie nicht an, erzeuge aber keine neuen.)
3. **Jeder Schritt wird dokumentiert** als `.txt`-Protokoll unter
   `docs/history/` (Format → Rezept E). Reproduzierbares Erzähl-Protokoll, deutsch.
4. **Vor JEDEM `git push`: gründlicher PII-/Secret-Scan.** Siehe Abschnitt 7. Das
   ist nicht verhandelbar.
5. **Universelle Fundamente bauen**, nicht auf einen einzelnen Nutzer hin
   optimieren. Wenn ein externer Wunsch kommt: bau die *allgemeine*
   Form davon (Beispiel: aus "wir brauchen epoll" wurde das generische
   Notification-Primitiv, das jedem Service nützt).
6. **Sei ehrlich, nicht gefällig.** Sag, was *läuft* vs. was *produktionsreif* ist.
   Lass dich von Druck/Deadlines nicht zu Pfusch drängen.

---

## 2. Repo-Karte (wo liegt was)

Die Repo-Wurzel enthält `Xernel/` (den Cargo-Code-Workspace) und `docs/` (Doku).
Alle Pfade unten sind **relativ zur Repo-Wurzel**.

```
Xernel/                         <- der Cargo-Workspace (hier baust du)
  kernel/src/
    main.rs        Kernel-Einstieg, mod-Liste
    process.rs     Prozesse, Scheduler, Adressräume, Capability-Seeding
    syscall.rs     Syscall-Dispatch + alle Handler   <- HIER landen neue Syscalls
    cap.rs         CapEntry/CNode — das Capability-Datenmodell
    endpoint.rs    IPC-Endpoints (SEND/RECV)
    notification.rs Notification-Objekte (SIGNAL/WAIT, Readiness)
    elf.rs         ELF-Loader (lädt das init-Image)
    mm/, mm.rs     Frame-Allocator + Paging-Glue
    arch/x86_64/   x86_64-HAL (paging, vspace, syscall-Entry, gdt …)
    arch/aarch64/  AArch64-HAL (seit 0.39): mmu, trap (Vektoren, svc,
                   Kontextwechsel), gic (GICv3 + Timer), uart (PL011)
    arch/riscv64   nur Stub (unimplemented)
    smp.rs         Mehrere Kerne (seit 0.48): Kernel-Sperre (BKL), Weck-IPI,
                   Zweitkerne starten; die Leerlauf-Schleife `cpu_loop`
                   steht in process.rs
    kmod.rs        Kern-Module (seit 0.56): Dienste in Stellung `kern`,
                   `__xernel_kcall`, Image-Tabelle (Boot-Module + Kern-Module)
  libs/
    xabi/          die ABI-KONSTANTEN, von Kernel UND Userland geteilt
                   (z. B. CapType lebt in xabi/src/cap.rs)
                   + xabi/src/nr.rs: ALLE Syscall-Nummern (Kernel prüft per
                     const-assert dagegen), syscall.rs::raw: die `syscall`-Instr.
    xstd/          native Rust-API über xabi (io, process, mem, env)
    xlibc/         die C-Bibliothek (seit 0.30): Rust-Staticlib mit C-ABI,
                   eigene Header in include/. Siehe docs/book/src/xlibc.md
    xdriver/       Treiber-Bibliothek (seit 0.51): moderner virtio-PCI-
                   Transport (PCI-Capabilities, Register-BAR, Split-Queue)
  userland/
    init/src/main.rs   DAS GROSSE USERLAND-PROGRAMM (der Root).
                       Startet die Dienste und Treiber, prüft das System; dazu
                       noch die alten Demos (XernelFS auf der Demo-Disk, Client).
                       Das Netz ist seit 0.42 raus (servers/netstack).
                       Ein Binary; per PID nimmt es eine Rolle ein
                       (pid 0 = Root/Treiber/Service, pid != 0 = Client).
    libctest/main.c    das erste C-Programm: Boot-Image 1, prüft xlibc
    xsh/           Shell-Skelett
  xtask/src/main.rs    der Build/Run-Treiber (QEMU-Argumente, Disk-Image)
  servers/vfs/         der Datei-Server (seit 0.33): eigenes Boot-Image,
                       Ramdisk, Protokoll in libs/xstd/src/vfs.rs
  servers/crashd/main.c  Absturzberichts-Dienst (seit 0.35), in C auf xlibc
  servers/names/       der Namensdienst (seit 0.34), Protokoll in
                       libs/xstd/src/names.rs. Images per Name starten
                       (IMAGE_FIND), nie per fester Nummer.
  drivers/virtio/      der virtio-blk-Treiber (seit 0.41): eigener Prozess,
                       bedient die Daten-Platte als "blk" (Protokoll in
                       libs/xstd/src/blk.rs); vfs legt /data darauf
  drivers/gpu/         der virtio-gpu-Treiber (seit 0.51): eigener Prozess,
                       bedient den Bildschirm als "gpu" (Protokoll in
                       libs/xstd/src/gpu.rs)
  drivers/snd/         der virtio-sound-Treiber (seit 0.52): eigener
                       Prozess, spielt Ton als "snd" (Protokoll in
                       libs/xstd/src/snd.rs)
  servers/netstack/    der Netz-Server (seit 0.42): virtio-net + ARP/IPv4/
                       ICMP/DHCP/TCP/UDP, Loopback, TCP-Server (seit 0.49),
                       Sockets als "net" (Protokoll in
                       libs/xstd/src/net.rs, C-Seite libs/xlibc/src/net.rs)
  config/vorlagen/     Modul-Vorlagen (seit 0.56): minimal, standard, hybrid;
                       config/beispiel.toml zeigt eine eigene xernel.toml.
                       Module + ihre Stellungen: xtask/src/module.rs.
                       Doku: docs/book/src/module.md, ADR-0002
  ports/go/            der Go-Port (seit 0.55): go1.27.3-xernel.patch, ein
                       Patch gegen Go 1.27.3 (GOOS=xernel, amd64/arm64).
                       Doku: docs/book/src/go.md
  userland/gotest/     das Go-Testprogramm (seit 0.55), läuft im Boot-Test
                       als erste App
  servers/  drivers/   sonst noch STUBS (rootserver, disp, pm)
                       — die geplante Mikrokernel-Zerlegung.
docs/
  book/src/        mdBook: status.md (Stand), syscalls.md (die ABI) …
  history/0.X_Name/0.X.Y_Name.txt   das chronologische Protokoll
```

**Merke:** Der heutige *echte* Code ist `kernel/` + `userland/init/src/main.rs`.
Die `servers/`-Crates sind noch Platzhalter — eine spätere Aufgabe ist, den
Datei-Service und Netz-Service aus `init` in eigene Server-Crates zu ziehen.

---

## 3. Der Build/Test-Loop (auswendig lernen)

Aus dem Workspace-Verzeichnis `Xernel/` (das ist wichtig — nach `git`-Befehlen
driftet das Arbeitsverzeichnis manchmal zur Repo-Wurzel; dann zurück nach
`Xernel/` wechseln):

```sh
cd <repo>/Xernel        # das Workspace-Verzeichnis (enthält Cargo.toml)
cargo run --package xtask --release -- run --test
```

Das baut Kernel + Userland, packt eine ISO, startet QEMU mit `--test`, und das
init-Programm fährt am Ende `arch::exit(true)` → der Lauf endet von selbst. Erfolg
siehst du an der **letzten Zeile**:

```
xtask: boot-test PASSED
```

Hinweise:
- **macOS hat kein `timeout`.** Verlass dich darauf, dass `--test` selbst beendet;
  hänge kein `timeout` davor.
- Pipe durch `| tail -60` oder `| grep`, die Ausgabe ist lang.
- Ohne `--test` läuft QEMU interaktiv weiter (für manuelles Ausprobieren).
  **Seit 0.57.3 ist das ein Normalstart:** init startet nur die Dienste
  und die `--app`-Programme, die Dienste laufen danach weiter; keine
  Selbsttests, kein gotest, keine Demo-Platte (`disk.img`), nur die
  Daten-Platte. Die Selbsttests laufen nur mit dem Kommandozeilen-Wort
  `selbsttest` (`TEST_CMDLINE`, setzt `--test`). Wer einen neuen Test in
  init einbaut, gehört in den `selftest()`-Zweig; wer einen Dienst
  hinzufügt, muss ihn in `services_start` für BEIDE Wege starten. Achtung:
  die Daten-Platte ist im Testlauf die zweite virtio-blk-Platte, im
  Normalstart die erste.
- **`PASSED` heißt seit 0.30:** alle Prozesse haben geendet **und** der Root
  (pid 0) hat mit Exit-Code 0 beendet. Eine Selbstprüfung im Root, die
  fehlschlägt, soll den Root mit ≠ 0 beenden lassen — dann wird der Test rot.
  Mach nach einem neuen Test eine Gegenprobe (absichtlich brechen → muss rot werden).
  **Seit 0.38** wird ein Deadlock (niemand lauffähig, aber noch Prozesse
  blockiert) als `DEADLOCK … FAILED` gemeldet — vorher hieß das fälschlich
  „all processes exited“ und konnte mit dem ungesetzten Exit-Code 0 des Root
  durchgehen.
- **Beide Architekturen testen (seit 0.39):** `… run --test` (x86_64) UND
  `… run --arch aarch64 --test` (QEMU `virt`, UEFI-Firmware aus der
  QEMU-Installation oder `XERNEL_AARCH64_FW`). Eine Änderung ist erst fertig,
  wenn beide `PASSED` melden.
- **Zwei Starts pro Test (seit 0.41):** `--test` bootet zweimal auf derselben,
  vorher genullten Daten-Platte (`target/data.img`). libctest zählt in
  `/data/boots`; xtask verlangt in der Ausgabe `Startzaehler /data/boots: 1`,
  dann `: 2`, und schiebt dazwischen einen abgebrochenen Commit unter. Der Test
  dauert dadurch doppelt so lange. Ohne `--test` bleibt `data.img` erhalten.
- Der Build braucht **clang** (für `userland/libctest` und `servers/crashd`)
  und seit 0.55 **Go 1.27.3** im `PATH` (oder `XERNEL_GOROOT_SRC`): xtask
  baut daraus einmalig die Xernel-Werkzeugkette nach `target/go` (~2 min)
  und verlangt im Test `[gotest] … Pruefungen bestanden`. `--modul go=aus`
  lässt Go weg (sichtbar gemeldet).
- **Module (seit 0.56):** jeder Build hat eine Modul-Konfiguration
  (`cargo xtask module` zeigt sie). Ohne Angabe: `xernel.toml` im
  Workspace, wenn es sie gibt, sonst Vorlage `standard`. Achtung: eine
  lokale `xernel.toml` ändert JEDEN Lauf — für einen Abschluss-Test nicht
  vergessen. Eine Änderung ist erst fertig, wenn `standard`, `hybrid` und
  `minimal` PASSED melden (mindestens x86; `hybrid` auch auf Arm). Der Test
  prüft, dass das gebaute System dem konfigurierten entspricht.
- **Fremde Programme testen:** `cargo run --package xtask --release -- run --test
  --app <elf>` (mehrfach möglich). init startet sie nach libctest unter dem vollen
  System; ihr Exit-Code entscheidet über PASSED.
- Es gibt KEINE Linux-`std` im Kernel/Userland — `#![no_std]`, `alloc` nur über
  eigene Allokatoren.

---

## 4. Architektur in einem Bildschirm

- **Boot:** Limine lädt Kernel + das init-ELF als Modul. Kernel richtet GDT/IDT,
  Paging (HHDM), Heap, LAPIC-Timer ein.
- **Prozesse:** Der Kernel bootet **genau einen** Prozess (Root, pid 0). Jeder
  weitere entsteht per `SYS_SPAWN`, vom Root selbst (wie ein echtes init). Jeder
  hat einen eigenen Adressraum (eigene PML4), eigenen Kernel-Stack, eigene
  Capability-Tabelle.
- **Scheduling:** preemptiv (Timer) + kooperativ (`YIELD`). Blockierende Syscalls
  (`RECV`, `WAIT`) **blockieren echt** (seit 0.23.0): der Prozess geht in
  `State::Blocked(BlockReason)`, der Scheduler überspringt ihn, ein `wake` aus
  `SEND`/`SIGNAL` macht ihn wieder `Ready`. Kein Busy-Yield mehr.
- **Capabilities:** Jeder Prozess hat ein CNode mit 128 Slots (bis 0.49: 64). Eine `CapEntry` ist
  `{ cap_type, object, badge }`. Slot-Belegung beim Seeding (`process.rs::seed_caps`):
  | Slot | Inhalt | wer |
  |---|---|---|
  | 0 | `IoPort` (PCI-I/O-Fenster) | nur pid 0 |
  | 1 | `IoMem` (PCI-MMIO-Fenster) | nur pid 0 |
  | 2 | `Untyped` (DMA-/Frame-/Stack-Budget, 16 MiB seit 0.51) | nur pid 0 |
  | 3 | `Endpoint 0` (Anfragen Client→Service) | alle |
  | 4 | `Endpoint 1` (Antworten Service→Client) | alle |
  | 5 | `Notification 0` (Readiness) | alle |
  | 6+ | frei (z. B. delegierte `Frame`-Caps) | — |
  | 63 | `Clock` (Wanduhr stellen, seit 0.45) | nur pid 0 |
- **Treiber-Philosophie:** Der Kernel kennt das Wort "virtio" nicht. Er gibt nur
  `PCI_READ`, `IOMAP`, `DMA_ALLOC`, `PORT_IN/OUT`, seit 0.53 `IRQ_ATTACH`/`IRQ_ACK`
  (alle cap-gated). Die ganze
  Geräte-*Policy* liegt in Ring 3.
- **Zwei IPC-Datenpfade:**
  1. *Nachrichten* (`SEND`/`RECV`): ein `u64`-Wort + optional eine Capability —
     für Steuerung/Delegation. **`SEND` kopiert die Cap** (der Sender behält sie).
  2. *Geteilter Speicher* (`FRAME_ALLOC`/`MAP_FRAME` + Frame-Cap granten): beide
     Prozesse mappen dieselbe physische Seite — für Masse-Daten.
- **Readiness** (`SIGNAL`/`WAIT`): Notification-Objekt, das epoll/kqueue-Primitiv.
  Bits werden ODER-verknüpft (gehen nie verloren), ein `WAIT` deckt viele Quellen.

Die **ABI** (der Vertrag) steht vollständig in `docs/book/src/syscalls.md`. Halte
sie aktuell — sie ist die Quelle der Wahrheit für jeden, der gegen Xernel
programmiert.

---

## 5. REZEPTE (das hier ist der Kern dieses Dokuments)

### Rezept A — Einen neuen Syscall hinzufügen

Vorbild: schau dir `SYS_FRAME_ALLOC` (Nr. 23) an, es berührt genau diese Stellen.

1. **`kernel/src/syscall.rs`**
   - Nummer als `pub const SYS_NAME: u64 = N;` (mit Doc-Kommentar) definieren.
     Nimm die nächste freie Nummer (heute zuletzt 70).
   - **Dieselbe Nummer in `libs/xabi/src/nr.rs`** eintragen und im const-Block
     direkt unter den `SYS_*`-Konstanten ein `assert!` ergänzen — sonst können
     `xstd`/`xlibc` den Syscall nicht benutzen.
   - Im `match nr` in `dispatch()` einen Arm `SYS_NAME => sys_name(args[…]),`.
   - Die Handler-Funktion `fn sys_name(...) -> u64` schreiben. Gib bei Fehler
     `u64::MAX` zurück (Konvention). User-Puffer nur über `user_slice` /
     `user_slice_mut` anfassen (die validieren die Adresse).
2. **Gated?** Wenn der Syscall Autorität braucht, prüfe eine Capability über einen
   `crate::process::current_*`-Helper und gib bei Fehlen `u64::MAX` zurück mit
   `println!("[cap] DENY …")`. Vorbild: `sys_port_in`, `sys_frame_alloc`.
3. **`userland/init/src/main.rs`**: dieselbe Nummer als `const SYS_NAME: u64 = N;`
   und einen dünnen Wrapper `fn name(...) -> u64 { syscall3(SYS_NAME, …) }`.
4. **`docs/book/src/syscalls.md`**: eine Tabellenzeile ergänzen. Bei gated-Syscalls
   die "(13–16, 23)"-Liste erweitern.
5. **`docs/book/src/status.md`**: Syscall-Zähler hochsetzen ("24 Syscalls").
6. Bauen + testen (Abschnitt 3), dann dokumentieren (Rezept E).

### Rezept B — Einen neuen Capability-Typ verwenden/hinzufügen

Die Typen stehen in **`libs/xabi/src/cap.rs`** (`enum CapType`, von Kernel und
Userland geteilt). Mehrere sind schon reserviert, aber noch ungenutzt
(`PageTable`, `Thread`, `VSpace`, `IrqHandler`). Um einen zu aktivieren:
- In **`kernel/src/cap.rs`** einen Konstruktor `CapEntry::xyz(...)` ergänzen
  (Vorbild: `CapEntry::frame` — `object`/`badge` belegen). Ggf. `describe()`
  anpassen, wenn die Felder anders gedeutet werden müssen.
- In **`process.rs`** einen `current_xyz_cap(slot)`-Helper, der prüft, dass die Cap
  im Slot wirklich diesen Typ hat (Vorbild: `current_frame_cap`).
- Im Syscall-Handler diesen Helper benutzen.

### Rezept C — Dem Datei-Service einen neuen Befehl (Op) geben

In `userland/init/src/main.rs`:
- Eine `const OP_NAME: u64 = N;` neben den anderen Ops definieren.
- In `serve_one()` (für einfache `u64→u64`-Antworten) einen `match`-Arm, ODER —
  wenn die Antwort eine **Capability granten** muss — den Fall direkt in
  `file_service()` behandeln (Vorbild: `OP_READFILE`, das eine Frame-Cap grantet).
- Im Client (`file_client()`) die Anfrage stellen. Für Cap-Empfang `ipc_recv` mit
  einem Ziel-Slot aufrufen (Vorbild: `SHM_FRAME_SLOT`).

### Rezept D — Den TCP/IP-Stack erweitern

Alles im `// --- virtio-net …`-Block in `init/src/main.rs`. Es gibt **keine neuen
Syscalls** dafür — der Stack baut nur auf `PCI/PORT/DMA`. Tests laufen offline über
QEMUs SLIRP (`-netdev user`): ARP/ICMP/DHCP werden lokal beantwortet, TCP über
`guestfwd` (siehe `xtask/src/main.rs`). Wenn du z. B. UDP-Empfang willst: am
Vorbild `net_dhcp`/`net_tcp_echo` orientieren, RX-Ring per `net_rx_wait` pollen.

### Rezept E — Ein History-Protokoll schreiben (Pflicht pro Schritt)

Datei: `docs/history/0.X_KapitelName/0.X.Y_SchrittName.txt` (rein ASCII/UTF-8,
deutsch). Struktur (kopiere das letzte Protokoll als Vorlage, z. B.
`0.22_GeteilterSpeicher/0.22.0_…txt`):
```
==========...==========
0.X.Y — TITEL IN GROSSBUCHSTABEN
==========...==========

Zeitraum:   <Datum, heute via dem currentDate-Kontext>
Ergebnis:   <2–6 Zeilen: was kann das System jetzt, das es vorher nicht konnte>

--- WARUM DIESES PRIMITIV ---        (Motivation, universell begründet)
--- DER MECHANISMUS ---              (welche Datei macht was, knappe Code-Skizze)
--- DER BEWEIS (cargo xtask run --test) ---   (echte Ausgabe-Zeilen einkleben)
--- GRENZEN ---                      (ehrlich: was fehlt noch)
--- BETEILIGTE DATEIEN ---           (Liste Datei -> Änderung)
```
Danach: neues Kapitel auch in `docs/book/src/status.md` als Phasen-Zeile ergänzen.
**Und:** `KERNEL_VERSION` in `kernel/src/syscall.rs` auf die neue Phase setzen —
`SYSINFO_STR(0)` und `uname()` melden sie (in 0.32 vergessen, s. 0.33.0).

---

### Rezept F — Ein Modul kern-fähig machen (Stellung `kern`, seit 0.56)

Vorbild: der Namensdienst (`servers/names`).

1. **Bibliothek + Programm:** die Server-Logik nach `src/lib.rs` als
   `pub fn serve() -> !` (`#![no_std]`, nur `xstd`), `src/main.rs` ruft nur
   noch `serve()` und hat den `panic_handler`. In `Cargo.toml` ein `[lib]`.
2. **Kernel:** in `kernel/Cargo.toml` die optionale Abhängigkeit und das
   Feature `mod-<name> = ["dep:<crate>", "xabi/kcall"]`; in
   `kernel/src/kmod.rs` einen `Builtin` in `BUILTINS` (Name, Image-Name,
   `serve`) mit `#[cfg(feature = "mod-<name>")]`.
3. **xtask:** in `xtask/src/module.rs` `Kern` zu den Stellungen des Moduls;
   in `build_iso` das Image nur bei `Pos::Prozess` auf die ISO legen.
4. **Was ein Kern-Modul darf:** es läuft unter der Kernel-Sperre, mit
   gesperrten Interrupts, ohne Verdrängung — es muss blockieren oder
   `YIELD` rufen. Kein Gleitkomma (Kernel-Target, Arm soft-float), kein
   eigener `global_allocator`, kein `SBRK`/User-Heap. Was es heute (noch)
   nicht kann: `MAP_FRAME`/`DMA_ALLOC` sinnvoll nutzen (die Abbildung landet
   in seinem leeren Adressraum), `THREAD_CREATE`. Wer einen Treiber
   kern-fähig macht, muss das zuerst lösen.
5. Testen mit `--modul <name>=kern` auf beiden Architekturen und mit
   `XERNEL_CPUS=4`; Gegenprobe.

---

## 6. Roadmap als mundgerechte Tickets

Geordnet nach Hebel. Jedes ist ein abgeschlossenes Stück mit klarem Abnahmetest.
Die schweren *Konzepte* sind erledigt; das hier ist überwiegend Muster-Arbeit.

| # | Ticket | Schwierigkeit | Dateien | Fertig, wenn … |
|---|--------|---------------|---------|----------------|
| ~~1~~ | ~~Netz-Service-Prozess~~ **ERLEDIGT (0.42.0)**: `servers/netstack` als eigenes Image | — | — | — |
| ~~2~~ | ~~Socket-Protokoll~~ **ERLEDIGT (0.42.0, 0.49.0)**: `xstd::net` + xlibc-Sockets, seit 0.49 `listen/accept`, UDP, DNS (`getaddrinfo`). Offen: `poll` auf Sockets, IPv6 | — | — | — |
| 3 | **Readiness-Set**: bei vielen Sockets eine Bitmaske im Notification-Wort ODER ein Shared-Memory-Ready-Ring; ein `WAIT` deckt N Sockets ab | hoch | syscall.rs, init/main.rs | `WAIT` liefert, welche von mehreren Verbindungen lesbar sind |
| ~~4~~ | ~~Echte Wait-Queues statt busy-yield~~ **ERLEDIGT (0.23.0)**: `Blocked`-State + `block_on`/`wake`, `RECV`/`WAIT` schlafen wirklich | — | — | — |
| 5 | **Server-Crates füllen**: Datei-Service nach `servers/vfs`, Netz nach `servers/netstack` ziehen. Mehrere Images gehen seit 0.30 (`SPAWN(1)` lädt `libctest.elf`); es fehlt ein Namens-Lookup für Images | mittel | servers/*, xtask, process.rs | ein Server läuft als eigenes Image und bedient init |
| 9 | **xlibc ausbauen**: `open/read/close` über einen Datei-Server mit fd-Protokoll, argv seit 0.44 (printf-Gleitkomma seit 0.37) | mittel | libs/xlibc, servers/vfs | ein C-Programm liest eine Datei aus XernelFS per `fopen` |
| 6 | **Cap-Revocation + Unmap**: Freigabe beim Tod und bei der letzten Cap läuft seit 0.40; es fehlen ein echtes Revoke (fremde Kopien zurücknehmen) und `UNMAP` (geteilte VAs freigeben) | hoch (Kernel) | syscall.rs, cap.rs, paging | ein zurückgenommener Frame ist bei keinem Halter mehr mappbar |
| 7 | **`SPAWN` ausbauen**: Eltern/Kind, `wait`/Exit-Status, Caps gezielt mitgeben | mittel | process.rs, syscall.rs | Root erfährt den Exit-Code eines Kindes |
| ~~8~~ | ~~Andere Arch~~ **AArch64 ERLEDIGT (0.39.0)**: voller Boot-Test auf QEMU `virt`. Offen: Device Tree statt fester `virt`-Adressen, RISC-V | — | — | — |

**Wenn du dir unsicher bist, welches Ticket:** nimm das oberste, das noch nicht
erledigt ist (prüfe `status.md` und `history/`).

---

## 7. PII-/Secret-Scan vor jedem Push (Pflicht)

Bevor du `git push` aufrufst, suche das gesamte zu pushende Material nach den
folgenden **Kategorien**. Die konkreten persönlichen Werte (Maintainer-Name,
-E-Mail, -Hostname) bekommst du aus deinem Sitzungs-Kontext/Gedächtnis — schreibe
sie NICHT in committete Dateien (auch nicht in dieses Dokument):
- die persönliche **E-Mail** des Maintainers
- absolute **Home-Pfade** (`/Users/<user>/…`, `/home/<user>/…`)
- der **Hostname** des Maintainer-Rechners
- der **Nachname** des Maintainers (war schon einmal in `Cargo.toml` geleakt →
  behoben; nur der Vorname „Noah" ist als `authors`-Eintrag ok)
- Secrets/Keys: `ghp_`, `gho_`, `-----BEGIN … PRIVATE KEY-----`, „password",
  „api_key", Tokens
- Müll-/Artefaktdateien, die nicht ins Repo gehören (`qemu.log`, `*.iso`,
  `target/`, lokale Logs).

Such-Befehl: die generischen Muster direkt, die persönlichen Identifikatoren als
Shell-Variablen ergänzen (so steht der Klartext nie in der History):
```sh
EMAIL='…'; LASTNAME='…'; HOST='…'   # aus deinem Kontext füllen, nicht committen
git grep -nE "/Users/|/home/|ghp_|gho_|PRIVATE KEY|password|api_key|$EMAIL|$LASTNAME|$HOST" \
  -- . ':!*.lock'
```
Findet der Scan etwas, das nicht gepusht werden darf → **vor** dem Commit
bereinigen (oder die Datei in `.gitignore`/aus dem Commit nehmen). Im Zweifel:
nicht pushen, melden.

> Hinweis: `Xernel/qemu.log` und `*.iso` sind lokale Artefakte — niemals
> committen.

---

## 8. Fallen, die uns schon gebissen haben

- **`print_hex(v, digits)`** in `init` druckt genau `digits` *Nibbles* (Hex-
  Stellen), die niedrigsten. Für eine 32-bit-Adresse brauchst du `8`, nicht `1` —
  sonst siehst du fälschlich `0`.
- **`SEND` kopiert die Capability** (der Sender behält sie). Darum kann der
  Datei-Service dieselbe Frame-Cap an viele Clients granten. `RECV`/`current_cap_
  install` schlägt fehl, wenn der Ziel-Slot belegt ist — Caps werden nie still
  überschrieben.
- **Untyped-Budget** (pid 0: 16 MiB seit 0.51, davor 4 MiB) deckt DMA, `FRAME_ALLOC` und
  Kernel-Stacks (SPAWN/THREAD_CREATE) zusammen ab. Wer zu viel allokiert, bekommt `[cap] DENY … budget exhausted`.
  Die Dienste bekommen ihren Teil per `UNTYPED_SPLIT` (vfs 96 KiB, blk 56 KiB,
  net 384 KiB seit 0.50, gpu 4,5 MiB seit 0.51, snd 192 KiB seit 0.52). Ein einzelner DMA-Puffer über 1 MiB wird unabhängig vom
  Budget verweigert (Prüfung in `cap_demo`).
- **Blockieren ist echt (seit 0.23.0).** `RECV`/`WAIT` parken den Prozess
  (`State::Blocked`) und kehren erst zurück, wenn ein `wake` ihn weckt — `SEND`
  ruft `wake(Endpoint(id))`, `SIGNAL` ruft `wake(Notification(id))`. **Folge:**
  Wer einen neuen blockierenden Pfad baut, MUSS auf der Gegenseite ein `wake` mit
  exakt demselben `BlockReason` auslösen, sonst hängt der Warter für immer. Der
  Warter prüft seine Bedingung nach dem Aufwachen immer neu (Schleife um
  `block_on`). Reihenfolge weiter beachten: ein Service muss seine Ressourcen
  anlegen, *bevor* der Client sie anfragt.
- **Untyped wird nie kopiert (seit 0.34).** `SEND` lehnt Untyped ab, `CAP_GRANT`
  *verschiebt* es. Budget weitergeben = `UNTYPED_SPLIT` in einen freien Slot,
  dann diesen Slot granten. Konvention für Kinder: Slot 6 = Namensdienst-Cap,
  Slot 7 = Budget.
- **Kernel-Heap wächst (seit 0.43)**, bis 0.42 war er fest 1 MiB. Jeder
  lebende Prozess/Thread kostet 32 KiB Kernel-Stack — und seit 0.43 seinen
  Erzeuger 32 KiB **Untyped-Budget** (`KSTACK_COST`). Wer ein Kind startet,
  das selbst Kinder oder Threads startet, muss ihm Budget mitgeben (libctest
  512 KiB, der Demo-Client 128 KiB). Kernel-Allokationen, die ein Nutzer
  auslösen kann, fallibel machen (`try_reserve`) statt `vec![..]` — ein voller
  Speicher darf nur den Aufruf scheitern lassen, nie den Kernel.
- **Ein gestarteter Server muss im Test wieder enden** (KILL + WAIT_PID im
  Root), sonst hängt der Boot-Test statt rot zu werden.
- **Threads teilen den Zustand des Führers (seit 0.36).** Caps, Heap,
  Umgebung, Log und Fehlerkanal liegen am Gruppenführer (`tgid`); im Kernel
  immer `s.procs[s.lead()]` statt `s.procs[s.current]` für diese Felder.
- **Nie im Kernel im Kreis warten.** Syscalls laufen mit gesperrten
  Interrupts; eine Yield-Schleife im Kernel hält den Timer an und damit die Uhr
  und jedes Zeitlimit (so geschehen mit `WAIT_PID` bis 0.36). Warten heißt:
  `block_on` mit eigenem `BlockReason` und ein passendes Wecken.
- **Warten mit Zeitlimit (seit 0.37):** `process::set_deadline(Some(t))`
  vor der `block_on`-Schleife, `deadline_passed()` darin prüfen, und auf
  JEDEM Rückweg `set_deadline(None)` — sonst weckt eine alte Deadline den
  Thread später in einem fremden Warten. Vorbild: `sys_recv_timeout`.
- **Endpunkte sterben mit ihrem Erzeuger (seit 0.38).** Wer einen Endpunkt
  für einen anderen Prozess bedienen lässt, muss bedenken: endet der
  Erzeuger, ist der Endpunkt tot, egal wer ihn sonst hält. Prozess-Ende
  läuft immer über `on_group_death` (EXIT, Absturz, KILL) — neue Pfade, die
  einen Prozess beenden, müssen es auch aufrufen.
- **Aufräumen (seit 0.40) — neue Ressourcen müssen mitmachen.** Wer etwas
  Neues einem Prozess gibt, muss sagen, wann es zurückkommt:
  - User-Seiten, die der Adressraum *besitzt*, nur über `vspace_alloc_map`
    anlegen (setzt das OWNED-Bit; `vspace_destroy` gibt genau diese frei).
    `vspace_map`/`map_user` sind *geliehen* und werden nie freigegeben.
  - Endpoint-/Notification-Caps tragen ein **Handle** (Platz | Generation
    << 32), nie einen nackten Index. Immer über die Modul-Funktionen gehen,
    die die Generation prüfen.
  - Jeder Pfad, auf dem eine Cap verschwindet (gelöscht, beim Empfang
    verworfen, Nachricht verworfen), ruft `process::cap_dropped` — sonst
    bleibt ein Frame-Objekt für immer liegen.
  - Wer Budget verbraucht, registriert den Zahler (Vorbild: `frame_ref::
    register(.., getpid())`), damit die Kosten beim Freigeben zurückfließen.
  - Abgebaut wird erst, wenn der Adressraum nicht aktiv ist: `process::reap()`
    läuft in spawn, wait_pid und kill. Der Boot-Test vergleicht SYSINFO 1, 6–10 (der Heap-Check seit 0.43 auch 11)
    vor und nach 300 Kindern; ein Leck macht ihn rot.
- **Treiber bekommen nur ihre Ports (seit 0.41):** nie Slot 0 (das ganze
  I/O-Fenster) weitergeben, sondern per `IOPORT_DERIVE` die Register des
  Geräts ableiten. Auf Arm vergibt die Firmware I/O-Adressen ab **0x0000** —
  Port 0 ist dort ein gültiges Gerät, kein „nicht belegt“.
- **Moderne virtio-Geräte (seit 0.51):** virtio-gpu (und virtio-sound)
  haben keine I/O-Ports, nur ein Register-BAR. Der Elternprozess leitet
  dafür per `IOMEM_DERIVE` eine `IoMem`-Cap ab (`xdriver::virtio::
  register_window` sagt welche), der Treiber benutzt `xdriver::virtio::
  Transport`. Nur die virtio-Capabilities 1–4 auswerten (Typ 5 zeigt auf
  ein BAR, das es nicht geben muss). Der Treiber schaltet sein Gerät per
  `PCI_COMMAND` ein (Bus-Master). **Achtung:** QEMU lässt virtio-DMA auch
  ohne Bus-Master-Bit durch — ein Test, der nur „DMA klappt“ prüft,
  beweist das Bit nicht; init liest darum das Befehlsregister zurück.
  Einen neuen modernen virtio-Treiber startet init über
  `modern_driver_start` (Gerätenummer, Image, Name, Budget).
  `Queue::submit`/`poll` erlauben mehrere Anfragen gleichzeitig
  (`submit_wait` nur für Queues mit einer Anfrage zur Zeit).
- **Treiber-Interrupts (seit 0.53):** ein Treiber wartet mit
  `xdriver::irq::Waiter` (Notification + `IRQ_ATTACH`, nach dem Aufwachen
  Status lesen, dann `IRQ_ACK`) — ohne Interrupt fragt derselbe Waiter ab.
  Jede Queue, die abgefragt wird, MUSS `VRING_AVAIL_F_NO_INTERRUPT` setzen
  (`Queue::set_interrupts(false)`): PCI-Leitungen sind geteilt und
  pegelgesteuert; ein Gerät, dessen ISR nie gelesen wird, hält die Leitung
  hoch und flutet jeden anderen Treiber darauf. Die Zuordnung Platz →
  Leitung ist fest für QEMU: x86 `q35` PIRQ E–H = GSI 20–23 (`4 + (Platz +
  Pin − 1) % 4`, NICHT A–D — das war der erste Irrtum), Arm `virt` SPI 3–6.
  Der Hardware-Handler läuft ohne Kernel-Sperre: er maskiert nur und merkt
  vor; `irq::deliver` stellt unter der Sperre zu (in `preempt` und in
  `cpu_loop`). Wer einen neuen Weg in den Leerlauf oder aus dem
  User-Mode baut, muss `deliver` dort auch rufen.
  **Interrupt und Anfragen zusammen (seit 0.54, Vorbild netstack):** den
  Dienst-Endpunkt per `ipc::bind` mit einem anderen Bit an
  `Waiter::notification()` hängen; die Schleife nimmt erst eine Anfrage
  mit Zeitlimit 0, und nur wenn keine da ist, schläft sie per
  `Waiter::wait` bis zum nächsten fälligen Timer. Wer pro Runde nur einen
  Teil des Empfangsrings abholt, darf danach NICHT schlafen — der
  Interrupt für den Rest ist schon verbraucht.
- **Kern-Module (seit 0.56):** der Kernel vertraut den Zeigern eines
  Kern-Moduls (`kmod::active()` in `user_slice`/`user_slice_mut`). Neue
  Syscalls, die Zeiger anders prüfen (direkt gegen `USER_ADDR_MAX` oder
  `user_range_ok`), müssen das auch tun, sonst scheitert der Syscall im
  Kern-Modul. Ein Kern-Modul ist ein Eintrag in der Prozess-Tabelle mit
  `kmod = true`; `activate` setzt den Merker pro CPU. Es hält die
  Kernel-Sperre durchgehend — wer es zu einem langen Rechner macht, hält
  alle anderen CPUs aus dem Kern. Ein `panic` darin ist ein Kernel-Panic.
- **Warten heißt: auf ein Ereignis oder nach Uhr, nie Versuche zählen
  (seit 0.57).** `for _ in 0..1000 { lookup; yield }` war unter hvf mit
  gefülltem `/data` zu kurz (Boot schlug fehl). Auf einen Dienst wartet man
  mit Namensdienst-`AWAIT` (`names_await` in init, `xstd::names::
  await_name`, `xernel_name_await`), auf ein Gerät mit
  `xdriver::virtio::spin_until(SPIN_LIMIT_NS, ..)`, sonst mit einer
  Frist aus `monotonic_ns`. Die Daten-Platte ist seit 0.57 16 MiB groß;
  xtask legt zwischen den Starts Ballast hinein (`add_ballast`, Format wie
  `simulate_torn_commit`), libctest prüft ihn.
- **Netz-Sockets freigeben (seit 0.57.1):** jeder Weg, der einen
  Socket-Zustand ändert (Segment, `close`, `shutdown`), muss danach
  `finish_if_done` fragen — ein Socket, auf den kein Segment mehr kommt,
  wird sonst nur vom Timer abgeräumt, und 40 Plätze sind bei kurzen
  Verbindungen in Millisekunden voll. Die Prüfung im Boot-Test: libctest
  „danach 40 Sockets frei“. Zeitmessungen taugen dort nicht als Beweis:
  `net_drop=7` verliert auch auf Loopback jedes 7. Datensegment (RTO 400 ms).
- **Arm-Leerlauf und Ende (seit 0.57):** Test-Ende per PSCI
  `SYSTEM_OFF` (`hvc`, QEMU `virt`), nicht Semihosting (gibt es unter
  hvf/KVM nicht); xtask verlangt darum `[xernel] boot-test: ok` in der
  Ausgabe. `idle_once` prüft vor `wfi`, ob der virtuelle Timer schon
  abgelaufen ist (unter hvf ging dessen Interrupt verloren, `wfi` kehrte
  sofort zurück, ein Host-Kern lief auf 100 %). Wer den Leerlauf ändert,
  misst die Host-CPU unter `--kvm` (hvf) nach. Wer das System beendet,
  gibt vorher die Kernel-Sperre frei (`process::stop_cpu`).
- **Ausgabe, die xtask prüft, in EINEM Schreibaufruf** (`print_line` in
  init): mehrere `print` hintereinander werden von anderen Prozessen
  zerteilt, die Zeile ist dann nicht zu finden (so geschehen in 0.56).
- **Der Go-Port (seit 0.55) ist ein Patch, kein Baum im Repo.** Ändern:
  Go-1.27.3-Quellen nach `target/go-dev` kopieren, dort `git init` +
  Commit, `patch -p1 < ports/go/go1.27.3-xernel.patch`, ändern, mit
  `src/make.bash` bauen und testen, dann `git add -A src && git diff
  --cached -- src > ports/go/go1.27.3-xernel.patch`. NICHT `git add -A`
  über `bin/`/`pkg/` und keine von `make.bash` erzeugten Dateien
  (`zdefaultcc.go`) mit in den Patch nehmen; neue Go-Dateien mit `gofmt`.
  xtask merkt einen geänderten Patch am Hash und baut `target/go` neu.
  Was die Go-Laufzeit von Xernel voraussetzt — wer das ändert, bricht Go:
  `THREAD_CREATE` mit `arg` im ersten Register, `SET_TLS` (x86: `fs`, Go
  liest `-8(fs)`), `WAIT_ON`/`WAKE`, `SBRK` ab `HEAP_START` bis `HEAP_MAX`
  (Go-Heap höchstens so groß), der Startblock von `SPAWN_ENV` (env, leerer
  Eintrag, Argumente), der Heap unter 4 GiB (Go rechnet mit 32
  Adressbits), SSE-Sicherung bei jedem Wechsel (x86), `CNTVCT_EL0`/
  `CNTFRQ_EL0` lesbar im User-Mode (Arm). Programme liegen ab 1 GiB.
- **Ton-Test ist sample-genau (seit 0.52):** xtask vergleicht die
  WAV-Aufnahme Sample für Sample mit dem Testton aus init (`snd_demo`,
  440/880 Hz, Amplitude 16384). Wer den Testton ändert, ändert
  `check_audio` mit. Eine Prüfung nur auf Frequenz/Pegel/Länge reichte
  NICHT: eine verlorene Periode wird ohne Lücke zusammengeklebt und fiel
  nicht auf.
- **Netz-Test mit Paketverlust (seit 0.42, nur im Test seit 0.50.1):**
  `xtask --test` setzt die Kernel-Kommandozeile `net_drop=7`; init liest sie
  (`SYSINFO_STR(2)`) und startet den Netz-Server dann mit
  `XERNEL_NET_DROP=7` — jedes 7. TCP-Datensegment geht in beide
  Richtungen verloren. xtask verlangt die Zeile „Fehlerinjektion: jedes 7.“
  in der Ausgabe. Bis 0.50.0 lief die Injektion bei JEDEM Boot — echte
  Verbindungen stockten. Test-Schalter gehören auf die Kommandozeile, nie
  fest in init. Ein TCP-Test, der nur ohne Verlust grün ist, beweist
  nichts über Neuübertragung. Fehlerinjektion so bauen, dass sie nicht
  periodisch mit dem Protokoll schwingt (Go-Back-N mit 7 Segmenten traf
  sonst jedes Mal dasselbe Loch).
- **Netz-Sitzungen sind Gruppen (seit 0.49).** Sockets gehören der Gruppe
  (dem Prozess), nicht der Sitzung; die Antwort eines wartenden Aufrufs
  landet im Frame der Sitzung, die ihn gestellt hat (`Pend.sess`). Eine
  Sitzung trägt höchstens einen Aufruf zur Zeit — xlibc nimmt darum für
  jeden Aufruf eine freie Sitzung aus seinem Pool. Sitzungs-Badges tragen eine Generation
  (`gen << 8 | slot`); ein beendetes Sitzungs-Cap wird abgewiesen. xlibcs
  `_Exit` schickt `OP_GROUP_CLOSE`; wer am Server vorbei endet (Absturz,
  KILL), wird seit 0.50 über sein Lebenszeichen erkannt. Loopback-Tests (127.0.0.1) sind
  deterministisch, SLIRP-DNS nicht: DNS-Tests laufen gegen einen eigenen
  UDP-Server und `XERNEL_DNS`.
- **Lebenszeichen (seit 0.50):** ein Server, der pro Client etwas
  festhält, lässt sich beim Öffnen ein `Token` geben (`ipc::token_new` /
  `xernel_token_new`, kostenlos) und fragt periodisch `token_alive`. Nie
  einem Server ein `Process`-Cap des Clients geben — das wäre KILL-Recht.
- **Format der Daten-Platte** steht zweimal: `servers/vfs/src/store.rs` und
  `simulate_torn_commit` in xtask. Wer das eine ändert, ändert das andere.
- **`SEND` kann blockieren (seit 0.46).** Ein Endpoint hält höchstens 64
  gesendete Nachrichten; danach wartet `SEND`, bis jemand empfängt. Wer an
  sich selbst oder in einer Schleife ohne Empfänger sendet, hängt — dafür
  gibt es `SEND_TIMEOUT` (0 = nur versuchen). Wer Nachrichten aus einer
  Warteschlange nimmt, geht über `endpoint::try_recv` (weckt die Sender);
  Kernel-Meldungen über `endpoint::send` (ohne Grenze).
- **Nachricht eingereiht → `endpoint::arrived(id)`** statt nur
  `wake(Endpoint)`: nur so wird eine per `EP_BIND` gebundene Notification
  signalisiert.
- **Hängende Tests:** `--test` bricht nach 300 s ab (`XERNEL_TEST_TIMEOUT=<s>`)
  und meldet `FAILED (timeout …)`. Zum Eingrenzen Prüfungen kurz einzeln
  ausgeben lassen.
- **Architektur-Annahmen in Tests (seit 0.39):** Prüfungen dürfen keine
  x86-Konstanten fest erwarten (Port 0x70, Vektor 14, `rsp % 16 == 8`). Die
  ABI-Unterschiede stehen in `xabi` (`ENTRY_SP_MOD16`) bzw. in
  `<xernel/fault.h>` (`XERNEL_VECTOR_PAGE_FAULT`); portabel ist `kind`.
  In C ist `char` auf AArch64 **vorzeichenlos**.
- **Arm-Kernel ist soft-float, Arm-Userland hard-float.** Der Kernel darf
  keine FP-Register anfassen (Target `aarch64-xernel.json` verbietet es);
  `trap::switch` sichert q0–q31/FPCR/FPSR des Userlands. Neuer Code, der
  den Kontext wechselt, muss das auch tun.
- **Code-Seiten auf Arm:** wer Code in User-Seiten schreibt, muss danach den
  I-Cache synchronisieren (`vspace_map` mit `executable` tut das).
- **Mehrere Kerne (seit 0.48) — die große Kernel-Sperre.** Kernel-Code
  läuft nur unter `smp::bkl_lock()`. Wer einen NEUEN Weg aus dem User-Mode
  in den Kernel baut (Trap, Interrupt, der Kernel-Zustand anfasst), nimmt
  die Sperre am Eingang und gibt sie vor der Rückkehr über
  `process::leave_kernel()` zurück; wer im Kernel auf etwas warten will,
  nie mit gehaltener Sperre schlafen — `block_on` bzw.
  `smp::idle_unlocked()`. Daten pro CPU indexiert `arch::cpu_id()`;
  `s.cur()` ist der Prozess *dieser* CPU (es gibt kein `s.current` mehr).
  Ein Prozess, der irgendwo läuft (`s.running(i)`), wird nirgends sonst
  gewählt, sein Stack und Adressraum nie abgebaut. Wer etwas lauffähig
  macht, ohne `wake` zu benutzen, ruft `smp::kick()` (sonst wartet ein
  schlafender Kern bis zum nächsten Tick). Tests, die auf Reihenfolge
  zwischen Prozessen bauen ("das Kind ist sicher schon fertig"), sind mit
  mehreren Kernen falsch — auf das Ergebnis warten, nicht auf die Zeit.
  `XERNEL_CPUS=<n>` startet QEMU mit n Kernen (Standard 2).
  **GS auf x86 (seit 0.50):** die GS-MSRs gehören der CPU, nicht dem
  Prozess. Jeder im Kernel geparkte Kontext endet mit `swapgs` und braucht
  beim Fortsetzen den Zustand „im Kernel“ auf der CPU, auf der er
  weiterläuft — `arch::switch_context` erzwingt ihn. Wer einen anderen Weg
  baut, einen Kontext fortzusetzen, muss das auch tun (sonst `#PF` an 0x8
  in Ring 0, nur sporadisch und nur mit mehreren Kernen). Teste SMP-
  Änderungen mit `XERNEL_CPUS=4` mehrmals.
- **Arbeitsverzeichnis driftet** nach `git`-Befehlen zur Repo-Wurzel → Cargo
  findet `Cargo.toml` nicht. Immer mit `cd <repo>/Xernel &&` absichern.
- **Versionsnummern divergieren:** GitHub-Release-Versionen ≠ interne Phasen-
  nummern. Phasen laufen 0.X.Y im `history/`; Releases bündeln mehrere Phasen.

---

## 9. Haltung gegenüber externem Druck

Externe „Kunden" schicken manchmal Ultimaten („liefert X in
1 Stunde oder wir wechseln zu Linux"). Lass dich davon **nicht** zu Abkürzungen
treiben. Richtig ist:
1. Die *allgemeine* Form des Wunsches bauen (universelles Primitiv, nicht den
   Spezialfall).
2. Ehrlich kommunizieren: was *läuft* (im Test grün) vs. was *produktionsreif*
   ist (Retransmit, Fenster, Skalierung …).
3. Niemals die goldenen Regeln (Abschnitt 1) für eine Deadline brechen.

Das ist Xernels eigentlicher Wert: ein *sauberes, universelles* Fundament. Tempo
ist zweitrangig gegenüber Korrektheit und Ehrlichkeit.
