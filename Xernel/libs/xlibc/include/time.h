/* xlibc — time.h (since 0.45 with a wall clock; UTC only, no time zones) */
#ifndef _XLIBC_TIME_H
#define _XLIBC_TIME_H

#include <stdint.h>
#include <stddef.h>

typedef int64_t time_t;
typedef int clockid_t;

struct timespec {
    time_t tv_sec;
    long   tv_nsec;
};

struct tm {
    int tm_sec, tm_min, tm_hour;
    int tm_mday, tm_mon, tm_year;   /* month 0-11, year - 1900 */
    int tm_wday, tm_yday, tm_isdst;
    long tm_gmtoff;
    const char *tm_zone;
};

#define CLOCK_REALTIME  0   /* wall clock, UTC (since 0.45) */
#define CLOCK_MONOTONIC 1
#define CLOCK_BOOTTIME  7   /* same as MONOTONIC: Xernel has no suspend */

int clock_gettime(clockid_t id, struct timespec *ts);
int clock_getres(clockid_t id, struct timespec *ts);
/* Needs a Clock capability (in slot 63, where the root has it): else EPERM. */
int clock_settime(clockid_t id, const struct timespec *ts);
int nanosleep(const struct timespec *req, struct timespec *rem);

time_t time(time_t *t);
double difftime(time_t a, time_t b);
struct tm *gmtime(const time_t *t);
struct tm *gmtime_r(const time_t *t, struct tm *out);
struct tm *localtime(const time_t *t);              /* = gmtime: no time zones */
struct tm *localtime_r(const time_t *t, struct tm *out);
time_t timegm(struct tm *t);
time_t mktime(struct tm *t);                        /* = timegm */

#endif
