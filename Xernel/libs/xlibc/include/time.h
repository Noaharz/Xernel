/* xlibc — time.h (monotonic clocks only; no wall clock yet) */
#ifndef _XLIBC_TIME_H
#define _XLIBC_TIME_H

#include <stdint.h>

typedef int64_t time_t;
typedef int clockid_t;

struct timespec {
    time_t tv_sec;
    long   tv_nsec;
};

#define CLOCK_REALTIME  0   /* not available: EINVAL */
#define CLOCK_MONOTONIC 1
#define CLOCK_BOOTTIME  7   /* same as MONOTONIC: Xernel has no suspend */

int clock_gettime(clockid_t id, struct timespec *ts);
int clock_getres(clockid_t id, struct timespec *ts);
int nanosleep(const struct timespec *req, struct timespec *rem);

#endif
