/* xlibc — unistd.h
 *
 * Descriptors 0 (keyboard), 1 and 2 (console) exist; every other fd is EBADF
 * until a file service hands out real ones. */
#ifndef _XLIBC_UNISTD_H
#define _XLIBC_UNISTD_H

#include <sys/types.h>

#define STDIN_FILENO  0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

ssize_t write(int fd, const void *buf, size_t n);
ssize_t read(int fd, void *buf, size_t n);
_Noreturn void _exit(int status);
pid_t   getpid(void);
void   *sbrk(intptr_t delta);
int     isatty(int fd);

extern char **environ;

#endif
