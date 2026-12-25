# Status & Entwicklungsstand

Stand: 2026-12-02. Alles Folgende ist in QEMU verifiziert (`cargo xtask run --test`
→ `boot-test PASSED`; seit 0.30 heißt das: alle Prozesse haben geendet **und**
der Root hat mit Exit-Code 0 bestätigt, dass seine Selbstprüfungen bestanden).

## Was funktioniert

- **Zwei Architekturen (seit 0.39):** x86_64 (QEMU q35, BIOS+UEFI) und
  **AArch64** (QEMU `virt`, Cortex-A72, GICv3, UEFI). Derselbe Boot-Test —
  Treiber, Dateisystem, Netz mit TCP, Dienste, Threads, libctest 157/157 —
  läuft auf beiden grün: `cargo xtask run --test` bzw. `--arch aarch64 --test`.
- **Boot:** Limine, höhere Hälfte, serielle Konsole (x86: COM1, Arm: PL011).
- **Speicher:** Frame-Allocator aus der Limine-Memory-Map, 4-Level-Paging über
  die HHDM, Kernel-Heap.
- **Interrupts:** GDT/TSS (IST-Stacks), IDT mit allen CPU-Exceptions, LAPIC,
  PIC abgeschaltet, periodischer LAPIC-Timer.
- **Fehlerisolation (seit 0.27):** eine CPU-Exception aus Ring 3 tötet **nur den
  auslösenden Prozess** (Exit-Code `EXIT_FAULT` = 256, abholbar per `WAIT_PID`);
  der Kernel läuft weiter. Eine Exception aus Ring 0 panict weiterhin — dort ist
  nichts Sicheres mehr übrig. Ebenso wird jeder User-Zeiger in einem Syscall
  gegen die Page-Tables geprüft, nicht nur gegen einen Adressbereich: ein
  ungemappter Zeiger liefert einen Fehlercode, statt den Kernel in Ring 0
  faulten zu lassen. Beweis: ein Kind liest absichtlich von einer ungemappten
  Adresse, stirbt allein — und der TCP-Test danach läuft unverändert durch.
- **SSE/FPU** für Ring 3 aktiviert.
- **Multitasking-Kern:** Context-Switch, kooperativer Scheduler, In-Kernel-IPC
  (Demo: zwei Threads tauschen Nachrichten).
- **Capabilities:** CNode/CapEntry pro Prozess; **alle drei autoritäts-
  gewährenden Treiber-Primitive sind cap-gated** — Port-I/O an eine `IoPort`-,
  MMIO-Mapping (`IOMAP`) an eine `IoMem`- und DMA (`DMA_ALLOC`) an ein
  verbrauchbares `Untyped`-Budget gebunden. Keine ambiente Hardware-Autorität
  mehr (der virtio-Treiber darf seine Ports, seine BAR und sein DMA-Budget; ein
  System-Port wie CMOS, das Mappen von echtem RAM und unbegrenzte DMA-Allokation
  werden verweigert). Ein Prozess kann seine **eigene** Capability-Tabelle per
  `CAP_IDENTIFY` aufzählen (keine globale Sicht).
- **Prozesse sind Capabilities (seit 0.28):** `SPAWN`/`SPAWN_ENV` geben dem
  Elternprozess eine **`Process`-Capability** für das Kind zurück. `KILL`,
  `WAIT_PID`, `GET_STATUS`, `LOG_READ` und `CAP_GRANT` nehmen einen Cap-Slot,
  keine PID — aus einer erratenen Zahl entsteht keine Autorität mehr. Mit
  `CAP_GRANT` legt ein Elternprozess einem Kind gezielt Rechte in die CSpace,
  **bevor** es das erste Mal läuft; das ist die Antwort darauf, dass ein frisch
  gespawntes Programm sonst nur das geteilte Endpoint-Paar besitzt und weder
  Datei noch Socket öffnen könnte.
- **User-Space:** Ring-3-Übergang via `syscall`/`sysret`, ELF-Loader (lädt ein
  Programm als Limine-Modul), 70 Syscalls (siehe [Syscall-ABI](syscalls.md)).
- **Mehrere Prozesse** mit isolierten Adressräumen (eigene Page-Tables),
  **preemptiv** verzahnt (timer-getrieben) — plus kooperatives `YIELD`.
- **Echtes Blockieren (Wait-Queues):** ein Prozess, der auf eine Nachricht
  (`RECV`) oder ein Signal (`WAIT`) wartet, geht in einen echten `Blocked`-
  Zustand über; der Scheduler überspringt ihn, bis ihn genau das passende
  Ereignis weckt (`SEND` an den Endpoint, `SIGNAL` an die Notification). Kein
  Busy-Yield mehr — ein Warter verbrennt keine CPU.
- **Prozesse zur Laufzeit (`SPAWN`):** der Kernel bootet nur noch **einen**
  Prozess (den Root, pid 0); jeden weiteren erzeugt der Root selbst über
  `SYS_SPAWN` — wie ein echtes init. Der Neuling bekommt einen eigenen
  Adressraum, eigenen Heap und eine frisch gesäte Capability-Tabelle und wird
  vom Scheduler aufgenommen. Erst dadurch wird Xernel zum OS: ein Programm ruft
  ein anderes ins Leben.
- **Deployment-Unterstützung (SPAWN_ENV, GET_STATUS, GETENVP):** mit `SPAWN_ENV`
  überträgt der Elternprozess Environment-Variablen an ein Kind — der Block wird
  in den Kind-Adressraum an HEAP_START kopiert, `GETENVP` liefert Pointer und
  Länge. `GET_STATUS` fragt den Zustand eines Prozesses ab (running/exited/
  unknown) ohne Capability-Berechtigung. Das Fundament für Deployment-Dienste:
  PID-gesteuertes Verhalten eines Binaries.
- **Log-Streaming (LOG_READ):** jeder `WRITE`-Aufruf (fd 1 oder 2) wird
  zusätzlich in einen prozess-lokalen Ring-Buffer (64 KiB) gespiegelt. Ein
  beliebiger anderer Prozess kann diesen Puffer per `LOG_READ` auslesen und
  konsumieren — ohne Capability, ohne IPC-Verbindung. Nützlich für Debugging,
  Monitoring und Status-Abfragen zwischen Diensten und orchestrierendem Prozess.
- **Prozess beenden (KILL + WAIT_PID):** ein Prozess kann einen anderen per PID
  beenden — `KILL(pid, 15)` sendet SIGTERM (graceful), `KILL(pid, 9)` SIGKILL
  (hard). Der Zielprozess wird sofort als `Done` markiert mit dem entsprechenden
  Exit-Code. `WAIT_PID` blockiert (per Yield-Schleife) bis ein Kind beendet ist
  und liefert den Exit-Code zurück. PID 0 (Root) kann nicht getötet werden.
  Zusammen mit `GET_STATUS` bilden `KILL` + `WAIT_PID` das vollständige
  Lebenszyklus-Management für einen Orchestrator: Prozess starten (mit ENV),
  Status abfragen, beenden, Exit-Code abholen.
- **Tastatur:** PS/2 über IO-APIC, blockierendes und nicht-blockierendes Lesen.
- **Dynamischer Speicher:** wachsender User-Heap via `SBRK`.
- **Treiber im User-Space:** Kernel liefert nur Primitive (PCI-Config-Read,
  MMIO-Map, DMA-Alloc, Port-I/O). Ein **vollständiger virtio-blk-Treiber in
  Ring 3** richtet eine Virtqueue ein und bildet eine **Block-Schicht**, die
  beliebige Sektoren **liest und schreibt** (`blk_init`/`blk_rw`) — der Kernel
  kennt das Wort "virtio" nicht und braucht für das Schreiben keinen neuen Syscall.
- **Dateisystem (XernelFS):** ein kleines On-Disk-FS auf dem Block-Layer —
  Superblock, Verzeichnis (16 Dateien, flach), `format`/`create`/`read`/`list`.
  Formatiert die Disk, legt Dateien an und liest sie zurück — **komplett in
  Ring 3, ohne jede Kernel-Änderung**.
- **Inter-Prozess-IPC + Capability-Delegation (Endpoints):** zwei Prozesse
  tauschen über einen Endpoint Nachrichten aus (`SEND`/`RECV`), benannt nur über
  eine `Endpoint`-Capability. Eine Nachricht kann eine **Capability tragen**: der
  Root grantet dem Kind seine `IoPort`-Cap, woraufhin das Kind denselben Port
  lesen darf, der ihm vorher verweigert wurde — Autorität wandert explizit
  zwischen Prozessen.
- **Geteilter Speicher (Frame-Delegation):** ein Prozess allokiert eine
  physisch-zusammenhängende Seite gegen sein `Untyped`-Budget (`FRAME_ALLOC`),
  bekommt eine `Frame`-Capability und kann sie über einen Endpoint **granten**;
  der Empfänger mappt dieselbe physische Seite (`MAP_FRAME`) → **gemeinsamer
  Speicher über die Adressraumgrenze**. Beweis: der Datei-Service legt eine ganze
  Datei in eine geteilte Seite und reicht dem Client nur die Frame-Cap — der
  liest die Datei in **einem** Zug aus dem Speicher statt byteweise über IPC. Der
  Bulk-Datenpfad neben dem Nachrichten-Passing (Fundament für Socket-Puffer und
  Readiness-Ringe).
- **Datei-Service (erster Mikrokernel-Server):** das XernelFS läuft als
  **eigener Prozess**, der über ein Anfrage/Antwort-Endpoint-Paar bedient wird.
  Ein gespawnter Client **ohne jede Geräte-Capability** liest das komplette
  Dateisystem (Anzahl, Namen, Größen, Inhalte) — rein per IPC, während der
  Service die echte Disk-Arbeit macht. Die zentrale Mikrokernel-Eigenschaft
  sichtbar: ein Programm bekommt eine Leistung, ohne die Hardware-Autorität zu
  besitzen. Ganz ohne neuen Syscall — nur aus `SPAWN` + IPC + Capabilities.
- **Netzwerk (virtio-net im User-Space):** ein vollständiger NIC-Treiber in
  Ring 3 (zwei Virtqueues, RX + TX) plus ein wachsender TCP/IP-Stack — alles in
  einem Boot offline verifiziert: **DHCP** (UDP) holt eine IP, **ARP** löst das
  Gateway auf, **ICMP** pingt es, und eine echte **TCP**-Verbindung (Drei-Wege-
  Handshake, Datenstrom, Echo, FIN) zu einem Echo-Server steht. Wie der Block-
  Treiber komplett auf den Primitiven (PCI, Port-I/O, DMA) gebaut, **ohne neuen
  Syscall**. (Noch nicht produktionsreif: kein Retransmit/Fenster, kein
  passives Öffnen.)
- **Netzwerk-Service (Socket-API über IPC):** der Netz-Stack ist in PID 0
  extrahiert und wird über ein Anfrage/Antwort-Endpoint-Paar bedient
  (`OP_NET_CONNECT`/`SEND`/`RECV`/`CLOSE`, Bulk-Daten über die geteilte
  Frame-Seite aus 0.22, Bereitschaft über die Notification aus 0.21). Ein
  gespawnter Client **ohne jede Geräte-Capability** öffnet eine echte
  TCP-Verbindung (Handshake gegen den Echo-Server), sendet eine Nachricht und
  empfängt das Echo — rein per IPC, während der Service die NIC-Arbeit macht.
  Seit 0.24.0 verwaltet der Service **mehrere gleichzeitige Verbindungen**
  (`SOCK_MAX`=4): jeder Socket hat einen eigenen lokalen Port, eigenen TCP-
  Zustand und eigenen Shared Frame, das Protokoll trägt einen Socket-Index,
  und Empfangsframes werden per TCP-Zielport dem richtigen Socket zugeordnet.
  Beweis: ein Client öffnet zwei Verbindungen parallel und bekommt je das
  richtige Echo auf dem richtigen Socket zurück. Seit 0.25.0 gibt es das
  **Ready-Set** (Ticket #3, das select/epoll-Äquivalent): ein
  `OP_NET_GET_READY`-Aufruf liefert die Bitmaske aller Sockets mit
  gepufferten Daten, und der Service hebt pro Socket ein Bereitschafts-Bit
  auf der geteilten Notification — **ein `WAIT` meldet, welche von mehreren
  Verbindungen lesbar sind**. Eingehende Frames werden dabei per Socket
  gepuffert statt verworfen (Datenverlust über Socket-Grenzen hinweg ist
  ausgeschlossen), `RECV` bedient zuerst den gepufferten Bestand. Die
  nächsten Schritte sind ein Byte-Stream-Puffer/Ring pro Socket und die
  Aufspaltung des kombinierten Service-Hosts (FS+Net) in eigene Server-Crates
  (Ticket #5).

- **Threads (seit 0.36):** mehrere Threads pro Prozess (gemeinsamer
  Adressraum, Caps, Heap; eigener Kernel-Stack, eigene Register, eigener
  Thread-Zeiger), das futex-Primitiv `WAIT_ON`/`WAKE` mit Zeitlimit in ns.
  Darauf in xlibc: `pthread_create/join/detach`, Mutex (auch rekursiv),
  Condition Variables mit `timedwait`, `pthread_once`, Keys, `nanosleep`/
  `sleep`/`usleep`; `errno` pro Thread; Heap, Datei-Sitzung und Slot-Vergabe
  sind threadsicher. Ein hängender Boot-Test bricht nach 300 s mit `FAILED`
  ab (`XERNEL_TEST_TIMEOUT`).
- **Mehrere Kerne (seit 0.48):** alle CPUs der Maschine (bis 8) führen
  Prozesse aus — x86_64 und AArch64, im Test 2, mit `XERNEL_CPUS=4` auch
  4. Der Kernel bleibt einfach: eine große Kernel-Sperre (BKL) serialisiert
  Kernel-Code, User-Code läuft echt parallel. Jede CPU hat ihren eigenen
  Timer, Leerlauf-Kontext und (x86) GDT/TSS/GS-Bereich; ein Weck-IPI holt
  schlafende Kerne, sobald Arbeit da ist. Zwei Threads spielen Ping-Pong
  über geteilten Speicher in ~0,2 ms für 200 Runden (auf einer CPU: 6 s).
  Die x86-Uhr läuft dafür über den TSC (eine Uhr für alle Kerne), der
  Kontextwechsel sichert jetzt auch x87/SSE (`FXSAVE`).
- **Rückstau beim Senden (seit 0.46):** eine Endpoint-Warteschlange hält
  höchstens 64 gesendete Nachrichten. Ein Sender, den niemand liest, wartet,
  statt den Kernel-Speicher zu füllen; `SEND_TIMEOUT` begrenzt das Warten
  oder probiert nur.
- **Wachsender Kernel-Heap (seit 0.43):** der Kernel-Heap war bis 0.42 fest
  1 MiB — rund 25 gleichzeitige Prozesse. Jetzt holt er sich bei Bedarf
  zusammenhängende Seiten aus dem Frame-Pool und gibt leere Bereiche zurück.
  Damit nicht jeder Prozess den Kernel-Speicher aufzehren kann, kostet jeder
  neue Prozess und Thread seinen Erzeuger 32 KiB Budget. Ist der Speicher
  trotzdem voll, scheitert `SPAWN`, der Kernel bleibt stehen.
- **Netz-Server und Sockets (seit 0.42):** NIC und TCP/IP sind aus init in
  einen eigenen Prozess gezogen (`servers/netstack`, `"net"`), der nur die
  Ports seiner Netzwerkkarte bekommt. DHCP (vollständig: Discover, Offer,
  Request, Ack), ARP mit Cache (auch als Antwortender), ICMP-Echo-Antwort,
  TCP-Client mit Fenster, Neuübertragung (nur das älteste Segment,
  exponentiell, schnelle Neuübertragung nach drei doppelten ACKs),
  Zusammensetzen von Segmenten außer der Reihe, FIN/RST. Wartende Aufrufe
  werden später beantwortet; der Server bedient andere weiter. C-Programme
  nutzen `socket/connect/send/recv/close` aus xlibc. Der Boot-Test verliert
  absichtlich jedes 7. Datensegment und überträgt trotzdem 20000 Bytes
  unverändert hin und zurück.
- **Grafik (seit 0.51):** der virtio-gpu-Treiber läuft als eigener Prozess
  mit nur seinem Register-BAR; ein Client bekommt den Bildspeicher als
  geteilten `Frame`, zeichnet direkt hinein und zeigt Rechtecke per Flush.
  Der Boot-Test prüft das Ergebnis auf dem (unsichtbaren) QEMU-Bildschirm
  per Screenshot.
- **Ton (seit 0.52):** der virtio-sound-Treiber spielt PCM (S16, Stereo,
  48 kHz) aus einem Ring von 8 Perioden, die das Gerät nacheinander
  bekommt — lückenlos, solange der Client nachschreibt. Samples kommen
  über einen geteilten `Frame` je Sitzung. Der Boot-Test lässt QEMU die
  Ausgabe als WAV aufnehmen und vergleicht jedes Sample mit dem
  berechneten Testton.
- **Lebenszeichen und `poll` (seit 0.50):** jeder Prozess kann kostenlos
  ein `Token` von sich erzeugen; ein Server, der es hält, fragt
  `TOKEN_STATUS` und räumt die Sitzungen eines Clients ab, der abgestürzt
  ist oder getötet wurde (der Netz-Server tut das alle 100 ms). `poll` und
  `select` warten auf Sockets im Netz-Server, ohne Budget oder Notification
  beim Client. Dazu `shutdown`, `getsockopt`, `O_NONBLOCK`, ICMP „Port
  unreachable“, IP-Fragmente (UDP bis 8 KiB), `/etc/hosts`, DNS-Cache und
  Dienstnamen.
- **UDP, TCP-Server und DNS (seit 0.49):** der Netz-Server kann jetzt
  auch annehmen: `bind`/`listen`/`accept` (passives Öffnen mit SYN+ACK und
  dessen Wiederholung, Backlog, RST auf geschlossene Ports, beim Schließen
  des Listeners bekommen nicht angenommene Verbindungen ein RST), UDP-Sockets
  (`sendto`/`recvfrom`, verbundenes UDP), Loopback (127.0.0.0/8 und die
  eigene Adresse gehen nie auf die Leitung), eine Warteschlange für Pakete,
  deren ARP-Auflösung noch läuft, und DHCP merkt sich jetzt auch den
  DNS-Server. Sitzungen bilden **Gruppen**: alle Sitzungen eines Prozesses
  teilen seine Sockets, xlibc hält bis zu vier davon, sodass ein Thread in
  `accept` die anderen nicht aufhält; beim Prozessende schließt `OP_GROUP_
  CLOSE` alle Sockets. xlibc bringt `getaddrinfo`/`gethostbyname` mit einem
  eigenen DNS-Resolver (A-Records über UDP, Kompression, drei Versuche).
- **Dauerhafte Dateien (seit 0.41):** der virtio-blk-Treiber ist ein eigener
  Prozess (`drivers/virtio`, veröffentlicht als `"blk"`) und bekommt per
  `IOPORT_DERIVE` nur die Ports seines Geräts. Der Datei-Server legt `/data`
  auf diese Platte: jede Änderung ist auf der Platte (mit Flush), bevor die
  Antwort kommt. Zwei Schnappschuss-Regionen, Kopf zuletzt geschrieben — ein
  Absturz mitten im Schreiben lässt immer einen vollständigen Stand. Der
  Boot-Test startet zweimal auf derselben Platte (`/data/boots` muss 1, dann
  2 sein) und schiebt dazwischen einen abgebrochenen Commit unter.
- **Aufräumen beim Prozesstod (seit 0.40):** was ein Prozess hatte, kommt
  zurück — sein Adressraum (Programm, Stack, Heap, Umgebung, Seitentabellen),
  seine Capabilities, seine Endpoints und Notifications (deren Plätze unter
  neuer Generation wiederverwendet werden), geteilte Frames, sobald niemand
  sie mehr nennt, das Budget an den, der es gegeben hat, und sein Eintrag im
  Kernel, sobald niemand mehr eine `Process`-Cap hält. Beweis im Boot-Test:
  300 Kinder hintereinander, danach sind RAM, Objekte, Budget und Kernel-Heap
  byte-genau wie vorher. Ohne das waren es 57 MB weniger.
- **Endpunkte mit Lebensdauer (seit 0.38):** ein Endpunkt stirbt mit dem
  Prozess, der ihn erzeugt hat; offene Calls scheitern dann sofort (`EPIPE`
  in C) statt ewig zu hängen, auch die, die der Server schon angenommen
  hatte. `CALL_TIMEOUT` gibt jedem Call eine Frist. Der Namensdienst
  vergisst Namen toter Server, ein Neustart bekommt den Namen wieder. Der
  Boot-Test erkennt einen Deadlock (vorher als „alle beendet“ gewertet).
- **Warten mit Zeitlimit und poll (seit 0.37):** `RECV_TIMEOUT` empfängt
  mit Zeitlimit, `WAIT_TIMEOUT` wartet so auf eine Notification,
  `NOTIFICATION_NEW` legt eigene Notifications an, `EP_BIND` bindet
  Endpunkte daran (ein Bit pro Endpunkt) — ein Warten deckt viele Quellen ab.
  In C: `xernel_recv_timeout`, `xernel_notify_wait`, `xernel_bind`. Dazu
  `printf` mit `%f %e %g` (korrekt gerundet).
- **Programme unter dem vollen System testen (seit 0.35):**
  `cargo xtask run --test --app prog.elf` (mehrfach möglich) legt fremde
  Programme als `appN.elf` auf die ISO; init startet sie mit
  Namensdienst-Cap und Budget, schreibt `app beendet, Exit-Code N`, und der
  Exit-Code entscheidet über den Boot-Test. Dazu läuft **`crashd`** — ein
  Absturzberichts-Dienst, selbst in C auf xlibc geschrieben: ein Programm
  meldet sich mit `xernel_crashd_install(name, version)` an, ein Absturz
  wird zur Datei `/var/crash/<name>-<pid>.txt`.
- **Namensdienst + Call/Reply (seit 0.34):** `servers/names` bildet Namen auf
  Capabilities ab (anmelden, nachschlagen, abmelden — Abmelden nur durch den
  Anmelder). `CALL`/`RECV_MSG`/`REPLY` mit einmaliger Reply-Cap und bis zu 104
  Bytes Nutzlast ersetzen Antwort-Endpoints pro Client. Ein Programm bekommt
  nur noch einen Cap zum Namensdienst und findet den Dateiserver selbst. Budget
  wird per `UNTYPED_SPLIT` geteilt und **verschoben**, nie kopiert; Images
  werden per Namen gefunden (`IMAGE_FIND`). Native C-API: `<xernel/ipc.h>`,
  `<xernel/proc.h>`, `<xernel/fault.h>` — inkl. Selbstanmeldung für
  Absturzberichte.
- **Dateien (seit 0.33):** der VFS-Server (`servers/vfs`) läuft als **eigenes
  Programm-Image** und bedient eine Ramdisk mit Verzeichnisbaum (`/bin /home
  /tmp /etc`). Clients unterscheidet er über **badged Endpoint-Caps**
  (`CAP_MINT`/`RECV_BADGED`, fälschungssicher), Daten laufen über eine geteilte
  Seite pro Client. xlibc bietet darauf `open/read/write/pread/pwrite/lseek/
  close/stat/fstat/mkdir/unlink/rmdir/opendir/readdir` und `fopen/fread/
  fwrite/fseek/fclose` mit POSIX-errno. Ein C-Programm prüft 30 Datei-Zusagen.
  Seit 0.41 liegt `/data` dauerhaft auf einer Platte (siehe unten), der Rest
  ist Ramdisk; das alte XernelFS auf der Demo-Disk liegt weiter in init.
- **Fehlerkanal und angehaltener Start (seit 0.32):** ein Elternprozess
  erzeugt ein Kind mit `SPAWN_SUSPENDED`, setzt per `FAULT_SET` einen
  Fault-Endpoint (neu: `ENDPOINT_NEW` legt Endpoints zur Laufzeit an, gegen
  `Untyped` verrechnet) und startet es mit `RESUME`. Stürzt das Kind ab, kommt
  eine Meldung samt `Process`-Cap an; `FAULT_INFO` liefert Art, Fehleradresse,
  ip und Vektor. Der Root prüft das bei jedem Boot.
- **Kalibrierte Zeit (seit 0.31):** der LAPIC-Timer wird beim Boot gegen den
  PIT gemessen; `CLOCK_NS` liefert monotone Nanosekunden (Auflösung ~17 ns in
  QEMU), `SYSINFO` die Tick-Dauer, die CPU-Anzahl und die Uhr-Auflösung,
  `SYSINFO_STR` Kernel-Version und CPU-Namen. Der Root prüft beim Boot, dass
  die Uhr mit der gemessenen Tick-Rate übereinstimmt. Seit 0.45 gibt es eine
  Wanduhr (`REALTIME`): das Datum der Firmware beim Boot, über Limine, auf
  beiden Architekturen ohne RTC-Treiber; stellen darf nur, wer die
  `Clock`-Capability hält.
- **Module (seit 0.56):** Xernel besteht aus Modulen; jedes hat beim Bauen
  eine Stellung — `aus`, `prozess` (eigener Prozess, Standard) oder `kern`
  (in den Kern einkompiliert). Vorlagen (`minimal`, `standard`, `hybrid`)
  oder jede Stellung selbst (`xernel.toml`, `--modul name=stellung`). Der
  Namensdienst kann heute in den Kern, GPU, Ton und Go können aus. Ein
  Kern-Modul ist derselbe `xstd`-Code wie der Prozess; seine Syscalls
  werden direkte Aufrufe. Details und Grenzen in [Module](module.md).
- **Go (seit 0.55):** der normale Go-Compiler übersetzt Programme für
  Xernel (`GOOS=xernel`, amd64 und arm64) — ein eigener Port als Patch gegen
  Go 1.27.3 (`ports/go`), xtask baut die Werkzeugkette nach `target/go`. Die
  Laufzeit läuft auf echten Xernel-Threads mit futex, Timern und
  nebenläufigem Müllsammler; die Standardbibliothek ohne Dateien und Netz
  (die liefern `ENOSYS`). Der Boot-Test startet `userland/gotest` (17
  Prüfungen). Details und Grenzen in [Go auf Xernel](go.md).
- **C-Programme (xlibc, seit 0.30):** eine eigene C-Bibliothek im User-Space
  (`string.h`, `ctype.h`, `stdlib.h` mit `malloc`, `stdio.h` mit `printf` ohne
  Gleitkomma, `unistd.h`, `errno.h`) auf Xernels eigenen Syscalls. Ein mit clang
  übersetztes C-Programm wird als **zweites Boot-Image** geladen, vom Root per
  `SPAWN_ENV(1)` gestartet und prüft 52 Zusagen von ISO C/POSIX — Ergebnis über
  den Exit-Code. Damit lädt `SPAWN` erstmals ein anderes ELF als init. Grenzen
  (keine Dateien, kein argv, kein Gleitkomma) in [xlibc](xlibc.md).

## Phasen-Überblick (Details im `history/`-Protokoll)

| Phase | Inhalt |
|---|---|
| 0.3 KernelFundament | Boot, Speicher, Interrupts, Timer, Threads + IPC |
| 0.4 RingDreiUndSyscalls | Ring 3 + `syscall`/`sysret`, erster User-Prozess, Caps |
| 0.5 EchteProgramme | ELF-Loader, separat kompilierte Programme |
| 0.6 ErstesOS | brauchbare ABI (Text, Sysinfo, Uptime) |
| 0.7 TastaturInput | PS/2-Tastatur + `READ` → interaktiv |
| 0.8 XOS_Feedback | SSE, `READ_NB`, externes Booten (`--init`), Loader-Fix |
| 0.9 UserHeap | `SBRK` → dynamischer Speicher; Stack-Alignment-Fix |
| 0.10 Framebuffer | `FB_INFO` → Pixel-Grafik aus dem User-Space |
| 0.11 Multiprocessing | Prozesse mit isolierten Adressräumen |
| 0.12 Multitasking | kooperatives Scheduling (`YIELD`) — verzahnte Prozesse |
| 0.13 Preemption | timer-getriebenes preemptives Scheduling |
| 0.14 TreiberFramework | User-Space-Treiber: PCI, MMIO, DMA, Port-I/O → virtio-blk liest Sektor 0 |
| 0.15 Capabilities | Port-I/O (`IoPort`), MMIO (`IoMem`) und DMA (`Untyped`-Budget) cap-gated — Least-Privilege für Treiber |
| 0.16 Dateisystem | Block-Layer (R/W) + **XernelFS**: Format/Verzeichnis/Datei-I/O — komplett im User-Space |
| 0.17 IPC/Delegation | Endpoint-IPC + **Capability-Delegation**: der Root grantet dem Kind eine Cap, Autorität wandert zwischen Prozessen |
| 0.18 Spawn | **`SYS_SPAWN`**: der Kernel bootet nur den Root; der Root erschafft jedes Kind selbst zur Laufzeit — Xernel wird zum OS |
| 0.19 Datei-Service | XernelFS als **eigener Prozess**: ein Client ohne Geräte-Caps liest Dateien rein per IPC — erster echter Mikrokernel-Server |
| 0.20 Netzwerk | **virtio-net** im User-Space: NIC hochgefahren, ARP-Request gesendet + Gateway-Antwort empfangen — erstes Paket auf dem Draht (M4-Start) |
| 0.20.1 IPv4/ICMP | **ping** ans Gateway: ARP-Resolve + IPv4-Header mit Prüfsumme + ICMP-Echo — Request raus, Reply rein |
| 0.20.2 UDP/DHCP | **DHCP** holt eine IP (10.0.2.15): UDP/BOOTP-DISCOVER raus, OFFER geparst — UDP funktioniert |
| 0.20.3 TCP | **TCP-Handshake + Datenstrom**: SYN/SYN-ACK/ACK zu einem Echo-Server, Zeile gesendet + zurückbekommen, FIN — TCP funktioniert |
| 0.20.4 Netzwerk-Service | **Socket-API über IPC** (M4): der Netz-Stack wird in PID 0 zum Service extrahiert; ein Client ohne Geräte-Caps öffnet per IPC eine TCP-Verbindung, sendet/empfängt über die geteilte Frame-Seite |
| 0.21.0 Readiness | **Notification-Objekt** (`SIGNAL`/`WAIT`): seL4-Async-Signal, der epoll/kqueue-Baustein — ein Service signalisiert Bereitschaft, ein Client wartet darauf |
| 0.22.0 GeteilterSpeicher | **Frame-Capabilities** (`FRAME_ALLOC`/`MAP_FRAME`): geteilter Speicher über die Adressraumgrenze — der Datei-Service legt eine Datei in eine geteilte Seite, der Client mappt sie und liest sie in einem Zug |
| 0.23.0 WaitQueues | **Echtes Blockieren**: `RECV`/`WAIT` schlafen wirklich (Prozess-Zustand `Blocked`), der Scheduler überspringt sie; ein `SEND`/`SIGNAL` weckt punktgenau — kein Busy-Yield mehr |
| 0.24.0 MultiConnection | **Socket-API mit mehreren Verbindungen** (Ticket #2): der Service verwaltet 4 TCP-Sockets gleichzeitig (eigener Port, TCP-Zustand, Shared Frame je Socket); das Protokoll trägt einen Socket-Index, Empfang wird per Zielport demuxed; ein Client ohne Geräte-Caps öffnet zwei Verbindungen parallel und verifiziert je Echo |
| 0.25.0 ReadySet | **Ready-Set / WAIT** (Ticket #3, select/epoll-Äquivalent): ein `OP_NET_GET_READY` liefert die Bitmaske der lesbaren Sockets, pro Socket wird ein Bereitschafts-Bit auf der geteilten Notification erheit — **ein `WAIT` meldet, welche von mehreren Verbindungen lesbar sind**; eingehende Frames werden gepuffert statt verworfen, `RECV` bedient zuerst den Puffer |
| 0.26.0 Deployment | **Deployment-Primitive + Kill/Wait:** SPAWN_ENV (25), GET_STATUS (26), GETENVP (27), LOG_READ (28), KILL (29), WAIT_PID (30) — sechs neue Syscalls für PID-gesteuertes Deployment mit vollem Lebenszyklus-Management |
| 0.27.0 Fehlerisolation | **Ein Prozess stirbt, der Kernel lebt:** CPU-Exceptions unterscheiden Ring 3 von Ring 0 (`EXIT_FAULT`), User-Zeiger werden gegen die Page-Tables geprüft statt nur gegen einen Bereich; nebenbei repariert: `SPAWN_ENV` schrieb den Env-Block an eine virtuelle Adresse, als wäre sie physisch, und übertrug nie Daten |
| 0.28.0 ProzessCaps | **Prozesse als Capabilities** (Ticket #7): `SPAWN` gibt eine `Process`-Cap zurück, `KILL`/`WAIT_PID`/`GET_STATUS`/`LOG_READ` sind darauf gegated statt auf eine PID; neu `CAP_GRANT` (31) — ein Elternprozess legt einem Kind Autorität in die CSpace, bevor es läuft |
| 0.29.0 MultiImage | **Multi-Image-Loader** (Ticket #5): die HAL liefert `module_count()`, `module_by_index()`, `module_name()` mit stabil sortierter Reihenfolge (init.elf ist immer Index 0); `SPAWN` nutzt den `module_index` statt immer init.elf zu laden — Fundament für mehrere Program-Images |
| 0.30.0 XLibc | **xlibc + erstes C-Programm:** eigene C-Bibliothek (Rust, C-ABI, eigene Header) über `xstd`/`xabi`; Syscall-Nummern zentral in `xabi::nr` (Kernel per const-assert gebunden); ein C-Programm als zweites Boot-Image, per `SPAWN_ENV(1)` gestartet, 52/52 Prüfungen; der Boot-Test wertet jetzt den Exit-Code des Root aus |
| 0.31.0 Zeit | **Kalibrierte Zeit + Systeminfo:** LAPIC gegen PIT gemessen, `CLOCK_NS` (32) monoton in ns, `SYSINFO_STR` (33) für Version und CPU-Name, `SYSINFO` 3–5 (CPUs, Tick-ns, Auflösung); xlibc `clock_gettime`/`clock_getres`/`sysconf`/`uname` |
| 0.32.0 Fehlerkanal | **Supervisor erfährt, warum ein Kind starb:** `ENDPOINT_NEW` (34, Untyped-gated), `FAULT_SET` (35), `FAULT_INFO` (36), `RESUME` (37) + `SPAWN_SUSPENDED`; die Fault-Meldung trägt eine `Process`-Cap; Endpoint-Tabelle dynamisch (max. 256); xlibc `sysconf(_SC_PHYS_PAGES/_SC_AVPHYS_PAGES)` |
| 0.33.0 VFS | **Dateien + erster Server als eigenes Image:** `servers/vfs` (Ramdisk, Verzeichnisse, per-Client-fd-Tabelle) als Boot-Image 2; badged Endpoints (`CAP_MINT` 38, `RECV_BADGED` 39), `CAP_MOVE` (40), `CAP_DELETE` (41); Heap nach `xstd::heap` (eine Implementierung für Rust und C); xlibc-Dateien mit glibc-Layout für `stat`/`dirent` und glibc-Werten für `O_*`/errno |
| 0.34.0 Namensdienst | **Programme finden sich selbst:** `servers/names` (Image per Name), `CALL`/`RECV_MSG`/`REPLY` mit Reply-Cap und Kurz-Nachrichten (42–44), `UNTYPED_SPLIT` (45) + Untyped wird verschoben statt kopiert (Budget-Verdopplung behoben), `IMAGE_FIND` (46), `FAULT_SET(SELF)`; VFS meldet sich als \"vfs\" an, Sitzungen per Call; C-API `<xernel/*.h>`; Kernel-Stacks toter Prozesse werden zurückgegeben |
| 0.35.0 Apps+crashd | **Fremde Programme unter dem vollen System:** `xtask run --app` (appN.elf per IMAGE_FIND, Exit-Code = Testurteil); **`crashd`** (C auf xlibc) schreibt Absturzberichte nach `/var/crash`; die Fault-Meldung trägt die Badge des Fault-Caps; C-API `xernel_cap_mint`, `<xernel/crashd.h>` |
| 0.36.0 Threads | **Threads + futex:** `THREAD_CREATE/EXIT/JOIN`, `SET_TLS`, `WAIT_ON`/`WAKE` mit Timeout, `GETTID` (47–53); Thread-Gruppen teilen den Zustand des Führers; `WAIT_PID` blockiert echt (die Yield-Schleife hielt den Timer an); xlibc-`pthread` + `nanosleep`, `errno` pro Thread, threadsicherer Heap; xtask-Zeitgrenze für hängende Tests |
| 0.37.0 Poll | **Warten mit Zeitlimit über viele Quellen:** `NOTIFICATION_NEW` (54, Untyped-gated), `WAIT_TIMEOUT` (55), `RECV_TIMEOUT` (56), `EP_BIND` (57) — Endpunkte signalisieren eine Notification, ein Warten deckt alle ab; Notification-Tabelle dynamisch (max. 256); xlibc `xernel_recv_timeout`/`xernel_notify_*`/`xernel_bind`, `printf` mit `%f %F %e %E %g %G` |
| 0.51.0 Grafik | **Grafiktreiber im User-Space (virtio-gpu, 2D):** moderner virtio-PCI-Transport in `libs/xdriver` (PCI-Capabilities, Register-BAR per MMIO, Split-Virtqueue); `drivers/gpu` bedient den Bildschirm als Dienst `"gpu"` (Protokoll `xstd::gpu`: Sitzung, Größe, Bildspeicher als geteilter `Frame`, Flush eines Rechtecks); drei neue Kernel-Primitive: `IOMEM_DERIVE` (66, nur das eigene Register-BAR), `FRAME_PHYS` (67, das Gerät liest den geteilten Bildspeicher ohne Kopie), `PCI_COMMAND` (68, das eigene Gerät ein- und ausschalten); Root-Budget 16 MiB, `FRAME_ALLOC` bis 8 MiB; Beweis: xtask photographiert die virtio-gpu-Ausgabe per QMP und prüft Pixel |
| 0.52.0 Ton | **Tontreiber im User-Space (virtio-sound, PCM-Ausgabe):** `drivers/snd` als Dienst `"snd"` (Protokoll `xstd::snd`: Sitzung, Format, geteilter Sample-Frame, `WRITE`, `DRAIN`); Virtqueues in `xdriver` mit mehreren Anfragen gleichzeitig (`submit`/`poll`, freie Descriptor-Liste); Ring aus 8 Perioden zu 4 KiB; init startet GPU und Ton über denselben Weg (`modern_driver_start`); keine neuen Syscalls; Beweis: QEMU nimmt die Ausgabe als WAV auf, xtask vergleicht jedes Sample mit dem berechneten Testton (440/880 Hz) |
| 0.56.0 Module | **Module mit Stellung aus/prozess/kern:** Modul-Konfiguration in xtask (`xtask/src/module.rs`: Module, ihre heutigen Stellungen, Vorlagen in `config/vorlagen/`, eigene `xernel.toml`, `--config`/`--vorlage`/`--modul`, `cargo xtask module`); Kern-Module (`kernel/src/kmod.rs`): ein Dienst als Bibliothek (`names::serve`) wird mit `mod-<name>` in den Kern gelinkt, `xabi`-Feature `kcall` macht Syscalls zu direkten Aufrufen, das Modul steht für sein Image (`IMAGE_FIND`/`SPAWN` starten einen Kern-Thread mit eigener Capability-Tabelle), Kernel vertraut seinen Zeigern; `SYSINFO_STR(3)` nennt die Kern-Module; GPU, Ton, Go können `aus`; der Boot-Test prüft, dass das gebaute System dem konfigurierten entspricht, und misst den Namensdienst (x86, 1 Kern: 47 µs als Prozess, 42 µs im Kern); ADR-0002: Isolation ist Standardwahl, nicht Pflicht; `vision.md` auf den Stand gebracht |
| 0.57.0 Warten und Leerlauf | **Warten auf Ereignisse statt Versuche zählen, echter Leerlauf auf Arm:** Namensdienst-Op `AWAIT` (4): antwortet, sobald ein Name registriert ist, oder mit `ETIMEDOUT` (`xstd::names::await_name`, xlibc `xernel_name_await`); init wartet auf vfs, crashd und die Treiber so statt mit 1000 Versuchen (unter hvf mit gefülltem `/data` reichten die nicht — reproduziert); übrige Zählschleifen (virtio-Reset in `xdriver`, Senden im netstack, crashd-Bericht in libctest) mit Uhr-Zeitlimit (`xdriver::virtio::spin_until`); Arm: Test-Ende per PSCI `SYSTEM_OFF` statt Semihosting (unter hvf ging der Boot-Test bis dahin gar nicht: `hlt #0xf000` → Kernel-Panic-Schleife), `halt_forever` schaltet Timer, GIC-Prioritätsmaske und per PSCI `CPU_OFF` den Kern ab, `idle_once` behandelt einen abgelaufenen Timer, dessen Interrupt unter hvf verloren ging; das Ende des Systems gibt die Kernel-Sperre frei (vorher drehten alle anderen Kerne darauf); Leerlauf unter hvf von 98 % auf 0,7 % Host-CPU; Daten-Platte 16 MiB, xtask legt zwischen den Starts 4 × 1000 KiB Ballast in `/data`, libctest prüft ihn Byte für Byte |
| 0.57.1 Kurze Verbindungen | **TCP-Server mit vielen kurzen Verbindungen verlieren keine mehr (A4):** ein geschlossener Socket, dessen beide FINs schon vor dem `close` durch sind (`shutdown(SHUT_WR)`, EOF lesen, `close` — so schließen HTTP-Server), ist sofort frei statt erst nach seinem 3-s-Timer; vorher füllten sich die 40 Sockets, neue SYNs wurden verworfen (unter hvf 990 von 1000 Anfragen, jetzt 1000/1000); getrennte Warteschlangen für halboffene und fertige Verbindungen (je `backlog`, wie Linux), bei voller Accept-Warteschlange bleibt die Verbindung halboffen statt das SYN zu verwerfen; Arm: ein Timer-Interrupt ohne fälligen Tick zählt keinen mehr (unter hvf liefen die Ticks sonst doppelt so schnell); init: virtio-blk-Selbsttest wartet nach Uhr (30 s) statt 200 Mio. Runden, und eine gescheiterte Platte endet mit Fehlercode statt `exit(0)`; libctest: `recv_all` mit 60-s-Grenze (ein Netz-Fehler macht den Test rot statt ihn hängen zu lassen), neuer Test: 200 kurze Verbindungen, danach alle Sockets frei |
| 0.57.2 Go-Netz ehrlich | **Go-Sockets scheitern sichtbar statt scheinbar zu gelingen (A5):** der Go-Port nutzte Gos In-Prozess-Fake-Netz (wasip1-Erbe) — `net.Listen` meldete Erfolg, von außen erreichbar war nichts; jetzt liefert jeder Socket `ENOSYS` (`errors.ErrUnsupported`), gotest prüft `Listen` und `Dial` (19 Prüfungen); echte Go-Sockets über den Dienst `"net"` folgen mit B8 |
| 0.57.3 Normalstart | **Ein normaler Start startet nur Dienste und Apps:** init führt Selbsttests und Demos nur noch mit dem Kommandozeilen-Wort `selbsttest` aus (`xtask run --test`); sonst Dienste (names, Treiber, vfs, crashd), dann die Apps, die Dienste laufen weiter; keine Demo-Platte mehr nötig (nur die Daten-Platte), kein gotest, kein Warten auf das Testnetz (vorher über 75 s in einem fremden Netz); netstack: eine unbrauchbare Router-Angabe aus DHCP (eigene Adresse, 0.0.0.0, außerhalb des Netzes — so von macOS vmnet gemeldet) gibt kein Gateway, Ziele außerhalb des Netzes scheitern dann sofort mit dem neuen `ENETUNREACH` (TCP `connect`, UDP `sendto`); geprüft: `connect` an eine nicht vorhandene Adresse im eigenen Netz endet nach 1,2 s mit `EHOSTUNREACH` |
| 0.55.0 Go | **Go-Programme auf Xernel:** Port der Go-Werkzeugkette (`GOOS=xernel`, amd64/arm64) als Patch gegen Go 1.27.3 (`ports/go/go1.27.3-xernel.patch`, 160 Dateien); Linker-Header `Hxernel` (statisches ELF ab 1 GiB, TLS über `fs`); Laufzeit auf `THREAD_CREATE`/`SET_TLS`/`WAIT_ON`/`WAKE`/`CLOCK_NS`/`REALTIME`/`SBRK` (eigener 256-KiB-Startstack, `sbrk`-Speicher mit 4-MiB-Arenen und 32 Adressbits, keine Signale); syscall/os nach dem Muster von `wasip1` mit Xernel-Host-Schicht (Konsole, Uhren, Exit; Dateien/Netz/Zufall `ENOSYS`); xtask baut die Werkzeugkette und `userland/gotest` (17 Prüfungen: Kanäle, 32 Goroutinen auf mehreren Threads, Mutex, Timer, GC, 32 MiB am Stück, Stack-Wachstum, recover, JSON, fmt) und verlangt dessen Erfolgszeile; Kernel: Arm-User-Mode darf den virtuellen Zähler lesen (`CNTKCTL_EL1.EL0VCTEN`) |
| 0.54.0 Netz-Interrupt | **Netz-Server schläft auf dem Interrupt der Netzwerkkarte:** statt jede Millisekunde nachzusehen, wartet `servers/netstack` auf eine Notification, an der der Interrupt der Karte (Bit 1, `IRQ_ATTACH`) und der Dienst-Endpunkt (Bit 2, `EP_BIND`) hängen — höchstens bis zum nächsten fälligen TCP-/ARP-/`poll`-Zeitlimit bzw. 100 ms; nur die Empfangs-Queue unterbricht, Senden wird weiter abgefragt; ohne Interrupt der alte 1-ms-Takt; `xdriver::irq::Waiter::wait` liefert die genommenen Bits, `notification()`; `OP_INFO`/`INFO_INTERRUPTS` (4) und xlibc `xernel_net_interrupts()`; libctest verlangt Interrupts nach dem 20000-Byte-Echo; init erwartet 4 Interrupt-Handler; keine neuen Syscalls |
| 0.53.0 Interrupts | **Geräte-Interrupts für Treiber im User-Space:** `IRQ_ATTACH` (69) hängt die INTx-Leitung eines eigenen PCI-Geräts an eine Notification (`IrqHandler`-Cap), `IRQ_ACK` (70) gibt sie wieder frei; Leitungen sind teilbar, maskiert bis alle Handler quittiert haben; der Hardware-Handler maskiert nur und merkt vor, zugestellt wird unter der Kernel-Sperre (Verdrängung bzw. Leerlauf); x86: IO-APIC GSI 16–23 (ICH9), Arm: GIC SPI 3–6; `xdriver::irq::Waiter` (Interrupt oder Abfrage); blk, gpu und snd schlafen auf ihrem Interrupt, abfragende Queues setzen `NO_INTERRUPT`; SYSINFO 14/15 |
| 0.50.1 Kommandozeile | **Fehlerinjektion nur noch im Test:** init startete den Netz-Server bei jedem Boot mit `XERNEL_NET_DROP=7` — jedes 7. TCP-Datensegment ging auch im Normalbetrieb verloren, Verbindungen nach draußen stockten bis zu ~9 s. Jetzt Boot-Parameter über die Kernel-Kommandozeile (`CMDLINE=`, `SYSINFO_STR(2)`), nur `xtask --test` setzt `net_drop=7` und prüft, dass er wirkt |
| 0.50.0 Lebenszeichen/poll | **SMP-Absturz behoben, Lebenszeichen, `poll`/`select`, Fragmente:** der Kontextwechsel erzwingt den GS-Zustand „im Kernel“ (ein Zweitkern setzte geparkte Prozesse im User-Zustand fort → `#PF` an 0x8 in Ring 0, mit 4 Kernen jeder zweite Lauf); Heap-Prüfung erlaubt einen durch Fragmentierung gehaltenen Wachstumsschritt (kein Byte mehr in Benutzung); `TOKEN_NEW` (64) / `TOKEN_STATUS` (65) mit neuem Cap-Typ `Token` (15) — Server merken das Ende ihrer Clients auch bei Absturz und KILL; CSpace 128 Slots; Netz-Server: Sitzungen mit Lebenszeichen, `OP_POLL` (wartet im Server), `OP_SHUTDOWN`, `OP_STATUS`, ICMP „Port unreachable“ senden und auswerten, IP-Fragmentierung und Zusammensetzen (UDP bis 8192 Bytes), 40 Sockets / 18 Sitzungen; xlibc `poll`, `select`, `shutdown`, `getsockopt` (`SO_ERROR/SO_TYPE/SO_RCVTIMEO`), `fcntl` + `O_NONBLOCK`, `SOCK_NONBLOCK`, `/etc/hosts`, DNS-Cache mit TTL, Dienstnamen, `xernel_token_new/alive`, `ENOPROTOOPT` |
| 0.49.0 UDP/Server/DNS | **UDP-Sockets, TCP-Server, Namensauflösung:** Netz-Server mit `OP_BIND/LISTEN/ACCEPT/SENDTO/RECVFROM/NAME/GROUP_CLOSE`, passives TCP-Öffnen (SYN-RCVD, Backlog, RST für geschlossene Ports), UDP mit Datagramm-Warteschlange, Loopback (127/8, eigene IP), ARP-Warteschlange, DNS-Server aus DHCP (Option 6), `OP_INFO` für IP/DNS/Gateway/Netzmaske; Sitzungsgruppen (Sockets gehören dem Prozess, nicht der Sitzung), Sitzungen samt Sockets enden mit dem Prozess; xlibc `bind/listen/accept/sendto/recvfrom/getsockname/getpeername`, `MSG_DONTWAIT`, `inet_ntop/inet_ntoa`, `netdb.h` mit `getaddrinfo/freeaddrinfo/gai_strerror/gethostbyname` (eigener Resolver, `XERNEL_DNS`), Sitzungs-Pool; neue errno `EADDRINUSE/EADDRNOTAVAIL/EMSGSIZE/EDESTADDRREQ/EOPNOTSUPP`; Netz-Budget 256 KiB; Tests: UDP, TCP-Server mit Thread über Loopback (20000 Bytes Echo trotz Verlust), DNS gegen einen Testserver, 16 Kinder geben Ports zurück |
| 0.48.0 SMP Stufe 2 | **Alle Kerne führen Prozesse aus:** große Kernel-Sperre an jedem Kernel-Eintritt aus User-Mode (Syscall, Preemption, User-Fault), freigegeben vor der Rückkehr und im Leerlauf; aktueller Prozess pro CPU (`Scheduler.cpus`), eine CPU wählt nie einen Prozess, der anderswo läuft; Leerlauf-Schleife pro CPU auf ihrem Boot-Stack im Kernel-Adressraum (so kann ein blockierter Prozess auf jeder CPU weiterlaufen und ein toter sofort abgebaut werden); Weck-IPI (x86 Vektor 0xF0, Arm SGI 0); x86: GDT/TSS/IST-Stacks/GS-Bereich pro CPU, LAPIC-Timer pro Kern, Zweitkerne auf der Kernel-Seitentabelle, TSC-Uhr, `FXSAVE` im Kontextwechsel; Arm: `TPIDR_EL1` = CPU-Index, Redistributor + Timer pro Kern, MAIR/TTBR1 vom Startkern; `SYSINFO(13)` = aktuelle CPU, xlibc `sched_getcpu`, `sysconf(_SC_NPROCESSORS_ONLN)` = CPUs online; Test: Ping-Pong ohne Syscall auf zwei CPUs zugleich, schneller als ein Tick pro Runde; xtask `XERNEL_CPUS` |
| 0.47.0 SMP Stufe 1 | **Zweitkerne starten:** über Limines MP-Antwort bekommt jeder Zweitkern einen Einsprungpunkt, meldet sich (`smp::arrived`) und parkt mit gesperrten Interrupts; der Kernel wartet höchstens 1 s; `SYSINFO(12)` = CPUs, die Xernel-Code erreicht haben; init prüft online == vorhanden. Noch kein Scheduling auf mehreren Kernen |
| 0.46.0 Rückstau | **Send-Backpressure:** ein Endpoint hält höchstens 64 gesendete Nachrichten; `SEND` auf einen vollen wartet echt (`BlockReason::Space`), geweckt vom Empfänger, der eine nimmt, oder vom Tod des Endpoints (dann Fehler); `SEND_TIMEOUT` (63, 0 = nur versuchen); xlibc `xernel_send_timeout`, `XERNEL_QUEUE_MAX`. Vorher wuchs die Warteschlange ohne Grenze im Kernel-Heap |
| 0.45.0 Wanduhr | **Datum und Uhrzeit:** `REALTIME` (61) liest, `REALTIME_SET` (62) stellt — gated durch den neuen Cap-Typ `Clock` (14, Root in Slot 63); Startwert aus Limines Datum beim Boot (BIOS-CMOS bzw. UEFI `GetTime`); xlibc `CLOCK_REALTIME`, `clock_settime`, `time`, `gettimeofday`, `gmtime(_r)`, `localtime(_r)` (= UTC), `timegm`, `mktime`, `difftime` |
| 0.44.0 argv | **Argumente beim Start:** der Startblock (`SPAWN_ENV`) trägt nach dem Environment und seinem leeren Abschluss-Eintrag die Argumente — abwärtskompatibel, kein neuer Syscall, der Kernel bleibt inhaltsblind; `xstd::env::args`/`build`; xlibc `_start` baut `argc/argv`, `xernel_spawnv`; init gibt libctest und Apps ihren Image-Namen als `argv[0]` |
| 0.43.0 Wachsender Kernel-Heap | **Kernel-Heap wächst und schrumpft:** Liste von Bereichen (1 MiB Start in `.bss`, dazu Läufe frischer Seiten über die HHDM), leere Bereiche gehen an den Frame-Pool zurück; Prozesse und Threads kosten ihren Erzeuger 32 KiB Budget (Kernel-Stack), das beim Freigeben zurückfließt; ein voller Speicher lässt `SPAWN` scheitern statt den Kernel abstürzen zu lassen; `SYSINFO(11)`; Root-Budget 4 MiB; Boot-Test mit 40 gleichzeitigen Prozessen (Heap 1024 → 1536 → 1024 KiB) |
| 0.42.0 Netz-Server | **NIC + TCP/IP als eigener Prozess, Sockets in xlibc:** `servers/netstack` (`"net"`, nur eigene Ports per `IOPORT_DERIVE`), DHCP DORA, ARP-Cache, ICMP-Antwort, TCP mit Fenster, Neuübertragung (RFC 6298/5681), Zusammensetzen außer der Reihe; verzögerte Antworten über geparkte Reply-Caps; `xstd::net`; xlibc `socket/connect/send/recv/setsockopt(SO_RCVTIMEO)/inet_pton/htons…`; Netzcode aus init entfernt; Root-Budget 768 KiB; Boot-Test mit Fehlerinjektion (jedes 7. Datensegment verloren) |
| 0.41.0 Dauerhafte Dateien | **`/data` überlebt einen Neustart:** virtio-blk-Treiber als eigener Prozess (`"blk"`, Protokoll `xstd::blk`: Sitzung, geteilte Seite, READ/WRITE/FLUSH, Flush-Feature ausgehandelt); `IOPORT_DERIVE` (60) gibt ihm nur seine Ports; Datei-Server speichert `/data` als Schnappschuss in einer von zwei Regionen (Prüfsumme, Generation, Kopf zuletzt), `ENOSPC` statt Überlauf, Mountpunkt nicht löschbar; xtask: Daten-Platte, zwei Starts pro Test, simulierter abgebrochener Commit dazwischen; `xstd::hw` für Treiber |
| 0.40.0 Aufräumen | **Was ein Prozess hatte, kommt nach seinem Tod zurück:** Adressräume werden abgebaut (eigene Seiten per Software-Bit markiert, `vspace_destroy` auf beiden Architekturen), Frame-Objekte leben, solange eine Cap, eine Nachricht oder eine Abbildung sie nennt, Endpoints und Notifications sterben mit ihrem Erzeuger und ihre Plätze werden mit Generationszähler wiederverwendet, Budget fließt über die Ursprungskette zurück, Prozesseinträge werden vergessen, wenn niemand mehr fragen kann; Frame-Allocator als Bitmap im physischen Speicher (zusammenhängende Läufe auch aus Freigegebenem); DMA- und Frame-Fenster pro Adressraum; `SYSINFO` 6–10 für Leck-Prüfungen |
| 0.39.0 Arm | **AArch64 als zweite Zielarchitektur, vollständig:** eigener HAL (`arch/aarch64`: TTBR0/TTBR1-Seitentabellen, Geräte-Fenster, Vektortabelle, `svc`-Syscalls, EL0-Eintritt, Kontextwechsel mit FP/SIMD-Sicherung, GICv3, Generic Timer auf festem Raster, PCIe über ECAM und I/O-Fenster, PL011, Semihosting-Exit); User-Target mit Hardware-FP; xtask `--arch aarch64`; ABI-Unterschiede benannt (`ENTRY_SP_MOD16`, `char` vorzeichenlos, Fehlervektor); Boot-Test meldet fehlende Hardware und fehlgeschlagene Cap-Prüfungen jetzt als FAILED |
| 0.38.0 Lebensdauer | **Calls hängen nicht mehr an toten Servern:** Endpunkte sterben mit ihrem Erzeuger, eingereihte und angenommene Calls scheitern beim Tod des Servers (`CALL` → 2, C: `EPIPE`); `CALL_TIMEOUT` (58), `EP_STATUS` (59); Namensdienst räumt Namen toter Server ab; xlibc `xernel_call_timeout`, `xernel_endpoint_alive`, `xernel_budget_split`, `EPIPE`; Kernel-Fixes: `block_on` lässt die Zeit laufen, wenn irgendein Thread mit Frist wartet (ein ungetakteter Call blockierte sonst ein `nanosleep`), Boot-Test meldet Deadlocks als FAILED |

## XOS — das erste OS auf Xernel

Ein separates Userland-OS (eigenes Repo) läuft auf Xernel: interaktive Shell mit
Befehlen, Tastatureingabe, Heap. XOS und Xernel sind **getrennte Projekte**,
verbunden nur durch die Syscall-ABI. Booten ohne Kernel-Eingriff:

```sh
cargo xtask run --init /pfad/zu/xos-init.elf
```

## Portierung

Seit 0.39 laufen **x86_64 und AArch64** mit demselben Kernel-Kern, demselben
Userland und demselben Boot-Test. Ehrliche Grenzen auf Arm:

- Nur **QEMU `virt`** ist getestet; die Geräteadressen (UART, GIC, PCIe-ECAM,
  I/O-Fenster) sind die von `virt` und stehen fest im HAL statt aus dem
  Device Tree zu kommen. Echte Boards (Raspberry Pi, Apple, Server) brauchen
  zuerst einen DTB-/ACPI-Leser.
- QEMU muss mit `highmem=off` laufen (ECAM unter 1 GiB); xtask tut das.
- Kein Framebuffer, keine Tastatur: Eingabe kommt über den PL011.
- Wie auf x86 laufen seit 0.48 Prozesse auf **allen** CPUs (getestet mit 2
  und 4 Kernen auf `virt`).
- RISC-V ist weiterhin nur ein Stub.

## Noch offen

- **Module (0.56) am Anfang:** nur der Namensdienst kann in den Kern; nur
  GPU, Ton und Go können aus. Ein Kern-Modul läuft unter der großen
  Kernel-Sperre und wird nicht verdrängt; ein Fehler darin hält das System
  an. Es fehlen: weitere Dienste im Kern (vfs, blk, net — dafür brauchen
  sie Interrupts, DMA und `MAP_FRAME` aus dem Kern-Modus), weglassbare
  Kern-Dienste (init setzt sie heute voraus) und ein schnellerer IPC-Weg
  — er kostet heute den Großteil jedes Aufrufs, nicht die Isolation.
- **Go (0.55) ohne Betriebssystem-Dienste:** keine Dateien (kein Preopen
  des Datei-Servers), keine Sockets, keine Zufallsquelle, keine Signale
  (keine asynchrone Verdrängung, nil-Zugriff beendet den Prozess statt
  `panic`); Heap höchstens 256 MiB und sofort belegt; 16 Threads pro Prozess
- **Grafik ist ein Anfang:** nur virtio-gpu (QEMU und virtualisierte
  Umgebungen), nur 2D, ein Bildschirm, keine Komposition (jede Sitzung sieht
  denselben Bildspeicher), kein Cursor, kein Moduswechsel; kein Treiber für echte
  Grafikkarten. Ein Display-Server (`servers/disp`) ist noch ein Stub.
- **Ton-Grenzen:** nur virtio-sound (QEMU/VMs), kein Treiber für echte
  Soundchips (Intel HDA, USB-Audio); nur Ausgabe, ein Stream, kein
  Mischen mehrerer Clients, keine Lautstärke, kein Ereignis-Queue
  (Jacks). `OP_DRAIN` kehrt zurück, wenn das
  Gerät die Daten übernommen hat, nicht wenn sie hörbar waren.

- Capabilities: `invoke(cap, method, args)` als generischer Aufruf und `PCI_READ`
  per Cap — Port-I/O, `IOMAP` und `DMA_ALLOC` sind gated, Grant zwischen
  Prozessen läuft seit 0.17
- **Dateisystem auf Platte ist schlicht:** jede Änderung unter `/data`
  schreibt den ganzen Teilbaum neu (gut bis wenige MiB, Regionen je 2 MiB
  auf der 4-MiB-Testplatte); nur `/data` ist dauerhaft; kein `rename`, keine
  Rechte, keine Zeitstempel
- **Netz:** kein IPv6 (der Stack, xlibc und `getaddrinfo` kennen nur IPv4;
  AAAA-Records werden nicht gefragt); DNS ohne TCP-Fallback bei
  abgeschnittenen Antworten und ohne negativen Cache; `send` auf TCP und
  `connect` warten auch bei `O_NONBLOCK`; keine Staukontrolle über das feste
  Fenster von 8 Segmenten hinaus; kein TIME_WAIT; Prüfsummen eingehender
  Pakete werden nicht geprüft; höchstens 40 Sockets und 18 Sitzungen für alle
  Prozesse; Fragmente nur bis 16 KiB pro Datagramm; seit 0.54 schläft der
  Server auf dem Interrupt der Netzwerkkarte, wacht aber mindestens alle
  100 ms auf (Lebenszeichen der Clients); TCP-Timer werden nur auf die
  Millisekunde genau gerechnet
- **Blocktreiber:** nur das alte virtio-Interface (I/O-Port), eine
  Anfrage zur Zeit (wartet seit 0.53 auf seinen Interrupt)
- **Interrupt-Grenzen (0.53):** nur PCI-INTx auf Bus 0, mit fester
  Zuordnung für QEMU `q35` (ICH9-Standardrouting, Plätze 0–24) und
  `virt` (SPI 3–6) — kein ACPI-`_PRT`, kein Device Tree, kein MSI/MSI-X;
  alle Leitungen gehen an CPU 0; ein Handler lebt bis zum Prozessende
  (Löschen der Cap meldet ihn nicht ab); wer nie quittiert, legt eine
  geteilte Leitung für die anderen still. Die Demo-Platte in init fragt
  weiter ab (mit `NO_INTERRUPT`), der Netz-Server schläft seit 0.54 auf
  seinem Interrupt
- **SMP mit einer großen Kernel-Sperre (0.48):** Kernel-Code läuft immer
  nur auf einer CPU zur Zeit — korrekt und einfach, aber Syscall-lastige
  Last skaliert nicht mit den Kernen (feinere Sperren pro Objekt wären der
  nächste Schritt). Kein TLB-Shootdown auf x86: heute gibt es kein Unmap
  außer in Fehlerpfaden direkt nach dem Mappen, und Adressräume werden erst
  abgebaut, wenn keine CPU sie mehr geladen hat — wer Unmap einführt, muss
  die anderen Kerne per IPI abgleichen. Keine CPU-Affinität, keine
  Lastverteilung außer "wer frei ist, nimmt den Nächsten"; höchstens 8
  CPUs; Arm-Zweitkerne setzen voraus, dass der Redistributor-Block
  zusammenhängend ist (QEMU `virt`)
- **Kein Revoke und kein Unmap:** eine Cap lässt sich nur in den eigenen Slots
  löschen, nicht in fremden zurücknehmen; geteilte Abbildungen bleiben, bis
  der Adressraum endet (die Fenster-Adressen werden nicht wiederverwendet)
- **DMA-Puffer toter Treiber** werden bewusst nicht freigegeben: das Gerät
  könnte noch hineinschreiben (ohne IOMMU/Geräte-Reset nicht sicher)
- Budget, das ein Prozess *direkt vom Kernel* hat (der Root), fließt nirgends
  hin zurück; bricht die Ursprungskette ab, ist der Rest verloren
- Endpoints/Notifications leben mit ihrem Erzeuger, nicht mit ihren Caps: wer
  lange lebt und viele anlegt, ohne sie zu brauchen, hält sie fest
- **Kernel-Heap:** wächst seit 0.43 nur in zusammenhängenden Läufen von
  mindestens 256 KiB (höchstens 64 Bereiche); ein zerstückelter physischer
  Speicher kann Wachstum verhindern, obwohl genug frei ist. Nur Kernel-Stacks
  kosten Budget — kleine Kernel-Objekte (Prozesseintrag, CNode, Log)
  sind über die Endpoint-/Notification-Kosten nur grob abgedeckt
- ELF-Loader vom Kernel in einen Root-Server verlagern
- Tastatur: Shift/Modifier; IO-APIC-Basis aus ACPI statt hartkodiert
