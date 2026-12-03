/* xlibc — struct timeval (for SO_RCVTIMEO). */
#ifndef _XLIBC_SYS_TIME_H
#define _XLIBC_SYS_TIME_H

#include <sys/types.h>

struct timeval {
    long tv_sec;
    long tv_usec;
};

#endif
