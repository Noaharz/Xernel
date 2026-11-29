/* xlibc — sys/stat.h. struct stat has the x86_64 glibc layout.
 * Timestamps are 0 (no wall clock yet); uid/gid are 0 (no users yet). */
#ifndef _XLIBC_SYS_STAT_H
#define _XLIBC_SYS_STAT_H

#include <sys/types.h>
#include <time.h>

struct stat {
    dev_t     st_dev;
    ino_t     st_ino;
    nlink_t   st_nlink;
    mode_t    st_mode;
    uid_t     st_uid;
    gid_t     st_gid;
    int       __pad0;
    dev_t     st_rdev;
    off_t     st_size;
    blksize_t st_blksize;
    blkcnt_t  st_blocks;
    struct timespec st_atim;
    struct timespec st_mtim;
    struct timespec st_ctim;
    long      __unused[3];
};

#define S_IFMT   0170000
#define S_IFDIR  0040000
#define S_IFCHR  0020000
#define S_IFREG  0100000
#define S_ISDIR(m) (((m) & S_IFMT) == S_IFDIR)
#define S_ISREG(m) (((m) & S_IFMT) == S_IFREG)
#define S_ISCHR(m) (((m) & S_IFMT) == S_IFCHR)

int stat(const char *restrict path, struct stat *restrict out);
int lstat(const char *restrict path, struct stat *restrict out);
int fstat(int fd, struct stat *out);
int mkdir(const char *path, mode_t mode);

#endif
