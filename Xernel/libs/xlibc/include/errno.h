/* xlibc — errno. POSIX fixes the names; the numbers are classic Unix values,
 * kept in one place (xstd::vfs::err) for xlibc and every server. */
#ifndef _XLIBC_ERRNO_H
#define _XLIBC_ERRNO_H

int *__errno_location(void);
#define errno (*__errno_location())

#define EPERM         1
#define ENOENT        2
#define EIO           5
#define EBADF         9
#define EAGAIN       11
#define ENOMEM       12
#define EACCES       13
#define EFAULT       14
#define EBUSY        16
#define EEXIST       17
#define ENOTDIR      20
#define EISDIR       21
#define EINVAL       22
#define EMFILE       24
#define EFBIG        27
#define ENOSPC       28
#define ESPIPE       29
#define EPIPE        32
#define ERANGE       34
#define ENAMETOOLONG 36
#define ENOSYS       38
#define ENOTEMPTY    39
#define EDEADLK      35
#define ENOTSOCK     88
#define EDESTADDRREQ 89
#define EMSGSIZE     90
#define ENOPROTOOPT  92
#define EPROTONOSUPPORT 93
#define EOPNOTSUPP   95
#define EAFNOSUPPORT 97
#define EADDRINUSE   98
#define EADDRNOTAVAIL 99
#define ENETUNREACH 101 /* since 0.57.3 */
#define ECONNRESET  104
#define EISCONN     106
#define ENOTCONN    107
#define ETIMEDOUT   110
#define ECONNREFUSED 111
#define EHOSTUNREACH 113

#endif
