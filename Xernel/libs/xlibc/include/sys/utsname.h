/* xlibc — sys/utsname.h */
#ifndef _XLIBC_SYS_UTSNAME_H
#define _XLIBC_SYS_UTSNAME_H

struct utsname {
    char sysname[65];   /* "Xernel" */
    char nodename[65];  /* "xernel" (no host names yet) */
    char release[65];   /* kernel phase, e.g. "0.31.0" */
    char version[65];   /* CPU name */
    char machine[65];   /* "x86_64" */
};

int uname(struct utsname *u);

#endif
