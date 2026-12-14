# Vision & Grundentscheidungen

Drei Grundsätze:

1. **Stabilität durch Isolation — als Standardwahl (seit 0.56).** Treiber,
   Dateisysteme und Netz laufen als eigene Prozesse im User-Space. Xernel
   besteht aus Modulen, und jedes Modul lässt sich beim Bauen auch in den
   Kern holen oder weglassen: die Wahl zwischen Isolation (wenige Module im
   Kern) und weniger Wechseln (viele) trifft der Nutzer. Ohne eigene Wahl
   liegt nichts im Kern. Siehe [Module](module.md) und
   `docs/design/0002-module-und-stellungen.md`.
2. **Sicherheit durch Rust** — `unsafe` nur mit `SAFETY`-Begründung und
   möglichst im HAL (`arch/`); `unsafe_op_in_unsafe_fn` ist verboten. (Bis
   0.56 stand hier `#![forbid(unsafe_code)]` — das galt nie: auch Prozess-,
   Speicher- und Syscall-Code brauchen `unsafe`.)
3. **Sicherheit durch Capabilities** — kein „Root darf alles". Jeder Zugriff
   ist eine explizite, weitergebbare Capability (seL4-Stil).

Details siehe `docs/design/0001-architecture-decisions.md`.

## Portierbarkeit

Seit 0.39 läuft Xernel auf **x86_64 und AArch64** (QEMU `q35` und `virt`)
mit demselben Kernel-Kern, demselben Userland und demselben Boot-Test.
Offen sind ein Device-Tree-/ACPI-Leser für echte Boards und RISC-V; die
Grenzen stehen in [Status](status.md#portierung).
