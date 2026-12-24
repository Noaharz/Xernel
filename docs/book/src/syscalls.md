# Syscall-ABI

Dies ist der verbindliche Vertrag zwischen einem User-Programm (Ring 3) und dem
Xernel-Kernel. Wer ein Programm für Xernel schreibt, programmiert gegen genau
diese Schnittstelle — der Kernel wird **nie** von Hand verändert.

## Aufruf-Konvention

Nummern, Argumente und Bedeutung sind auf jeder Architektur gleich; nur die
Register unterscheiden sich.

| | x86_64 | AArch64 (seit 0.39) |
|---|---|---|
| Instruktion | `syscall` | `svc #0` |
| Nummer | `rax` | `x8` |
| Argumente | `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (Arg 1–6) | `x0`–`x5` (Arg 1–6) |
| Rückgabe | `rax` | `x0` |
| Zerstört | `rcx` und `r11` (durch die `syscall`-Instruktion) | nichts außer `x0` |

> x86_64: Das 4. Argument liegt in `r10`, **nicht** `rcx` — `syscall`
> überschreibt `rcx` mit der Rücksprungadresse.

**Stack beim Einsprung** (Programmstart und `THREAD_CREATE`): `sp % 16` ist
`xabi::ENTRY_SP_MOD16` — auf x86_64 8 (wie nach einem `call`), auf AArch64 0.
**Thread-Zeiger** (`SET_TLS`): x86_64 `fs`-Basis, AArch64 `TPIDR_EL0`.
**Fehlervektor** (`FAULT_INFO`, Feld `vector`): x86_64 die Vektornummer (14 =
#PF), AArch64 die Exception-Klasse aus `ESR_EL1` (0x24 = Data Abort aus EL0);
`code` ist dort das ganze `ESR_EL1`. Portabel ist das Feld `kind`.
**Zähler ohne Syscall (AArch64, seit 0.55):** der User-Mode darf
`CNTVCT_EL0` und `CNTFRQ_EL0` lesen (wie unter Linux; Go wartet damit in
Spin-Schleifen). Timer-Register und der physische Zähler bleiben dem Kernel.

## Syscall-Tabelle

| Nr | Name | Argumente | Rückgabe | Wirkung |
|----|------|-----------|----------|---------|
| 1 | `WRITE` | fd, ptr, len | #bytes / `u64::MAX` | Schreibt `len` Bytes ab User-Adresse `ptr` auf die Konsole (fd 1/2 → seriell). |
| 2 | `EXIT` | code | — | Beendet das Programm. |
| 3 | `DEBUG` | value | 0 | Druckt `value` als Hex (Register-Debugging). |
| 4 | `GET_TICKS` | — | ticks | Timer-Ticks seit Boot (grobe Uptime). |
| 5 | `SYSINFO` | which | wert / `u64::MAX` | which: 0 = RAM gesamt, 1 = RAM benutzt, 2 = Seitengröße (jeweils Bytes), 3 = CPUs vorhanden, 4 = Dauer eines `GET_TICKS`-Ticks in ns, 5 = Auflösung von `CLOCK_NS` in ns; seit 0.40 für Leck-Prüfungen: 6 = lebende Endpoints, 7 = lebende Notifications, 8 = Frame-Objekte, 9 = nicht beendete Threads/Prozesse, 10 = belegter Kernel-Heap in Bytes; seit 0.43 11 = Größe des Kernel-Heaps in Bytes (wächst bei Bedarf, schrumpft zurück); seit 0.47 12 = CPUs, die Xernel-Code erreicht haben (seit 0.48 führen alle Prozesse aus); seit 0.48 13 = Index der CPU, auf der der Aufrufer gerade läuft (0 = Startkern; nur eine Momentaufnahme, der Thread kann jederzeit wechseln); seit 0.53 14 = angemeldete Interrupt-Handler von Treibern, 15 = seit dem Start genommene Geräte-Interrupts (alle Leitungen). Konstanten: `xabi::nr::info`. |
| 6 | `READ` | fd, ptr, len | #bytes / `u64::MAX` | Liest Tastatur in den Puffer, **blockiert** bis ≥ 1 Byte da ist. |
| 7 | `READ_NB` | fd, ptr, len | #bytes (0 = leer) | Wie `READ`, aber **nie blockierend** (für Idle-/Animations-Loops). |
| 8 | `SBRK` | delta (i64) | alter Break / `u64::MAX` | Verschiebt den Heap-Break (Unix-`sbrk`); `delta = 0` fragt ab. |
| 9 | `FB_INFO` | ptr | 0 / `u64::MAX` | Mappt den Framebuffer in User-Space; schreibt `[addr, width, height, pitch, bpp]` (5×u64) nach `ptr`. |
| 10 | `GETPID` | — | pid | PID des aktuellen Prozesses. |
| 11 | `YIELD` | — | 0 | Gibt die CPU an den nächsten bereiten Prozess ab (kooperativ). |
| 12 | `PCI_READ` | bus, dev, func, offset | dword | Liest 32 Bit aus dem PCI-Config-Space (für User-Space-Treiber). |
| 13 | `IOMAP` | phys, len | user-vaddr / `u64::MAX` | Mappt Geräte-MMIO (eine PCI-BAR) uncached in den aufrufenden Prozess. **Gated:** braucht eine `IoMem`-Capability über `[phys, phys+len)`. |
| 14 | `DMA_ALLOC` | len, out_ptr | 0 / `u64::MAX` | Allokiert einen phys.-zusammenhängenden DMA-Puffer; schreibt `[user_vaddr, phys]` nach `out_ptr`. **Gated:** verrechnet gegen ein `Untyped`-Budget. |
| 15 | `PORT_IN` | port, size | wert / `u64::MAX` | Liest einen I/O-Port (size 1/2/4). **Gated:** braucht eine `IoPort`-Capability über den Port. |
| 16 | `PORT_OUT` | port, size, value | 0 / `u64::MAX` | Schreibt einen I/O-Port. **Gated:** braucht eine `IoPort`-Capability über den Port. |
| 17 | `CAP_IDENTIFY` | slot, out_ptr | 0 / `u64::MAX` | Beschreibt die Capability im eigenen CNode-Slot; schreibt `[type, a, b]` (3×u64, normalisiert) nach `out_ptr`. |
| 18 | `SEND` | ep_slot, word, cap_slot | 0 / `u64::MAX` | Sendet `word` (+ optional die Cap in `cap_slot`, sonst `u64::MAX`) über den Endpoint in `ep_slot`. **Seit 0.46 mit Rückstau:** ein Endpoint hält höchstens 64 gesendete Nachrichten (`QUEUE_MAX`, `XERNEL_QUEUE_MAX`); ist er voll, wartet `SEND` (blockiert echt), bis ein Empfänger eine nimmt — oder scheitert (`u64::MAX`), wenn der Endpoint stirbt. `CALL`s und Fehlerberichte des Kernels zählen nicht mit. | **Seit 0.34:** `Untyped`-Caps lassen sich nicht senden (Kopie = doppeltes Budget).
| 19 | `RECV` | ep_slot, out_ptr, dst_slot | 0 / `u64::MAX` | Blockiert bis eine Nachricht da ist; schreibt das Wort nach `out_ptr`, installiert eine mitgeschickte Cap in `dst_slot` (`u64::MAX` = verwerfen). |
| 20 | `SPAWN` | module, cap_slot | pid / `u64::MAX` | **Seit 0.32:** `module \| SPAWN_SUSPENDED` (Bit 63) erzeugt das Kind angehalten; es läuft erst nach `RESUME`. So setzt der Elternprozess Caps und Fehler-Handler ohne Wettlauf (gilt auch für `SPAWN_ENV`). Erzeugt einen neuen Prozess aus Programm-Image `module` (Boot-Modul-Index: 0 = `init.elf`, danach nach Dateiname sortiert; heute 1 = `libctest.elf`): eigener Adressraum, frisch gesäte Caps, als bereit eingehängt. Legt eine **`Process`-Capability** für das Kind in `cap_slot` des Aufrufers (`u64::MAX` = kein Handle) — ohne dieses Handle kann der Elternprozess sein Kind später nicht anfassen. **Seit 0.43 kostet jeder neue Prozess (auch `SPAWN_ENV`) und jeder Thread (`THREAD_CREATE`) den Aufrufer 32 KiB `Untyped`-Budget** für seinen Kernel-Stack; ohne Budget → `u64::MAX` (`[cap] DENY spawn/thread_create`). Das Budget kommt zurück, wenn der Stack nach dem Ende freigegeben wird. |
| 21 | `SIGNAL` | notif_slot, bits | 0 / `u64::MAX` | Signalisiert eine Notification: ODER-t `bits` in ihr Signal-Wort (nicht blockierend, akkumuliert). Braucht eine `Notification`-Capability in `notif_slot`. |
| 22 | `WAIT` | notif_slot | bits (≠0) / 0 | Blockiert, bis die Notification in `notif_slot` Bits ≠ 0 hat, gibt sie zurück und löscht sie. Das Readiness-Primitiv (epoll/kqueue-Form): ein `WAIT` deckt viele Quellen ab. `0` = keine Cap oder (seit 0.40) die Notification ist mit ihrem Erzeuger gestorben. |
| 23 | `FRAME_ALLOC` | pages, cap_slot, out_ptr | 0 / `u64::MAX` | Allokiert `pages` physisch-zusammenhängende, genullte Seiten, mappt sie in den Aufrufer, legt eine `Frame`-Capability in `cap_slot` und schreibt die User-Adresse nach `out_ptr`. **Gated:** verrechnet gegen das `Untyped`-Budget. Die Frame-Cap lässt sich per `SEND` granten → geteilter Speicher. **Seit 0.40 ein Frame-Objekt:** es lebt, solange irgendetwas es nennt — eine `Frame`-Cap in irgendeinem Prozess, eine Cap in einer wartenden Nachricht oder Antwort, eine Abbildung in einem noch bestehenden Adressraum — und wird freigegeben, sobald nichts mehr übrig ist (das Budget geht an den Zahler zurück). Die Adresse kommt aus einem Fenster pro Adressraum. Höchstens 2048 Seiten (8 MiB) pro Aufruf seit 0.51, vorher 64. |
| 24 | `MAP_FRAME` | cap_slot, out_ptr | 0 / `u64::MAX` | Mappt den von der `Frame`-Cap in `cap_slot` benannten Speicher in den Aufrufer und schreibt die User-Adresse nach `out_ptr`. Keine Budget-Verrechnung — die empfangende Hälfte von Shared Memory: zwei Prozesse, die dieselbe delegierte Frame-Cap mappen, sehen denselben RAM. |
| 25 | `SPAWN_ENV` | module, envp, len, cap_slot | pid / `u64::MAX` | Wie `SPAWN`, überträgt zusätzlich einen Environment-Block (`envp`, `len` Bytes) an das Kind, das ihn per `GETENVP` abruft. Die Env-Daten werden in den Kind-Adressraum an HEAP_START kopiert. Der Kernel deutet den Block nicht; die Konvention (`xstd::env`) ist `K=V\0 … \0` (leerer Eintrag beendet das Environment), **seit 0.44** optional gefolgt von den Argumenten `arg0\0 arg1\0 …` bis zum Blockende (`len`). |
| 26 | `GET_STATUS` | proc_slot | status / `u64::MAX` | Fragt den Zustand des Prozesses ab, den die `Process`-Cap in `proc_slot` benennt: `0` = running, `1` = exited. **Gated:** ohne `Process`-Cap `u64::MAX`. |
| 27 | `GETENVP` | out_ptr | 0 / `u64::MAX` | Schreibt `[envp, len]` (2×u64) des aktuellen Prozesses nach `out_ptr`. `envp` ist die User-Adresse des Environment-Blocks (bei `SPAWN_ENV` gesetzt, `0` wenn kein Env vorhanden), `len` ist die Größe in Bytes. |
| 28 | `LOG_READ` | proc_slot, out_ptr, max | bytes / `u64::MAX` | Liest und konsumiert bis zu `max` Bytes (max. 64 KiB) aus dem Log-Ringpuffer des Prozesses, den die `Process`-Cap in `proc_slot` benennt. **Gated.** |
| 29 | `KILL` | proc_slot, signal | 0 / `u64::MAX` | Sendet ein Signal an den Prozess, den die `Process`-Cap in `proc_slot` benennt: `15` = SIGTERM, `9` = SIGKILL. Markiert ihn als beendet mit dem entsprechenden Exit-Code. **Gated.** PID 0 (Root) kann nicht getötet werden. |
| 30 | `WAIT_PID` | proc_slot | exit_code / `u64::MAX` | Blockiert bis der Prozess beendet ist, den die `Process`-Cap in `proc_slot` benennt, und gibt seinen Exit-Code zurück (`256` = vom Kernel nach CPU-Exception getötet). **Gated.** | **Seit 0.36:** blockiert echt (vorher Yield-Schleife im Kernel, die den Timer anhielt).
| 31 | `CAP_GRANT` | proc_slot, src_slot, dst_slot | 0 / `u64::MAX` | Kopiert die eigene Capability aus `src_slot` in Slot `dst_slot` der CSpace des Prozesses, den die `Process`-Cap in `proc_slot` benennt. **Gated.** Die Delegation, die *kein* Handshake mit dem Kind braucht: ein frisch gespawntes Programm bekommt damit genau die Autorität, die es braucht — vorher hat es nur das geteilte Endpoint-Paar aus `seed_caps`. | **Seit 0.34:** eine `Untyped`-Cap wird **verschoben** statt kopiert (eine Kopie würde das Budget verdoppeln); zum Teilen erst `UNTYPED_SPLIT`.
| 32 | `CLOCK_NS` | — | ns / `u64::MAX` | Monotone Nanosekunden seit Timer-Start beim Boot. Der LAPIC-Timer wird beim Boot gegen den PIT (1,193182 MHz) gemessen; Auflösung = ein LAPIC-Zählschritt (`SYSINFO(5)`). Nimmt nie ab. Läuft durchgehend (Xernel kennt keinen Ruhezustand). `u64::MAX`, wenn die Kalibrierung fehlschlug. |
| 33 | `SYSINFO_STR` | which, buf, len | volle Länge / `u64::MAX` | Kopiert einen Text nach `buf` (auf `len` gekürzt, **ohne** NUL) und gibt die volle Länge zurück. which: 0 = Kernel-Version (`"Xernel 0.31.0 x86_64"`, Phase aus `docs/history/`), 1 = CPU-Name (CPUID), seit 0.50.1 2 = Kernel-Kommandozeile (`CMDLINE=` in `limine.cfg`, leer wenn keine; Boot-Parameter wie `net_drop=7`), seit 0.56 3 = die in den Kern einkompilierten Module, durch Komma getrennt (`names`), leer wenn keine. Konstanten: `xabi::nr::info_str`. |
| 34 | `ENDPOINT_NEW` | dst_slot | 0 / `u64::MAX` | Erzeugt einen neuen IPC-Endpoint und legt eine `Endpoint`-Cap dafür in `dst_slot`. **Gated:** kostet 256 Bytes `Untyped`-Budget (Kernel-Speicher ist auch Autorität). Höchstens 256 Endpoints **gleichzeitig** (seit 0.40: der Platz eines toten Endpoints wird wiederverwendet; die Cap nennt Platz **und Generation**, eine alte Cap erreicht nie den neuen Bewohner, sie liest sich als tot). **Seit 0.38 mit Lebensdauer:** der Endpoint lebt so lange wie der Prozess, der ihn erzeugt hat. Endet dieser, ist er **tot**: eingereihte Calls scheitern sofort (`CALL` → 2), `SEND`/`CALL` dorthin scheitern, Empfänger bekommen `u64::MAX`, `EP_STATUS` meldet 1. Die vorbelegten Endpoints 0–3 haben keinen Besitzer. |
| 35 | `FAULT_SET` | proc_slot, ep_slot | 0 / `u64::MAX` | Fatale Faults des Prozesses, den die `Process`-Cap in `proc_slot` benennt, werden an den Endpoint in `ep_slot` gemeldet (`u64::MAX` = abmelden). **Gated** auf beide Caps. Meldung: ein Wort `0xFA17 << 48 \| Art << 40 \| pid` plus eine `Process`-Cap für den toten Prozess (`xabi::nr::fault`). Der Prozess wartet nicht auf Bestätigung, er ist bei der Meldung schon beendet (`EXIT_FAULT`). | **Seit 0.34:** `proc_slot = xabi::nr::SELF` (`u64::MAX − 1`) meldet die **eigenen** Faults — ohne Process-Cap, ohne Supervisor. **Seit 0.35:** die Badge des Endpoint-Caps, das an `FAULT_SET` übergeben wurde, steht auf der Meldung (`RECV_BADGED`/`RECV_MSG`) — so weiß ein Berichtsdienst fälschungssicher, wessen Absturz es ist.
| 36 | `FAULT_INFO` | proc_slot, out_ptr | 0 / `u64::MAX` | Schreibt `[Art, Adresse, ip, Fehlercode, Vektor]` (5×u64) über den Fault, der den Prozess in `proc_slot` getötet hat. Art: 1 = Page-Fault (Adresse = Datenadresse), 2 = Schutzverletzung, 3 = ungültiger Befehl, 4 = Arithmetik, 5 = sonstiges. `u64::MAX`, wenn er nicht an einem Fault starb. **Gated.** |
| 37 | `RESUME` | proc_slot | 0 / `u64::MAX` | Startet ein Kind, das mit `SPAWN_SUSPENDED` erzeugt wurde. `u64::MAX`, wenn es nicht angehalten ist. **Gated.** |
| 38 | `CAP_MINT` | src_slot, dst_slot, badge | 0 / `u64::MAX` | Kopiert die **unbadged** `Endpoint`-Cap aus `src_slot` mit fester Badge (≠ 0) nach `dst_slot`. Wer über die Kopie sendet, ist beim Empfänger an dieser Badge erkennbar; der Halter kann sie nicht ändern. Eine badged Cap lässt sich nicht erneut minten. |
| 39 | `RECV_BADGED` | ep_slot, out_ptr, dst_slot | 0 / `u64::MAX` | Wie `RECV`, schreibt aber `[word, badge]` (2×u64): die Badge der Cap, über die gesendet wurde (0 = unbadged, z. B. Kernel-Meldungen). Damit unterscheidet ein Server seine Clients fälschungssicher. |
| 40 | `CAP_MOVE` | src_slot, dst_slot | 0 / `u64::MAX` | Verschiebt eine Cap innerhalb der eigenen CSpace (`dst_slot` muss frei sein). |
| 41 | `CAP_DELETE` | slot | 0 / `u64::MAX` | Entfernt die Cap aus einem eigenen Slot. Nur diese Kopie — andere Kopien bleiben (noch kein Revoke). War es die letzte Referenz auf ein Frame-Objekt, wird es freigegeben (seit 0.40). |
| 42 | `CALL` | ep_slot, msg_ptr, cap_slot, recv_slot | 0 / 2 / `u64::MAX` | Sendet die Nachricht an `msg_ptr` (`xabi::ipc::Msg`, 128 Bytes: Wort + bis zu 104 Bytes Nutzlast, + optional die Cap in `cap_slot`) und **blockiert bis zur Antwort**. Die Antwort überschreibt die Nachricht, eine mitgeschickte Cap landet in `recv_slot`. **2** (seit 0.38) = niemand wird antworten: der Endpoint ist tot, der Empfänger ist mit dem Call gestorben (seine Reply-Caps werden beim Ende abgeräumt) oder konnte nicht antworten (Empfang per altem `RECV`); die Nachricht trägt dann Wort `u64::MAX` ohne Nutzlast (wie vor 0.38, als die Rückgabe 0 war). |
| 43 | `RECV_MSG` | ep_slot, msg_ptr, dst_slot, reply_slot | 0 / `u64::MAX` | Blockiert für eine Nachricht; schreibt sie samt Badge des Senders nach `msg_ptr`, eine mitgeschickte Cap nach `dst_slot`, und — wenn der Sender in `CALL` wartet — eine einmalige **`Reply`-Cap** nach `reply_slot`. Beide Slots müssen frei sein (oder `u64::MAX`); das wird geprüft, **bevor** eine Nachricht entnommen wird. |
| 44 | `REPLY` | reply_slot, msg_ptr, cap_slot | 0 / `u64::MAX` | Beantwortet den Call hinter der `Reply`-Cap (die dabei verbraucht wird). Gilt nur für genau diesen Call (pid + Sequenznummer); `u64::MAX`, wenn der Aufrufer weg oder schon beantwortet ist. |
| 45 | `UNTYPED_SPLIT` | src_slot, dst_slot, bytes | 0 / `u64::MAX` | Verschiebt `bytes` Budget aus der `Untyped`-Cap in `src_slot` in eine neue `Untyped`-Cap in `dst_slot`. Die Summe bleibt gleich. Seit 0.40 merkt sich die neue Cap ihren Ursprung: endet ihr späterer Halter, fließen der unverbrauchte Rest **und** die Kosten der dabei freigegebenen Objekte dorthin zurück (ist der Ursprung selbst schon tot, an dessen Ursprung). |
| 46 | `IMAGE_FIND` | name_ptr, len | Index / `u64::MAX` | Boot-Image-Index des Moduls mit diesem Dateinamen (z. B. `vfs.elf`) für `SPAWN`. Programme hängen damit nicht mehr an der Sortierung der Module. Seit 0.56 folgen hinter den Boot-Modulen die **Kern-Module**: ein in den Kern einkompilierter Dienst steht für sein Image (`names.elf`), `SPAWN` startet ihn dann als Kern-Thread statt als Prozess — für den Aufrufer ohne Unterschied. |
| 47 | `THREAD_CREATE` | entry, stack_top, arg | tid / `u64::MAX` | Neuer Thread im eigenen Prozess: gleicher Adressraum, gleiche Caps, gleicher Heap; Start bei `entry` mit `sp = stack_top` (`% 16 == xabi::ENTRY_SP_MOD16`: x86_64 8, AArch64 0) und `arg` im ersten Argumentregister (`rdi` / `x0`). Höchstens 16 lebende Threads pro Prozess. |
| 48 | `THREAD_EXIT` | code | — / `u64::MAX` | Beendet den aufrufenden Thread. Der Hauptthread darf nicht (`u64::MAX`): er beendet den Prozess mit `EXIT`, was alle Threads mitnimmt. `EXIT`, ein Absturz und `KILL` beenden immer die ganze Thread-Gruppe. |
| 49 | `THREAD_JOIN` | tid | Exit-Code / `u64::MAX` | Wartet (echt blockierend) auf einen Thread des eigenen Prozesses. |
| 50 | `SET_TLS` | base | 0 / `u64::MAX` | Setzt den Thread-Zeiger (x86_64: FS-Base) des aufrufenden Threads; wird bei jedem Wechsel mitgeschaltet. |
| 51 | `WAIT_ON` | addr, expected, timeout_ns | 0 / 1 / 2 / `u64::MAX` | Das futex-Primitiv: steht an `addr` (u32, 4-ausgerichtet) noch `expected`, schläft der Thread bis `WAKE(addr)` (0) oder bis `timeout_ns` vergangen sind (1; `u64::MAX` = ohne Grenze). 2 = der Wert war schon ein anderer. Prüfen und Einschlafen sind atomar. |
| 52 | `WAKE` | addr, n | geweckt | Weckt bis zu `n` Threads, die im selben Adressraum auf `addr` warten. |
| 53 | `GETTID` | — | tid | Id des aufrufenden Threads (`GETPID` liefert in jedem Thread die Prozess-Id). |
| 54 | `NOTIFICATION_NEW` | dst_slot | 0 / `u64::MAX` | Legt eine Notification an (keine Bits gesetzt) und legt eine `Notification`-Cap in `dst_slot`. **Gated:** kostet 64 Bytes des eigenen `Untyped`. Höchstens 256 gleichzeitig. Seit 0.40 lebt sie so lange wie ihr Erzeuger (wie ein Endpoint); danach wird ihr Platz unter neuer Generation wiederverwendet, Wartende kehren zurück. |
| 55 | `WAIT_TIMEOUT` | notif_slot, timeout_ns | Bits / 0 / `u64::MAX` | Wie `WAIT`, aber höchstens `timeout_ns` lang (`u64::MAX` = ohne Grenze, 0 = nur nachsehen). 0 = Zeit abgelaufen; `u64::MAX` = keine Notification-Cap oder Notification gestorben. |
| 56 | `RECV_TIMEOUT` | ep_slot, msg_ptr, dst_slot, reply_slot, timeout_ns | 0 / 1 / `u64::MAX` | `RECV_MSG` mit Zeitlimit: 0 = Nachricht empfangen, 1 = keine kam in `timeout_ns` (`u64::MAX` = ohne Grenze, 0 = nur nachsehen). Bei 1 wird nichts aus der Warteschlange genommen. |
| 57 | `EP_BIND` | ep_slot, notif_slot, bits | 0 / `u64::MAX` | Bindet einen Endpunkt an eine Notification: jede dort ankommende Nachricht signalisiert zusätzlich `bits` (≠ 0). Ein `WAIT` deckt so viele Endpunkte ab (`poll`). Schon wartende Nachrichten signalisieren sofort. `notif_slot = u64::MAX` löst die Bindung; eine neue Bindung ersetzt die alte. Braucht beide Caps. |
| 58 | `CALL_TIMEOUT` | ep_slot, msg_ptr, cap_slot, recv_slot, timeout_ns | 0 / 1 / 2 / `u64::MAX` | `CALL` mit Zeitlimit (`u64::MAX` = keins). 1 = keine Antwort in der Zeit: eine Anfrage, die noch kein Empfänger genommen hat, wird zurückgezogen; eine schon genommene kann noch ausgeführt werden, ihre späte Antwort wird verworfen. 2 = niemand wird antworten (s. `CALL`). |
| 59 | `EP_STATUS` | ep_slot | 0 / 1 / `u64::MAX` | 1 = der Endpoint ist tot (sein Erzeuger hat geendet), 0 = lebt. Für Register wie den Namensdienst, die veraltete Einträge abräumen. |
| 60 | `IOPORT_DERIVE` | src_slot, dst_slot, base, count | 0 / `u64::MAX` | Legt in `dst_slot` eine `IoPort`-Cap für die Ports `[base, base+count)` an, abgeleitet aus der `IoPort`-Cap in `src_slot`. Der Bereich muss ganz in der Quelle liegen — Ableiten macht nur **enger**. So gibt ein Elternprozess einem Treiber genau die Register seines Geräts statt des ganzen I/O-Fensters (seit 0.41). |
| 61 | `REALTIME` | — | ns / `u64::MAX` | **Seit 0.45:** Wanduhr in Nanosekunden seit 1970-01-01 UTC; `u64::MAX`, wenn das Datum unbekannt ist. Ohne Autorität lesbar. Startwert ist das Datum der Firmware beim Boot (von Limine, auf Sekunden genau), danach läuft sie mit `CLOCK_NS`. |
| 62 | `REALTIME_SET` | clock_slot, ns | 0 / `u64::MAX` | **Seit 0.45, gated:** stellt die Wanduhr auf `ns`. Braucht eine `Clock`-Capability (`CapType` 14) in `clock_slot`; der Root bekommt sie vom Kernel in Slot 63 (`xabi::cap::ROOT_CLOCK_SLOT`) und kann sie weitergeben. |
| 63 | `SEND_TIMEOUT` | ep_slot, word, cap_slot, timeout_ns | 0 / 1 / `u64::MAX` | **Seit 0.46:** `SEND`, das höchstens `timeout_ns` auf Platz in einer vollen Warteschlange wartet (0 = nur versuchen, `u64::MAX` = ohne Grenze). 1 = blieb voll, nichts gesendet. |
| 64 | `TOKEN_NEW` | dst_slot | 0 / `u64::MAX` | **Seit 0.50:** legt ein **Lebenszeichen** des Aufrufers in `dst_slot`: eine `Token`-Capability (`CapType` 15), die genau diesen Prozess nennt. Kostet nichts (kein Kernel-Objekt, kein Budget). Sie gewährt keine Autorität über den Prozess — nur die Frage, ob er noch lebt. Man gibt sie einem Server (`SEND`/`CALL` kopiert sie), damit er merkt, wenn sein Client endet: per `EXIT`, Absturz oder `KILL`. |
| 65 | `TOKEN_STATUS` | slot | 0 / 1 / `u64::MAX` | **Seit 0.50:** 0 = der Prozess hinter dem `Token` in `slot` lebt (auch blockiert oder angehalten), 1 = er hat geendet. PIDs werden nie wiederverwendet, die Antwort betrifft nie einen Nachfolger. `u64::MAX` = kein Token im Slot. |
| 66 | `IOMEM_DERIVE` | src_slot, dst_slot, base, len | 0 / `u64::MAX` | **Seit 0.51, gated:** legt in `dst_slot` eine `IoMem`-Cap für `[base, base+len)` an, abgeleitet aus der `IoMem`-Cap in `src_slot` — das MMIO-Gegenstück zu `IOPORT_DERIVE`. `base` und `len` müssen seitenausgerichtet sein (`IOMAP` bildet ganze Seiten ab) und ganz in der Quelle liegen. So bekommt ein Treiber genau das Register-BAR seines Geräts. |
| 67 | `FRAME_PHYS` | frame_slot | phys / `u64::MAX` | **Seit 0.51, gated:** die physische Adresse des Speichers hinter der `Frame`-Cap in `frame_slot`. Nur für Prozesse mit Geräte-Autorität (irgendeine `IoMem`- oder `IoPort`-Cap): ein Treiber lässt sein Gerät dann direkt einen Frame lesen, den er mit Clients teilt (ohne Kopie). Ohne Gerät wäre die Adresse nur ein Leck über das Speicherlayout. |
| 68 | `PCI_COMMAND` | bus, dev, func, bits | altes Register / `u64::MAX` | **Seit 0.51, gated:** setzt die Bits 0–2 des PCI-Befehlsregisters (I/O-Dekodierung, Speicher-Dekodierung, Bus-Master) auf `bits` (0–7). Nur erlaubt, wenn die Caps des Aufrufers schon eines der BARs des Geräts abdecken: wer ein Gerät betreiben darf, darf es ein- und ausschalten. Sonst bleibt der Config-Space für User-Space nur lesbar — freies Schreiben könnte ein BAR über RAM legen. |
| 69 | `IRQ_ATTACH` | bus, dev, func, notif_slot, bits, dst_slot | Leitung / `u64::MAX` | **Seit 0.53, gated:** hängt die Interrupt-Leitung (INTx) des PCI-Geräts an die `Notification` in `notif_slot`: jeder Interrupt signalisiert `bits`. Erlaubt wie `PCI_COMMAND` nur, wenn die Caps des Aufrufers eines der BARs abdecken. Legt eine `IrqHandler`-Cap (`CapType` 9) in `dst_slot` und liefert die Hardware-Leitung (x86: GSI, Arm: INTID). Nach jedem Interrupt bleibt die Leitung maskiert, bis **alle** Handler auf ihr `IRQ_ACK` gerufen haben (Leitungen sind teilbar und pegelgesteuert). Handler leben bis zum Ende des Prozesses. Nur Bus 0; x86: QEMU `q35` (ICH9, Plätze 0–24), Arm: QEMU `virt`. |
| 70 | `IRQ_ACK` | handler_slot | 0 / `u64::MAX` | **Seit 0.53:** das Gerät hinter der `IrqHandler`-Cap ist bedient (es hat seine Leitung gesenkt, bei virtio: ISR gelesen); die Leitung wird demaskiert, sobald alle Handler auf ihr quittiert haben. |

Unbekannte Nummern liefern `u64::MAX`. Die **gated** Syscalls (13–16, 23, 26, 28–31, 34–38, 42–45, 54, 57, 60, 62, 66–70) prüfen
eine Capability des aufrufenden Prozesses und liefern `u64::MAX` ohne Wirkung,
wenn sie fehlt — es gibt keine ambiente Hardware-Autorität. Mit `CAP_IDENTIFY` kann
ein Prozess seine eigenen Capabilities aufzählen (nur die eigenen — keine
globale Sicht).

**Autorität über andere Prozesse.** Ein Prozess kann einen anderen nur anfassen,
wenn er eine **`Process`-Capability** für ihn hält — `SPAWN`/`SPAWN_ENV` geben sie
dem Elternprozess zurück. Es gibt keinen Weg, aus einer PID Autorität zu machen:
`KILL`, `WAIT_PID`, `GET_STATUS`, `LOG_READ` und `CAP_GRANT` nehmen alle einen
Cap-Slot, keine PID. Wie jede Capability lässt sie sich per `SEND` weiterreichen —
so bekommt ein Monitoring-Dienst ein Handle, ohne selbst spawnen zu müssen.

**User-Zeiger.** Jeder Zeiger, den ein Syscall entgegennimmt, wird nicht nur
gegen den User-Adressbereich geprüft, sondern Seite für Seite gegen die
Page-Tables: vorhanden, `USER_ACCESSIBLE`, bei schreibenden Syscalls auch
schreibbar. Ein ungemappter oder fremder Zeiger liefert `u64::MAX` — der Kernel
faultet nicht im Namen des Aufrufers.

**Abstürze.** Löst ein Prozess eine CPU-Exception aus (`#PF`, `#GP`, `#UD`, …),
beendet der Kernel **nur diesen Prozess** und läuft weiter. Sein Exit-Code ist
dann `256` (`EXIT_FAULT`) — außerhalb dessen, was `EXIT` selbst übergeben kann,
sodass `WAIT_PID` "abgestürzt" von "regulär beendet" unterscheidet.

**Cap-Slots (seit 0.50: 128 pro Prozess, vorher 64).** Feste Belegungen:
0–2 Root-Autorität (nur pid 0), 3–5 die vorbelegten Endpunkte/Notification,
6 Namensdienst, 7 Budget (Konvention für Kinder), 63 `Clock` (nur pid 0).
xlibc vergibt 32–95 per `xernel_slot_alloc` und hält 125–127 für die
Datei-Sitzung.

> Jeder Prozess läuft in seinem **eigenen Adressraum** (eigene Page-Table) —
> Speicher ist zwischen Prozessen isoliert. Prozesse laufen **verzahnt**
> (kooperatives Multitasking über `YIELD`).

## Bibliotheken statt Handarbeit

Die Nummern oben stehen maschinenlesbar in `libs/xabi/src/nr.rs`; der Kernel
prüft beim Bauen per `const`-Assert, dass seine eigenen Konstanten damit
übereinstimmen. `xabi::syscall::raw` enthält die Syscall-Instruktion je Architektur,
`xstd` sichere Rust-Wrapper darüber, `xlibc` die C-Schicht (siehe
[xlibc](xlibc.md)). Wer ein Programm schreibt, nimmt eine dieser Schichten; die
Vorlage unten zeigt, was darunter passiert.

## Minimaler Rust-Wrapper (Kopiervorlage)

```rust
use core::arch::asm;

#[inline]
fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    let ret: u64;
    unsafe {
        asm!("syscall",
             inlateout("rax") nr => ret,
             in("rdi") a1, in("rsi") a2, in("rdx") a3,
             lateout("rcx") _, lateout("r11") _,
             options(nostack));
    }
    ret
}

fn write(s: &[u8])       { syscall3(1, 1, s.as_ptr() as u64, s.len() as u64); }
fn exit(code: u64) -> !  { syscall3(2, code, 0, 0); loop {} }
fn ticks() -> u64        { syscall3(4, 0, 0, 0) }
fn sysinfo(w: u64) -> u64 { syscall3(5, w, 0, 0) }
fn read(buf: &mut [u8]) -> u64    { syscall3(6, 0, buf.as_mut_ptr() as u64, buf.len() as u64) }
fn read_nb(buf: &mut [u8]) -> u64 { syscall3(7, 0, buf.as_mut_ptr() as u64, buf.len() as u64) }
fn sbrk(delta: i64) -> u64        { syscall3(8, delta as u64, 0, 0) }
fn fb_info(out: &mut [u64; 5]) -> u64 { syscall3(9, out.as_mut_ptr() as u64, 0, 0) }
fn spawn_env(module: u64, envp: *const u8, len: u64) -> u64 { syscall3(25, module, envp as u64, len) }
fn get_status(pid: u64) -> u64     { syscall3(26, pid, 0, 0) }
fn getenvp(out: &mut [u64; 2]) -> u64 { syscall3(27, out.as_mut_ptr() as u64, 0, 0) }
fn log_read(pid: u64, out: &mut [u8], max: u64) -> u64 { syscall3(28, pid, out.as_mut_ptr() as u64, max) }
fn kill(pid: u64, signal: u64) -> u64 { syscall3(29, pid, signal, 0) }
fn wait_pid(pid: u64) -> u64 { syscall3(30, pid, 0, 0) }
```

## Grafik (Framebuffer)

`FB_INFO` füllt `[addr, width, height, pitch, bpp]` und mappt den Framebuffer
user-schreibbar. Pixel (32 bpp, `0x00RRGGBB`) zeichnen:

```rust
let mut fb = [0u64; 5];
if fb_info(&mut fb) == 0 {
    let (addr, w, h, pitch) = (fb[0], fb[1], fb[2], fb[3]);
    let stride = (pitch / 4) as usize;        // Pixel pro Zeile
    let buf = addr as *mut u32;
    unsafe { buf.add(y * stride + x).write_volatile((r << 16) | (g << 8) | b); }
}
```

## Pointer-Regeln (WRITE / READ)

Der Kernel liest/schreibt den Puffer direkt im gemeinsamen Adressraum. Validiert
wird: `ptr != 0`, `len ≤ 1 MiB`, und `ptr`/`ptr+len` liegen in der unteren
kanonischen Hälfte (`< 0x0000_8000_0000_0000`). Sonst `u64::MAX`. Der Bereich
muss im Programm gemappt sein (eigenes `.rodata`/`.data`/Stack/Heap).

## Dynamischer Speicher

Mit `SBRK` lässt sich ein `#[global_allocator]` bauen → `Vec`, `String`, `Box`
usw. Die Heap-Region liegt bei `0x1000_0000` und wächst nach oben; Pages werden
lazy gemappt (nur Angefasstes kostet RAM).

## Laufzeit-Umgebung eines Programms

- x86_64, **Ring 3**, Interrupts an (Timer tickt im Hintergrund).
- Statische ELF, gelinkt ab **`0x400000`**, Entry `_start`.
- **SSE/FPU verfügbar** (normaler x86_64-Build möglich, kein Soft-float-Zwang).
- Stack: 64 KiB, ABI-korrekt ausgerichtet (`rsp % 16 == 8` bei Eintritt).
- Kein `std`. `alloc` ist über `SBRK` möglich.
- Prozesse: `SPAWN` erzeugt einen neuen Prozess; `SPAWN_ENV` zusätzlich mit
  Environment-Variablen; `GET_STATUS` fragt den Zustand eines Prozesses ab;
  `GETENVP` ruft das Env im Kind ab; `LOG_READ` liest den stdout/stderr-Log
  eines Prozesses (Ring-Buffer, 64 KiB); `KILL` beendet einen Prozess per
  Signal (SIGTERM/SIGKILL); `WAIT_PID` blockiert bis ein Kind beendet ist und
  liefert den Exit-Code.
- Noch **nicht** verfügbar: Dateisystem-*Syscalls* (XernelFS ist eine Ring-3-
  Bibliothek über die Block-Primitive). Die Wanduhr gibt es seit 0.45
  (`REALTIME`), aber keine Zeitzonen.

## Namensdienst-Protokoll (Dienst, kein Syscall)

Der Namensdienst (`servers/names`, Protokoll `libs/xstd/src/names.rs`) wird
per `CALL` angesprochen; das Wort ist die Op, `data` trägt den Namen
(höchstens 64 Bytes), die Antwort ist 0 oder ein negatives Errno.

| Op | Name | Daten / Cap | Antwort |
|---|---|---|---|
| 1 | `REGISTER` | Name, Cap mitgesendet | 0, `EEXIST` |
| 2 | `LOOKUP` | Name | 0 + Cap, `ENOENT` |
| 3 | `UNREGISTER` | Name | 0, `EPERM` (nur wer registriert hat) |
| 4 | `AWAIT` (seit 0.57) | 8 Bytes Zeitlimit in ms (LE), dann der Name | 0 + Cap, sobald der Name registriert ist; `ETIMEDOUT` nach dem Zeitlimit; `EBUSY`, wenn schon 16 warten |

`AWAIT` ersetzt das Abfragen in einer Schleife: wer auf einen Dienst wartet,
der gerade startet, wartet auf das Ereignis „registriert“, nicht eine feste
Zahl von Versuchen (die je nach Rechner zu kurz ist, s. 0.57.0). Rust:
`xstd::names::await_name`, C: `xernel_name_await`.

## Speicher-Layout (User-Sicht)

| Bereich | Adresse |
|---|---|
| Programm-Image (Code/Daten) | ab `0x0040_0000` (4 MiB) |
| User-Stack (64 KiB) | bis `0x0081_0000` (8 MiB) |
| Heap (per `SBRK`) | ab `0x1000_0000` (256 MiB) |
| Geräte-MMIO (`IOMAP`) | `0x5000_0000`–`0x6000_0000` |
| DMA-Puffer (`DMA_ALLOC`) | `0x6000_0000`–`0x7000_0000` |
| Geteilter Speicher (`FRAME_ALLOC`/`MAP_FRAME`) | `0x7000_0000`–`0x8000_0000` |
| Kernel (für Ring 3 gesperrt) | obere Hälfte (`0xffff_…`) |
