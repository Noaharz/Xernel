/* xlibc — <xernel/crashd.h>: the crash-report service.
 *
 * A system service published as "crashd". After xernel_crashd_install(), a
 * fatal fault of this process becomes a report file
 *     /var/crash/<name>-<pid>.txt
 * (app, version, pid, kind, addr, ip, code, vector). The file system is a
 * ramdisk today: reports survive the process, not a reboot. */
#ifndef _XLIBC_XERNEL_CRASHD_H
#define _XLIBC_XERNEL_CRASHD_H

#include <xernel/ipc.h>

#define XERNEL_CRASHD_OP_HELLO 1   /* payload: "name\0version\0" -> badged cap */
#define XERNEL_CRASH_DIR "/var/crash"

/* Look up "crashd", introduce ourselves, route our own faults to it.
 * -1 + errno: ENOENT (no crash service), EIO (it refused). */
int xernel_crashd_install(const char *name, const char *version);

#endif
