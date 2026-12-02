/* xlibc — <xernel/fault.h>: the fault channel.
 *
 * When a watched process takes a fatal CPU exception, the kernel kills it and
 * sends ONE message to the fault endpoint: a word (see xernel_fault_parse)
 * carrying a Process cap for the dead process; xernel_fault_info turns that cap
 * into details. The process does not wait for an acknowledgement. */
#ifndef _XLIBC_XERNEL_FAULT_H
#define _XLIBC_XERNEL_FAULT_H

#include <xernel/ipc.h>

#define XERNEL_FAULT_PAGE           1  /* addr = faulting data address */
#define XERNEL_FAULT_PROTECTION     2
#define XERNEL_FAULT_INVALID_OPCODE 3
#define XERNEL_FAULT_ARITHMETIC     4
#define XERNEL_FAULT_OTHER          5

struct xernel_fault {
    uint64_t kind;    /* XERNEL_FAULT_* */
    uint64_t addr;    /* data address for PAGE, else 0 */
    uint64_t ip;      /* instruction pointer */
    uint64_t code;    /* CPU error code (AArch64: the full ESR_EL1) */
    uint64_t vector;  /* architecture exception number, see below */
};

/* The `vector` a user page fault reports: x86 vector 14 (#PF); AArch64
 * exception class 0x24 (data abort from a lower exception level). `kind` is
 * the portable field; `vector` is for architecture-aware tools. */
#if defined(__x86_64__)
#define XERNEL_VECTOR_PAGE_FAULT 14
#elif defined(__aarch64__)
#define XERNEL_VECTOR_PAGE_FAULT 0x24
#endif

/* Supervisor: report faults of the child in `proc` to `ep`. */
int xernel_fault_set(xernel_slot_t proc, xernel_slot_t ep);
/* Self-registration: report MY OWN faults to `ep` (e.g. a crash-report
 * service found with xernel_name_lookup). XERNEL_NO_CAP stops reporting. */
int xernel_fault_watch_self(xernel_slot_t ep);
/* Is `word` a fault report? 1 + kind/pid, else 0. */
int xernel_fault_parse(uint64_t word, uint64_t *kind, uint64_t *pid);
/* Details from the Process cap that came with the report (ENOENT if that
 * process did not die of a fault). */
int xernel_fault_info(xernel_slot_t proc, struct xernel_fault *out);

#endif
