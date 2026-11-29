/* xlibc — dirent.h. struct dirent has the x86_64 glibc layout. */
#ifndef _XLIBC_DIRENT_H
#define _XLIBC_DIRENT_H

#include <sys/types.h>

struct dirent {
    ino_t          d_ino;
    off_t          d_off;
    unsigned short d_reclen;
    unsigned char  d_type;
    char           d_name[256];
};

#define DT_DIR 4
#define DT_REG 8

typedef struct DIR DIR;

DIR           *opendir(const char *path);
struct dirent *readdir(DIR *dir);
void           rewinddir(DIR *dir);
int            closedir(DIR *dir);

#endif
