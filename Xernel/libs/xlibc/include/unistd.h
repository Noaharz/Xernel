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

#define _SC_PAGESIZE          30
#define _SC_NPROCESSORS_CONF  83  /* CPUs present */
#define _SC_NPROCESSORS_ONLN  84  /* CPUs Xernel runs on: 1 today */
#define _SC_PHYS_PAGES        85  /* RAM pages in total */
#define _SC_AVPHYS_PAGES      86  /* RAM pages not in use */
long sysconf(int name);

extern char **environ;

#endif
