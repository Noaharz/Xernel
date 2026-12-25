# xlibc — C auf Xernel

`xlibc` (`Xernel/libs/xlibc`) ist Xernels eigene C-Bibliothek: eine POSIX-/ISO-C-
Schicht im User-Space, geschrieben in Rust, mit C-ABI und eigenen Headern. Sie
steht auf Xernels **eigenen** Syscalls — keine Linux-Emulation, kein glibc-Erbe.

```
C-Programm -> xlibc (C-ABI, errno) -> xstd (native Rust-API) -> xabi (Syscall-Nummern, `syscall`) -> Kernel
```

Stand 0.38.0: ein Fundament, keine vollständige libc. Verifiziert durch
`userland/libctest` (52 Prüfungen, läuft bei jedem `cargo xtask run --test`).

## Was es gibt

| Header | Inhalt |
|---|---|
| `string.h` | `mem{cpy,move,set,cmp,chr}`, `str{len,nlen,cmp,ncmp,cpy,ncpy,cat,ncat,chr,rchr,str,spn,cspn,dup,ndup,error}` |
| `ctype.h` | `is{alpha,digit,alnum,xdigit,upper,lower,space,punct,graph,print,cntrl}`, `to{upper,lower}` („C"-Locale) |
| `stdlib.h` | `malloc`, `calloc`, `realloc`, `free`, `exit`, `_Exit`, `abort`, `atexit`, `getenv`, `atoi`, `atol`, `strto{l,ll,ul,ull}`, `abs`, `labs`, `llabs`, `qsort`, `bsearch` |
| `stdio.h` | `stdin`/`stdout`/`stderr`; `printf`, `fprintf`, `snprintf`, `sprintf` + `v`-Varianten; `fopen`, `fclose`, `fread`, `fwrite`, `fseek`, `ftell`, `rewind`, `feof`, `ferror`, `clearerr`, `fileno`, `remove`; `fputc`, `putc`, `putchar`, `fputs`, `puts`, `fflush`, `fgetc`, `getc`, `getchar`, `fgets`, `perror` |
| `unistd.h` | `sleep`, `usleep`, `read`, `write`, `pread`, `pwrite`, `lseek`, `close`, `ftruncate`, `fsync`, `unlink`, `rmdir`, `access`, `getcwd`, `_exit`, `getpid`, `sbrk`, `isatty`, `sysconf` (`_SC_PAGESIZE`, `_SC_NPROCESSORS_CONF`/`_ONLN` — seit 0.48 die CPUs, die Prozesse ausführen, `_SC_PHYS_PAGES`/`_SC_AVPHYS_PAGES`), `environ` |
| `sched.h` | `sched_yield`, `sched_getcpu` (seit 0.48: Index der CPU, auf der der Aufrufer gerade läuft) |
| `pthread.h` | `pthread_create/join/detach/self/equal/exit`, Attribute (detach, Stackgröße), Mutex (normal/rekursiv/errorcheck, `trylock`), Condition Variables (`wait`, `timedwait` auf `CLOCK_MONOTONIC`, `signal`, `broadcast`), `pthread_once`, Keys (`getspecific`/`setspecific`, Destruktoren) |
| `time.h` | `nanosleep`, `clock_gettime`, `clock_getres` für `CLOCK_MONOTONIC`/`CLOCK_BOOTTIME` und seit 0.45 `CLOCK_REALTIME` (UTC); `clock_settime` (nur mit `Clock`-Cap in Slot 63, sonst `EPERM`), `time`, `difftime`, `gmtime(_r)`, `localtime(_r)` (= UTC: keine Zeitzonen), `timegm`, `mktime`, `struct tm` im glibc-Layout |
| `sys/time.h` | `struct timeval`, `gettimeofday` (seit 0.45; `tz` wird ignoriert) |
| `sys/utsname.h` | `uname` (`sysname` "Xernel", `release` = Phase, `version` = CPU-Name, `machine`) |
| `fcntl.h` | `open` (`O_RDONLY/WRONLY/RDWR/CREAT/EXCL/TRUNC/APPEND/DIRECTORY`, glibc-Werte), `creat`; seit 0.50 `fcntl` (`F_GETFL/F_SETFL` mit `O_NONBLOCK` für Sockets, `F_GETFD/F_SETFD` ohne Wirkung) |
| `poll.h`, `sys/select.h` (seit 0.50) | `poll` (`POLLIN/OUT/ERR/HUP/NVAL`), `select` mit `fd_set` (`FD_SETSIZE` 64 = Größe der Descriptor-Tabelle). Sockets warten im Netz-Server; Dateien und Konsole gelten als immer bereit; Ausnahme-Mengen melden nie etwas |
| `sys/stat.h` | `stat`, `lstat`, `fstat`, `mkdir`, `S_IS*`; `struct stat` im x86_64-glibc-Layout (Zeiten und uid/gid = 0) |
| `dirent.h` | `opendir`, `readdir`, `rewinddir`, `closedir`; `struct dirent` im glibc-Layout (`d_type` = `DT_REG`/`DT_DIR`) |
| `sys/socket.h`, `netinet/in.h`, `arpa/inet.h` (seit 0.42) | `socket` (`AF_INET`, `SOCK_STREAM`, seit 0.49 `SOCK_DGRAM`), `connect`, `send`, `recv`, `setsockopt` (`SO_RCVTIMEO`, wirkt auch auf `accept`; `SO_REUSEADDR` ohne Wirkung), `htons/ntohs/htonl/ntohl`, `inet_pton`, `inet_addr`; seit 0.49 `bind`, `listen`, `accept`, `sendto`, `recvfrom`, `getsockname`, `getpeername`, `MSG_DONTWAIT`, `inet_ntop`, `inet_ntoa`, `INADDR_ANY/LOOPBACK`; seit 0.50 `shutdown` (`SHUT_RD/WR/RDWR`), `getsockopt` (`SO_ERROR`, `SO_TYPE`, `SO_RCVTIMEO`), `SOCK_NONBLOCK`, UDP bis 8192 Bytes (IP-Fragmente), `ECONNREFUSED` auf verbundenem UDP nach ICMP „Port unreachable“; `read`/`write`/`close` gehen auch auf Sockets. Bedient vom Netz-Server `"net"`. Eine Sitzung pro laufendem Aufruf (Pool bis 4), Sockets gehören dem Prozess und werden bei `exit` geschlossen — seit 0.50 auch bei Absturz oder `KILL` (die Sitzung trägt ein Lebenszeichen) |
| `netdb.h` (seit 0.49) | `getaddrinfo` (IPv4, `AI_PASSIVE`, `AI_NUMERICHOST`; Dienste als Zahl oder seit 0.50 als bekannter Name wie `"http"`), `freeaddrinfo`, `gai_strerror`, `gethostbyname` (statisches Ergebnis), `h_errno`. Reihenfolge: Punktadresse direkt, `localhost`, seit 0.50 `/etc/hosts` (erste 4 KiB) und ein Cache (16 Namen, TTL der Antwort, höchstens 1 h), dann DNS-Anfrage (A-Records) über UDP an den DNS-Server aus DHCP oder `XERNEL_DNS=a.b.c.d[:port]`; `xernel_dns_cache_hits()` zählt Cache-Treffer; seit 0.54 `xernel_net_interrupts()`: Interrupts der Netzwerkkarte bisher (−1/`EOPNOTSUPP`, wenn der Netz-Server sie abfragt) |
| `errno.h` | `EPERM ENOENT EIO EBADF ENOMEM EACCES EFAULT EBUSY EEXIST ENOTDIR EISDIR EINVAL EMFILE EFBIG ENOSPC ESPIPE EPIPE ERANGE ENAMETOOLONG ENOSYS ENOTEMPTY`, seit 0.42 `ENOTSOCK EPROTONOSUPPORT EAFNOSUPPORT ECONNRESET EISCONN ENOTCONN ETIMEDOUT ECONNREFUSED EHOSTUNREACH`, seit 0.57.3 `ENETUNREACH` (Ziel außerhalb des Netzes, kein Gateway) (klassische Unix-Werte, eine Quelle: `xstd::vfs::err`) |

`stddef.h`, `stdint.h`, `stdarg.h`, `stdbool.h`, `limits.h` liefert clang selbst.

**printf:** Flags `- + space # 0`, Breite/Präzision (auch `*`), Längen
`hh h l ll z j t`, Konvertierungen `d i u o x X c s p n %` und seit 0.37
`f F e E g G` für `double`, korrekt gerundet (die Ziffern liefert `core::fmt`).
Auf x86_64 ist C-Code soft-float (`-mgeneral-regs-only`): ein `double` reist
als Bitmuster in einem Allzweckregister, Rechnen geht über compiler-rt-Routinen.
Auf AArch64 (seit 0.39) gilt das normale AAPCS64 mit Hardware-FP: ein `double`
kommt in einem Vektorregister, der Kernel sichert die FP-Register beim
Kontextwechsel.

**Plattformunterschiede (seit 0.39):** `char` ist auf AArch64 **vorzeichenlos**
(wie überall auf Arm), auf x86_64 vorzeichenbehaftet; xlibc folgt dem
(`types.rs`). `struct stat` und `struct dirent` haben auf beiden Architekturen
dasselbe Layout (das von x86_64-glibc) — innerhalb von Xernel konsistent, aber
auf AArch64 nicht binärgleich mit glibc.
Nicht unterstützt: `%a`, `%Lf`. Eine nicht unterstützte Konvertierung wird
wörtlich ausgegeben.

## Semantik, die man kennen muss

- **Deskriptoren:** 0 (Tastatur), 1 und 2 (serielle Konsole) sind fest; ab 3
  sind es Dateien beim VFS-Server. xlibc findet ihn selbst: die
  Umgebungsvariable `XERNEL_NAMES=<slot>` nennt den Cap zum Namensdienst, dort
  steht `"vfs"`; xlibc öffnet beim ersten Dateizugriff eine Sitzung. Ohne
  Namensdienst liefert jeder Dateiaufruf `ENOSYS` — es gibt kein ambientes
  Dateisystem.
- **Cap-Slots:** xlibc belegt seit 0.50 125–127 selbst (VFS, Sitzung, Rahmen;
  vorher 61–63) und vergibt 32–95 über `xernel_slot_alloc()`. Ein Programm sollte eigene feste Slots
  unterhalb von 32 wählen.
- **Dateisystem:** flüchtige Ramdisk; max. 1 MiB pro Datei, 32 offene Dateien
  pro Prozess. Kein Arbeitsverzeichnis (`getcwd` = "/", relative Pfade ab "/"),
  keine Rechte (`mode` wird ignoriert), keine Zeitstempel, kein `rename`.
- **Streams** sind ungepuffert; `fflush` ist ein No-op.
- **argv (seit 0.44):** `main` bekommt die Argumente, die der Elternprozess
  mit `xernel_spawnv` geschickt hat (auch leere Strings). Ohne Argumente
  (`xernel_spawn`, alte Aufrufer) gilt `argc == 1`, `argv[0] == ""`. init
  gibt libctest und `--app`-Programmen ihren Image-Namen als `argv[0]`. Das
  Environment kommt aus `SPAWN_ENV` (`getenv`, `environ`, drittes
  `main`-Argument).
- **Exit-Status:** nur die unteren 8 Bit erreichen den Elternprozess
  (`WAIT_PID`). Ein Absturz bleibt davon unterscheidbar (`256`).
- **errno:** präzise, wo xlibc den Grund selbst kennt; `EIO`, wenn der Kernel
  abgelehnt hat (das ABI liefert keine Gründe).
- **malloc:** First-Fit, verschmilzt freie Nachbarn, 16-Byte-Ausrichtung, gibt
  nie Speicher ans System zurück. `free` auf etwas, das keine lebende
  Allokation ist, bricht mit Meldung ab (Heuristik).
- **Threads:** bis 16 lebende Threads pro Prozess. `errno` ist pro Thread
  (Thread-Control-Block an der FS-Basis, angelegt beim ersten
  `pthread_create`). Heap, Datei-Sitzung und Slot-Vergabe sind gesperrt;
  `printf` aus mehreren Threads kann sich in 128-Byte-Stücken mischen.
  `pthread_exit` im Hauptthread beendet den Prozess; die Stacks
  abgekoppelter Threads werden nicht wiederverwendet.

## Native Xernel-API für C

Damit C-Code keine rohen Syscalls absetzt und nicht am Register-ABI hängt:

| Header | Inhalt |
|---|---|
| `xernel/ipc.h` | `xernel_slot_alloc/free`, `xernel_endpoint_new`, `xernel_send`, `xernel_call`, `xernel_recv`, `xernel_reply`, `xernel_cap_mint`, `struct xernel_msg` (Wort + 104 Bytes); seit 0.37 `xernel_recv_timeout` (`ETIMEDOUT`, `XERNEL_FOREVER`), `xernel_notification_new`, `xernel_notify_signal`, `xernel_notify_wait`, `xernel_bind` (poll über viele Endpunkte); seit 0.46 `xernel_send_timeout` und `XERNEL_QUEUE_MAX` (64; `xernel_send` wartet bei voller Warteschlange); seit 0.38 `xernel_call_timeout` und `EPIPE`, wenn niemand antworten wird (Server tot), `xernel_endpoint_alive`; seit 0.50 `xernel_token_new`/`xernel_token_alive` (Lebenszeichen für Server); Namensdienst: `xernel_name_register/lookup/unregister`, seit 0.57 `xernel_name_await(name, timeout_ms, &slot)` (wartet, bis der Name registriert ist; `ETIMEDOUT`) |
| `xernel/proc.h` | `xernel_spawn(image, envp, XERNEL_SPAWN_SUSPENDED, &proc)`, seit 0.44 `xernel_spawnv(image, argv, envp, flags, &proc)`, `xernel_resume`, `xernel_wait`, `xernel_kill`, `xernel_cap_grant`; seit 0.38 `xernel_budget_split` + `XERNEL_BUDGET_SLOT` (Budget an Kinder weitergeben) |
| `xernel/crashd.h` | `xernel_crashd_install(name, version)`: beim Absturzdienst anmelden — ein Absturz wird zu `/var/crash/<name>-<pid>.txt` |
| `xernel/fault.h` | `xernel_fault_set` (Supervisor), `xernel_fault_watch_self` (Selbstanmeldung), `xernel_fault_parse`, `xernel_fault_info`, `struct xernel_fault` |

Rückgabe: `0`/Wert oder `-1` + `errno`. Lehnt der Kernel ab, gibt es keinen
Grund — xlibc meldet `EPERM` (fast immer eine fehlende Capability).

## Ein eigenes Programm unter Xernel laufen lassen

```sh
cargo xtask run --test --app pfad/zu/prog.elf [--app noch_eins.elf …]
```

init startet Namensdienst, Dateiserver und `crashd`, dann jedes Programm der
Reihe nach — mit `XERNEL_NAMES=6` (Cap zum Namensdienst in Slot 6) und 4 KiB
Budget in Slot 7 — und schreibt `app beendet, Exit-Code N` auf die serielle
Konsole. Alle Exit-Codes 0 ⇒ `boot-test PASSED`.

## Ein C-Programm bauen

`xtask` macht das für `userland/libctest` automatisch (`build_c_program`, für
AArch64 mit `--arch aarch64`: Target `aarch64-xernel-user.json`, clang mit
`--target=aarch64-unknown-none-elf -march=armv8-a -mno-outline-atomics`). Von
Hand auf x86_64:

```sh
# libxlibc.a bauen (aus Xernel/)
cargo build -p xlibc --target targets/x86_64-xernel-user.json -Z json-target-spec \
  -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem

# übersetzen: Flags spiegeln das User-Target (soft-float, keine Red Zone, statisch)
clang --target=x86_64-unknown-none-elf -std=c11 -ffreestanding -fno-builtin -nostdlib \
  -mgeneral-regs-only -mno-red-zone -fno-pic -fno-stack-protector -O2 \
  -I libs/xlibc/include -c prog.c -o prog.o

# linken mit dem rust-lld der Toolchain und dem User-Linkerskript
rust-lld -flavor gnu -static -nostdlib --gc-sections -T userland/init/linker.ld \
  prog.o target/x86_64-xernel-user/debug/libxlibc.a -o prog.elf
```

Das ELF als weiteres `MODULE_PATH` in `boot/limine.cfg` eintragen. Der Kernel
sortiert `init.elf` auf Index 0, den Rest nach Dateinamen; der Root startet es
per `SPAWN`/`SPAWN_ENV` mit diesem Index.

## Was fehlt (ehrlich)

`strtod`/`%a`/`long double`, `scanf`, `rename`, `dup`, Arbeitsverzeichnis, Pipes, Zeitzonen, `strftime`, `signal.h`,
`setjmp`/`longjmp`, `math.h`, Locale/`wchar`. Sockets: kein IPv6; `connect`
und `send` auf TCP warten auch mit `O_NONBLOCK` (kein `EINPROGRESS`); mehr als
vier gleichzeitig wartende Socket-Aufrufe eines Prozesses warten aufeinander.
