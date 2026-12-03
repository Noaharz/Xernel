/* xlibc — sockets, served by Xernel's network server ("net"). IPv4 TCP
 * clients today: socket, connect, send, recv, close, SO_RCVTIMEO. */
#ifndef _XLIBC_SYS_SOCKET_H
#define _XLIBC_SYS_SOCKET_H

#include <sys/types.h>

typedef uint32_t socklen_t;
typedef uint16_t sa_family_t;

struct sockaddr {
    sa_family_t sa_family;
    char        sa_data[14];
};

#define AF_INET      2
#define PF_INET      AF_INET
#define SOCK_STREAM  1
#define SOL_SOCKET   1
#define SO_RCVTIMEO 20

int     socket(int domain, int type, int protocol);
int     connect(int fd, const struct sockaddr *addr, socklen_t len);
ssize_t send(int fd, const void *buf, size_t n, int flags);
ssize_t recv(int fd, void *buf, size_t n, int flags);
int     setsockopt(int fd, int level, int opt, const void *val, socklen_t len);

#endif
