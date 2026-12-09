/* xlibc — sockets, served by Xernel's network server ("net"). IPv4:
 * TCP clients and servers (connect, bind/listen/accept), UDP (sendto/
 * recvfrom, connected UDP), getsockname/getpeername, shutdown,
 * MSG_DONTWAIT, O_NONBLOCK (recv/accept; send and connect still wait),
 * SO_RCVTIMEO (also limits accept), poll/select (<poll.h>, <sys/select.h>). */
#ifndef _XLIBC_SYS_SOCKET_H
#define _XLIBC_SYS_SOCKET_H

#include <sys/types.h>

typedef uint32_t socklen_t;
typedef uint16_t sa_family_t;

struct sockaddr {
    sa_family_t sa_family;
    char        sa_data[14];
};

#define AF_UNSPEC    0
#define AF_INET      2
#define PF_UNSPEC    AF_UNSPEC
#define PF_INET      AF_INET
#define SOCK_STREAM  1
#define SOCK_DGRAM   2
#define SOL_SOCKET   1
#define SO_REUSEADDR 2 /* accepted, no effect: no TIME_WAIT holds a port */
#define SO_TYPE      3
#define SO_ERROR     4
#define SOCK_NONBLOCK 04000    /* or'ed into socket()'s type */
#define SOCK_CLOEXEC  02000000 /* accepted, no exec */
#define SHUT_RD   0
#define SHUT_WR   1
#define SHUT_RDWR 2
#define SO_RCVTIMEO 20
#define MSG_DONTWAIT 0x40
#define SOMAXCONN   16

int     socket(int domain, int type, int protocol);
int     connect(int fd, const struct sockaddr *addr, socklen_t len);
int     bind(int fd, const struct sockaddr *addr, socklen_t len);
int     listen(int fd, int backlog);
int     accept(int fd, struct sockaddr *addr, socklen_t *len);
ssize_t send(int fd, const void *buf, size_t n, int flags);
ssize_t recv(int fd, void *buf, size_t n, int flags);
ssize_t sendto(int fd, const void *buf, size_t n, int flags, const struct sockaddr *addr, socklen_t len);
ssize_t recvfrom(int fd, void *buf, size_t n, int flags, struct sockaddr *addr, socklen_t *len);
int     getsockname(int fd, struct sockaddr *addr, socklen_t *len);
int     getpeername(int fd, struct sockaddr *addr, socklen_t *len);
int     setsockopt(int fd, int level, int opt, const void *val, socklen_t len);
int     getsockopt(int fd, int level, int opt, void *val, socklen_t *len);
int     shutdown(int fd, int how);

#endif
