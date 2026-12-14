# ADR-0002 — Xernel besteht aus Modulen; Isolation ist die Standardwahl

- **Status:** Akzeptiert
- **Datum:** 2026-12-14
- **Beschluss durch:** Noah
- **Ersetzt teilweise:** ADR-0001 / `vision.md`, Grundsatz 1 („Stabilität
  durch Isolation — Treiber, Dateisysteme, Netz im User-Space“)
- **Bezug:** `../history/0.56_Module/0.56.0_Module_und_Stellungen.txt`

## Kontext

Bis 0.55 war Xernel ein reiner Mikrokernel: jeder Dienst und jeder Treiber
lief als eigener Prozess, fest verdrahtet in xtask. Das ist die sicherste
Form, aber nicht für jeden Einsatz die richtige: jeder Aufruf eines Dienstes
kostet einen Prozesswechsel, und ein kleines Gerät braucht nicht alle
Dienste.

## Entscheidung

1. **Xernel besteht aus Modulen** (Dienste, Treiber, Sprachunterstützung).
   Jedes Modul hat beim Bauen eine **Stellung**:
   - `aus` — nicht dabei;
   - `prozess` — eigener, isolierter Prozess;
   - `kern` — in den Kern einkompiliert, normaler Teil des Kerns.
2. **Die Wahl trifft der Nutzer.** Es gibt Vorlagen (`config/vorlagen/`:
   `minimal`, `standard`, `hybrid`), aber jede Stellung jedes Moduls lässt
   sich selbst festlegen (`xernel.toml`, `--config`, `--modul name=stellung`).
   Alles `prozess` ist ein Mikrokernel, alles `kern` ein Makrokernel,
   alles dazwischen ein Hybrid.
3. **Isolation ist die Standardwahl, nicht mehr die Pflicht.** Ohne eigene
   Wahl gilt `standard`: nichts liegt im Kern. Wer ein Modul in den Kern
   holt, entscheidet sich bewusst für weniger Isolation.
4. **Ein Modul ist derselbe Code in jeder Stellung.** Es wird gegen `xstd`
   geschrieben. Im Kern werden seine Syscalls direkte Aufrufe des
   Dispatchers (`xabi`-Feature `kcall`). Clients erreichen es in jeder
   Stellung über dieselben Capabilities und dasselbe Protokoll; das
   Capability-Modell für Clients bleibt unverändert.
5. **Sprachen sind Module nur im Sinne von dabei/nicht dabei.** Go und C
   sind Laufzeiten für Programme, keine Dienste. Ihre Laufzeit in den Kern
   zu holen, gäbe jedem Programm Kernrechte; das ist ausgeschlossen. Sie
   kennen nur `aus` und `prozess`.

## Was `kern` bedeutet (ehrlich)

- Das Modul läuft im Kernel-Modus unter der großen Kernel-Sperre und wird
  nicht verdrängt — wie jeder andere Kern-Code.
- Ein Fehler darin ist ein Fehler des Kerns: es kann allen Kern-Speicher
  lesen und schreiben, ein Absturz oder `panic` darin hält das ganze
  System an.
- Dafür entfällt auf seiner Seite der Wechsel des Adressraums und der
  Privilegstufe. Gemessen in 0.56 (QEMU ohne KVM): etwa 10 % pro Aufruf (47 → 42 µs)
  des Namensdienstes; den Großteil kostet der IPC-Weg selbst.

## Konsequenzen

- Ein Modul wird schrittweise „kern-fähig“; welches Modul welche Stellung
  heute kann, steht in `xtask/src/module.rs` (`cargo xtask module`).
- Der Boot-Test prüft, dass das gebaute System dem konfigurierten
  entspricht (Kern-Module, ausgelassene Treiber) — er gilt für jede
  Konfiguration, getestet werden mindestens `standard`, `hybrid` und
  `minimal`.
- Grundsatz 3 (Capabilities, keine ambiente Autorität) gilt für Prozesse
  unverändert. Ein Modul im Kern hält zwar eigene Caps, ist aber als Teil
  des Kerns nicht durch sie begrenzt.
