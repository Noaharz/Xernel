/* xlibc — sched.h */
#ifndef _XLIBC_SCHED_H
#define _XLIBC_SCHED_H

int sched_yield(void);
/* Index of the CPU the caller runs on right now (a snapshot). */
int sched_getcpu(void);

#endif
