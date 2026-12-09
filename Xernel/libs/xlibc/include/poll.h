/* xlibc — poll. Sockets wait in the network server until one is ready or
 * the time is up; files and the console count as always ready. */
#ifndef _XLIBC_POLL_H
#define _XLIBC_POLL_H

#include <stdint.h>

typedef uint64_t nfds_t;

struct pollfd {
    int   fd;
    short events;
    short revents;
};

#define POLLIN   0x001
#define POLLOUT  0x004
#define POLLERR  0x008
#define POLLHUP  0x010
#define POLLNVAL 0x020
#define POLLRDNORM POLLIN
#define POLLWRNORM POLLOUT

int poll(struct pollfd *fds, nfds_t n, int timeout_ms);

#endif
