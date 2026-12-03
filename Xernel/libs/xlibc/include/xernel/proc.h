/* xlibc — <xernel/proc.h>: starting and supervising programs. */
#ifndef _XLIBC_XERNEL_PROC_H
#define _XLIBC_XERNEL_PROC_H

#include <xernel/ipc.h>

#define XERNEL_SPAWN_SUSPENDED 1   /* runs only after xernel_resume() */

/* Start boot image `image` (e.g. "vfs.elf"); envp may be NULL. The child's
 * Process cap lands in *proc. Returns the pid, or -1 + errno (ENOENT: no such
 * image). */
long xernel_spawn(const char *image, char *const envp[], int flags, xernel_slot_t *proc);
/* The same with an argument vector (argv NULL = none: argc 1, argv[0] ""). */
long xernel_spawnv(const char *image, char *const argv[], char *const envp[], int flags, xernel_slot_t *proc);
int  xernel_resume(xernel_slot_t proc);
long xernel_wait(xernel_slot_t proc);            /* exit code; 256 = killed by a fault */
int  xernel_kill(xernel_slot_t proc, int sig);   /* 15 / 9, becomes the exit code */
/* Copy my cap `src` into slot `dst` of the child (Untyped moves instead). */
int  xernel_cap_grant(xernel_slot_t proc, xernel_slot_t src, xernel_slot_t dst);
/* Split `bytes` of kernel-object budget off the Untyped cap in `src` into a
 * fresh slot *out (ENOMEM if too little). Children find theirs in slot 7:
 * xernel_budget_split(7, n, &b); xernel_cap_grant(child, b, 7); */
#define XERNEL_BUDGET_SLOT 7
int  xernel_budget_split(xernel_slot_t src, uint64_t bytes, xernel_slot_t *out);

#endif
