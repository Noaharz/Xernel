/* xlibc — names to addresses. IPv4 only: a dotted quad as is, "localhost"
 * locally, then /etc/hosts, then a cache of earlier answers (for their TTL),
 * then a DNS query over UDP to the server DHCP named (or
 * XERNEL_DNS=a.b.c.d[:port] from the environment). Services: numbers or
 * well-known names ("http", "ssh", ...; there is no /etc/services). */
#ifndef _XLIBC_NETDB_H
#define _XLIBC_NETDB_H

#include <sys/socket.h>
#include <netinet/in.h>

struct addrinfo {
    int              ai_flags;
    int              ai_family;
    int              ai_socktype;
    int              ai_protocol;
    socklen_t        ai_addrlen;
    struct sockaddr *ai_addr;
    char            *ai_canonname;
    struct addrinfo *ai_next;
};

#define AI_PASSIVE     1
#define AI_NUMERICHOST 4

#define EAI_NONAME   (-2)
#define EAI_AGAIN    (-3)
#define EAI_FAIL     (-4)
#define EAI_FAMILY   (-6)
#define EAI_SOCKTYPE (-7)
#define EAI_SERVICE  (-8)
#define EAI_MEMORY   (-10)
#define EAI_SYSTEM   (-11)

int         getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res);
void        freeaddrinfo(struct addrinfo *ai);
const char *gai_strerror(int err);

struct hostent {
    char  *h_name;
    char **h_aliases;
    int    h_addrtype;
    int    h_length;
    char **h_addr_list;
};
#define h_addr h_addr_list[0]

#define HOST_NOT_FOUND 1
#define TRY_AGAIN      2
#define NO_RECOVERY    3
int *__h_errno_location(void);
#define h_errno (*__h_errno_location())

struct hostent *gethostbyname(const char *name); /* static result */

/* Xernel: how many names the DNS cache answered so far (for tests). */
uint64_t xernel_dns_cache_hits(void);
/* Xernel: interrupts the network card raised so far; -1 with errno
 * EOPNOTSUPP when the network server polls it (since 0.54). */
int64_t xernel_net_interrupts(void);

#endif
