/* xlibc — struct timeval, gettimeofday (since 0.45). */
#ifndef _XLIBC_SYS_TIME_H
#define _XLIBC_SYS_TIME_H

#include <sys/types.h>

struct timeval {
    long tv_sec;
    long tv_usec;
};

int gettimeofday(struct timeval *tv, void *tz); /* tz ignored: UTC */

#endif
