# Repo-Layout

```
<repo>/
├── Xernel/        # gesamter CODE (Cargo-Workspace)
│   ├── kernel/        no_std Mikrokernel
│   ├── libs/          xabi, xstd, xdriver, xlibc
│   ├── servers/       rootserver, vfs, netstack, disp, pm
│   ├── drivers/       virtio (Phase 4), …
│   ├── userland/      init, libctest (C), gotest (Go), xsh, …
│   ├── ports/         go (Patch für GOOS=xernel, seit 0.55)
│   ├── config/        Modul-Vorlagen (seit 0.56): minimal, standard, hybrid
│   ├── targets/       x86_64-xernel.json, … (aarch64 geplant)
│   ├── boot/          Limine-Config
│   ├── xtask/         Build- / Run-Automation
│   └── tests/         Integrationstests
└── docs/          gesamte DOKUMENTATION
    ├── history/       Versionierte Konzept-Snapshots
    ├── design/        ADRs
    └── book/          mdBook — The Xernel Book
```

> Code und Doku sind strikt getrennt. Das hier ist verbindlich.
