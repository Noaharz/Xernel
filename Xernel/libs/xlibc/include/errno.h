/* xlibc — errno. POSIX fixes the names; these numbers are xlibc's own. */
#ifndef _XLIBC_ERRNO_H
#define _XLIBC_ERRNO_H

int *__errno_location(void);
#define errno (*__errno_location())

#define EPERM   1
#define ENOENT  2
#define EIO     5
#define EBADF   9
#define ENOMEM  12
#define EFAULT  14
#define EINVAL  22
#define ERANGE  34
#define ENOSYS  38

#endif
