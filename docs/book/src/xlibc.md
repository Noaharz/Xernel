# xlibc — C auf Xernel

`xlibc` (`Xernel/libs/xlibc`) ist Xernels eigene C-Bibliothek: eine POSIX-/ISO-C-
Schicht im User-Space, geschrieben in Rust, mit C-ABI und eigenen Headern. Sie
steht auf Xernels **eigenen** Syscalls — keine Linux-Emulation, kein glibc-Erbe.

```
C-Programm -> xlibc (C-ABI, errno) -> xstd (native Rust-API) -> xabi (Syscall-Nummern, `syscall`) -> Kernel
```

Stand 0.31.0: ein Fundament, keine vollständige libc. Verifiziert durch
`userland/libctest` (52 Prüfungen, läuft bei jedem `cargo xtask run --test`).

## Was es gibt

| Header | Inhalt |
|---|---|
| `string.h` | `mem{cpy,move,set,cmp,chr}`, `str{len,nlen,cmp,ncmp,cpy,ncpy,cat,ncat,chr,rchr,str,spn,cspn,dup,ndup,error}` |
| `ctype.h` | `is{alpha,digit,alnum,xdigit,upper,lower,space,punct,graph,print,cntrl}`, `to{upper,lower}` („C"-Locale) |
| `stdlib.h` | `malloc`, `calloc`, `realloc`, `free`, `exit`, `_Exit`, `abort`, `atexit`, `getenv`, `atoi`, `atol`, `strto{l,ll,ul,ull}`, `abs`, `labs`, `llabs`, `qsort`, `bsearch` |
| `stdio.h` | `stdin`/`stdout`/`stderr`; `printf`, `fprintf`, `snprintf`, `sprintf` + `v`-Varianten; `fputc`, `putc`, `putchar`, `fputs`, `puts`, `fwrite`, `fflush`, `fgetc`, `getc`, `getchar`, `fgets`, `perror` |
| `unistd.h` | `read`, `write`, `_exit`, `getpid`, `sbrk`, `isatty`, `sysconf` (`_SC_PAGESIZE`, `_SC_NPROCESSORS_CONF`/`_ONLN`, `_SC_PHYS_PAGES`/`_SC_AVPHYS_PAGES`), `environ` |
| `sched.h` | `sched_yield` |
| `time.h` | `clock_gettime`, `clock_getres` für `CLOCK_MONOTONIC`/`CLOCK_BOOTTIME`; `CLOCK_REALTIME` → `EINVAL` (keine Wanduhr) |
| `sys/utsname.h` | `uname` (`sysname` "Xernel", `release` = Phase, `version` = CPU-Name, `machine`) |
| `errno.h` | `errno`, `EPERM ENOENT EIO EBADF ENOMEM EFAULT EINVAL ERANGE ENOSYS` |

`stddef.h`, `stdint.h`, `stdarg.h`, `stdbool.h`, `limits.h` liefert clang selbst.

**printf:** Flags `- + space # 0`, Breite/Präzision (auch `*`), Längen
`hh h l ll z j t`, Konvertierungen `d i u o x X c s p n %`. **Kein Gleitkomma.**
Eine nicht unterstützte Konvertierung wird wörtlich ausgegeben.

## Semantik, die man kennen muss

- **Deskriptoren:** nur 0 (Tastatur), 1 und 2 (serielle Konsole). Jeder andere
  fd liefert `-1`/`EBADF`. Echte Dateien kommen mit einem Datei-Server.
- **Streams** sind ungepuffert; `fflush` ist ein No-op.
- **argv:** Xernel transportiert noch keine Argumente. `argc == 1`,
  `argv[0] == ""`. Das Environment kommt aus `SPAWN_ENV` (`getenv`, `environ`,
  drittes `main`-Argument).
- **Exit-Status:** nur die unteren 8 Bit erreichen den Elternprozess
  (`WAIT_PID`). Ein Absturz bleibt davon unterscheidbar (`256`).
- **errno:** präzise, wo xlibc den Grund selbst kennt; `EIO`, wenn der Kernel
  abgelehnt hat (das ABI liefert keine Gründe).
- **malloc:** First-Fit, verschmilzt freie Nachbarn, 16-Byte-Ausrichtung, gibt
  nie Speicher ans System zurück. `free` auf etwas, das keine lebende
  Allokation ist, bricht mit Meldung ab (Heuristik).
- **Ein Thread pro Prozess** — Heap und `errno` sind ohne Lock.

## Ein C-Programm bauen

`xtask` macht das für `userland/libctest` automatisch (`build_c_program`). Von Hand:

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

Gleitkomma, `scanf`, `fopen` und Dateien, Wanduhr und `nanosleep`, `signal.h`,
`setjmp`/`longjmp`, `math.h`, Locale/`wchar`, Threads. Die nächsten Hebel sind
ein Datei-Server mit fd-Protokoll (dann `open`/`read`/`close` auf XernelFS) und
ein argv-Transport in `SPAWN`.
