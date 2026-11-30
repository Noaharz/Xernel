/* xlibc — unistd.h
 *
 * Descriptors 0 (keyboard), 1 and 2 (console) are built in; 3 and up are files
 * opened through the file service (see fcntl.h). */
#ifndef _XLIBC_UNISTD_H
#define _XLIBC_UNISTD_H

#include <sys/types.h>

#define STDIN_FILENO  0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#define F_OK 0
#define R_OK 4
#define W_OK 2
#define X_OK 1

ssize_t write(int fd, const void *buf, size_t n);
ssize_t read(int fd, void *buf, size_t n);
ssize_t pread(int fd, void *buf, size_t n, off_t off);
ssize_t pwrite(int fd, const void *buf, size_t n, off_t off);
off_t   lseek(int fd, off_t off, int whence);
int     close(int fd);
int     ftruncate(int fd, off_t len);
int     fsync(int fd);
int     unlink(const char *path);
int     rmdir(const char *path);
int     access(const char *path, int mode);  /* existence only */
char   *getcwd(char *buf, size_t size);      /* always "/" */
unsigned sleep(unsigned secs);
int     usleep(unsigned usecs);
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
