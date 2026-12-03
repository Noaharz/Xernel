/* xlibc — IPv4 addresses. */
#ifndef _XLIBC_NETINET_IN_H
#define _XLIBC_NETINET_IN_H

#include <sys/socket.h>

typedef uint16_t in_port_t;
typedef uint32_t in_addr_t;

struct in_addr {
    in_addr_t s_addr; /* network byte order */
};

struct sockaddr_in {
    sa_family_t    sin_family;
    in_port_t      sin_port;   /* network byte order */
    struct in_addr sin_addr;
    unsigned char  sin_zero[8];
};

#define IPPROTO_TCP 6
#define INADDR_NONE ((in_addr_t)0xffffffff)

uint16_t htons(uint16_t v);
uint16_t ntohs(uint16_t v);
uint32_t htonl(uint32_t v);
uint32_t ntohl(uint32_t v);

#endif
