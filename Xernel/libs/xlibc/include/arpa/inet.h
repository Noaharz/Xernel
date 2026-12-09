/* xlibc — address conversion. */
#ifndef _XLIBC_ARPA_INET_H
#define _XLIBC_ARPA_INET_H

#include <netinet/in.h>

int       inet_pton(int af, const char *src, void *dst);
in_addr_t inet_addr(const char *src);
const char *inet_ntop(int af, const void *src, char *dst, socklen_t size);
char     *inet_ntoa(struct in_addr a); /* static buffer */

#endif
