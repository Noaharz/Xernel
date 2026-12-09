/* xlibc — select, on top of poll. FD_SETSIZE is the size of the descriptor
 * table (64). Exception sets never fire (no out-of-band data). */
#ifndef _XLIBC_SYS_SELECT_H
#define _XLIBC_SYS_SELECT_H

#include <stdint.h>
#include <sys/time.h>

#define FD_SETSIZE 64

typedef struct {
    uint64_t bits[1];
} fd_set;

#define FD_ZERO(s)     ((s)->bits[0] = 0)
#define FD_SET(fd, s)  ((s)->bits[0] |= (uint64_t)1 << (fd))
#define FD_CLR(fd, s)  ((s)->bits[0] &= ~((uint64_t)1 << (fd)))
#define FD_ISSET(fd, s) (((s)->bits[0] >> (fd)) & 1)

int select(int nfds, fd_set *r, fd_set *w, fd_set *x, struct timeval *timeout);

#endif
