/* libctest — the first C program on Xernel.
 *
 * Built freestanding against xlibc's headers, linked with libxlibc.a, booted as
 * its own image and started by init via SPAWN_ENV. It checks xlibc against what
 * ISO C / POSIX promise and reports through its exit status: 0 = every check
 * passed, otherwise the number of failed checks. init reaps it with WAIT_PID.
 *
 * Plain ISO C only: whatever compiles here would compile against any libc. */

#include <ctype.h>
#include <dirent.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <netinet/in.h>
#include <netdb.h>
#include <poll.h>
#include <sys/select.h>
#include <arpa/inet.h>
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>
#include <sched.h>
#include <time.h>
#include <unistd.h>
#include <xernel/crashd.h>
#include <xernel/fault.h>
#include <xernel/ipc.h>
#include <xernel/proc.h>

static int failures;
static int checks;

static void check(int ok, const char *what) {
    checks++;
    if (!ok) {
        failures++;
        printf("   [libctest] FEHLER: %s\n", what);
    }
}

/* snprintf into a buffer and compare with the expected text. */
#define FMT(expect, ...)                                                        \
    do {                                                                        \
        char b_[96];                                                            \
        int n_ = snprintf(b_, sizeof b_, __VA_ARGS__);                          \
        int ok_ = strcmp(b_, expect) == 0 && n_ == (int)strlen(expect);         \
        if (!ok_) printf("   [libctest] printf: erwartet \"%s\", bekam \"%s\"\n", \
                         expect, b_);                                           \
        check(ok_, "printf " #__VA_ARGS__);                                     \
    } while (0)

static void test_printf(void) {
    FMT("42|   42|42   |00042", "%d|%5d|%-5d|%05d", 42, 42, 42, 42);
    FMT("-42|+7| 7|-0042", "%d|%+d|% d|%05d", -42, 7, 7, -42);
    FMT("ff FF 0xff 17 017", "%x %X %#x %o %#o", 255, 255, 255, 15, 15);
    FMT("-9223372036854775808", "%lld", LLONG_MIN);
    FMT("18446744073709551615", "%llu", ULLONG_MAX);
    FMT("4294967295", "%u", UINT_MAX);
    FMT("44 -1", "%hhd %hd", 300, 65535);
    FMT("xer|  xernel|xernel  |", "%.3s|%8s|%-8s|", "xernel", "xernel", "xernel");
    FMT("  7|ab", "%*d|%.*s", 3, 7, 2, "abc");
    FMT("0042|  0042", "%.4d|%6.4d", 42, 42);
    FMT("Z 100% (null)", "%c %d%% %s", 'Z', 100, (char *)0);
    FMT("sz=123", "sz=%zu", (size_t)123);
    FMT("0x1000", "%p", (void *)0x1000);

    /* Truncation: ISO C returns the length that WOULD have been written. */
    char small[5];
    int n = snprintf(small, sizeof small, "%s", "abcdefgh");
    check(n == 8 && strcmp(small, "abcd") == 0, "snprintf truncation");

    /* Floating point (soft-float: the double travels in a GP register). */
    FMT("3.141593|3.14|3|-0.500", "%f|%.2f|%.0f|%.3f", 3.14159265, 3.14159265, 3.14159265, -0.5);
    FMT("  1.50|1.50  |001.50|+1.5", "%6.2f|%-6.2f|%06.2f|%+.1f", 1.5, 1.5, 1.5, 1.5);
    FMT("0.125 2.5 3. -0.0", "%g %.1f %#.0f %.1f", 0.125, 2.45, 3.0, -0.0);
    FMT("1.234568e+05|1.2E-07|1e+100", "%e|%.1E|%.0e", 123456.789, 1.23e-7, 1e100);
    FMT("100000|1e+06|1e-05|0.0001|123.5", "%g|%g|%g|%g|%.4g", 1e5, 1e6, 1e-5, 1e-4, 123.456);
    FMT("inf -inf nan INF", "%f %f %f %F", 1.0 / 0.0, -1.0 / 0.0, 0.0 / 0.0, 1.0 / 0.0);
    FMT("1234567890123.000000", "%f", 1234567890123.0);
    float fl = 0.25f;
    FMT("0.25 7", "%g %.0f", fl, 6.5 + 0.5);

    /* Unsupported conversions are shown, not guessed. The format
     * deliberately lacks its argument; xlibc must not read one. */
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wformat"
    FMT("[%a]", "[%a]");
#pragma clang diagnostic pop
}

static void test_string(void) {
    char buf[64];
    check(strlen("") == 0 && strlen("xernel") == 6, "strlen");
    check(strcmp("abc", "abd") < 0 && strcmp("b", "a") > 0 && strcmp("x", "x") == 0, "strcmp");
    check(strncmp("abcX", "abcY", 3) == 0, "strncmp");
    strcpy(buf, "Xer");
    strcat(buf, "nel");
    check(strcmp(buf, "Xernel") == 0, "strcpy/strcat");
    check(strchr(buf, 'n') == buf + 3 && strrchr("a/b/c", '/') != 0 &&
              *strrchr("a/b/c", '/') == '/' && strchr(buf, 0) == buf + 6,
          "strchr/strrchr");
    check(strstr("micro kernel", "kern") != 0 && strstr("abc", "zz") == 0, "strstr");
    check(strspn("aaab", "a") == 3 && strcspn("abc:d", ":") == 3, "strspn/strcspn");

    char *d = strdup("kopie");
    check(d != 0 && strcmp(d, "kopie") == 0 && d != buf, "strdup");
    free(d);

    /* memmove must handle overlap in both directions. */
    char m[] = "1234567890";
    memmove(m + 2, m, 5);
    check(memcmp(m, "1212345890", 10) == 0, "memmove (overlap forward)");
    memmove(m, m + 2, 5);
    check(memcmp(m, "1234545890", 10) == 0, "memmove (overlap backward)");
    memset(buf, 'z', 4);
    buf[4] = 0;
    check(strcmp(buf, "zzzz") == 0, "memset");

    check(isspace('\v') && isspace(' ') && !isspace('x'), "isspace");
    check(toupper('q') == 'Q' && tolower('Q') == 'q' && isxdigit('F') && !isdigit('a'),
          "ctype");
}

static void test_strtol(void) {
    char *end;
    const char *s = "  -0x1Frest";
    long v = strtol(s, &end, 0);
    check(v == -31 && strcmp(end, "rest") == 0, "strtol base 0 hex");
    check(strtol("0777", 0, 0) == 511, "strtol base 0 octal");
    check(strtoul("zz", 0, 36) == 1295, "strtoul base 36");

    errno = 0;
    v = strtol("99999999999999999999", 0, 10);
    check(v == LONG_MAX && errno == ERANGE, "strtol overflow -> ERANGE");

    errno = 0;
    strtol("12", 0, 1);
    check(errno == EINVAL, "strtol base 1 -> EINVAL");

    const char *none = "abc";
    check(strtol(none, &end, 10) == 0 && end == none, "strtol no digits");
    check(atoi("-17") == -17, "atoi");
}

static int cmp_int(const void *a, const void *b) {
    int x = *(const int *)a, y = *(const int *)b;
    return (x > y) - (x < y);
}

static void test_malloc(void) {
    enum { N = 64 };
    unsigned char *p[N];
    int ok = 1;
    for (int i = 0; i < N; i++) {
        size_t sz = (size_t)(i * 37 % 500 + 1);
        p[i] = malloc(sz);
        if (!p[i] || ((uintptr_t)p[i] & 15) != 0) ok = 0;
        else memset(p[i], i, sz);
    }
    check(ok, "malloc 64 Bloecke, 16-Byte-ausgerichtet");

    /* Every block still holds its own pattern: no two overlap. */
    for (int i = 0; i < N && ok; i++) {
        size_t sz = (size_t)(i * 37 % 500 + 1);
        for (size_t j = 0; j < sz; j++)
            if (p[i][j] != (unsigned char)i) { ok = 0; break; }
    }
    check(ok, "malloc-Bloecke ueberlappen nicht");

    /* realloc grows and keeps the contents. */
    unsigned char *r = realloc(p[10], 4000);
    size_t old = (size_t)(10 * 37 % 500 + 1);
    ok = r != 0;
    for (size_t j = 0; ok && j < old; j++)
        if (r[j] != 10) ok = 0;
    check(ok, "realloc behaelt den Inhalt");
    p[10] = r;

    /* Recycled memory must come back zeroed from calloc. */
    unsigned char *dirty = malloc(256);
    memset(dirty, 0xAA, 256);
    free(dirty);
    unsigned char *z = calloc(64, 4);
    ok = z != 0;
    for (int j = 0; ok && j < 256; j++)
        if (z[j] != 0) ok = 0;
    check(ok, "calloc nullt wiederverwendeten Speicher");
    free(z);

    for (int i = 0; i < N; i++) free(p[i]);

    /* After freeing everything, coalescing must let one large block fit into
     * the memory we already own — the break must not move. */
    void *brk_before = sbrk(0);
    void *big = malloc(40000);
    check(big != 0 && sbrk(0) == brk_before, "free verschmilzt Nachbarbloecke");
    free(big);

    /* Larger than one growth step: the heap has to grow via SBRK. */
    unsigned char *huge = malloc(300 * 1024);
    check(huge != 0, "malloc 300 KiB (Heap waechst per SBRK)");
    if (huge) {
        huge[0] = 1;
        huge[300 * 1024 - 1] = 2;
        check(huge[0] == 1 && huge[300 * 1024 - 1] == 2, "300-KiB-Block beschreibbar");
    }
    free(huge);

    errno = 0;
    check(malloc(SIZE_MAX) == 0 && errno == ENOMEM, "malloc(SIZE_MAX) -> NULL, ENOMEM");

    int a[50];
    unsigned seed = 12345;
    for (int i = 0; i < 50; i++) {
        seed = seed * 1103515245u + 12345u;
        a[i] = (int)(seed >> 16) % 1000 - 500;
    }
    qsort(a, 50, sizeof a[0], cmp_int);
    ok = 1;
    for (int i = 1; i < 50; i++)
        if (a[i - 1] > a[i]) ok = 0;
    check(ok, "qsort sortiert");
    int key = a[17];
    int *hit = bsearch(&key, a, 50, sizeof a[0], cmp_int);
    check(hit != 0 && *hit == key, "bsearch findet");
}

static void test_env_and_io(int argc, char **argv, char **envp) {
    check(argc == 1 && argv[0] != 0 && strcmp(argv[0], "libctest.elf") == 0 && argv[1] == 0,
          "argc/argv (argv[0] von init)");
    const char *g = getenv("XLIBC_GREETING");
    check(g != 0 && strcmp(g, "hallo aus init") == 0, "getenv");
    check(getenv("GIBT_ES_NICHT") == 0, "getenv (fehlt) -> NULL");
    check(envp != 0 && envp[0] != 0 && environ == envp, "envp/environ");

    errno = 0;
    check(write(7, "x", 1) == -1 && errno == EBADF, "write(fd 7) -> EBADF");
    check(strcmp(strerror(EBADF), "Bad file descriptor") == 0, "strerror");
    check(getpid() > 0, "getpid");
}

static uint64_t ns_of(const struct timespec *t) {
    return (uint64_t)t->tv_sec * 1000000000u + (uint64_t)t->tv_nsec;
}

static void test_time_and_sysinfo(void) {
    struct timespec a, b, res;
    check(clock_gettime(CLOCK_MONOTONIC, &a) == 0, "clock_gettime(MONOTONIC)");
    check(clock_getres(CLOCK_MONOTONIC, &res) == 0 && ns_of(&res) > 0 &&
              ns_of(&res) < 1000000,
          "clock_getres: 0 < Aufloesung < 1 ms");

    /* Time must advance and never step back: spin until 2 ms have passed. */
    int monotone = 1;
    uint64_t prev = ns_of(&a), now = prev;
    for (long i = 0; i < 200000000L && now - ns_of(&a) < 2000000u; i++) {
        clock_gettime(CLOCK_MONOTONIC, &b);
        now = ns_of(&b);
        if (now < prev) monotone = 0;
        prev = now;
    }
    check(monotone, "CLOCK_MONOTONIC laeuft nie rueckwaerts");
    check(now - ns_of(&a) >= 2000000u, "CLOCK_MONOTONIC schreitet voran (2 ms)");

    /* Wall clock (0.45): the firmware's date at boot, then the monotonic
     * clock. 1700000000 = November 2023: anything earlier is no real date. */
    struct timespec r0, r1, m0, m1;
    check(clock_gettime(CLOCK_REALTIME, &r0) == 0 && r0.tv_sec > 1700000000 && r0.tv_sec < 4000000000L,
          "CLOCK_REALTIME: echtes Datum");
    time_t t = time(0);
    check(t >= r0.tv_sec && t <= r0.tv_sec + 1, "time() passt zu CLOCK_REALTIME");
    struct timeval tv;
    check(gettimeofday(&tv, 0) == 0 && tv.tv_sec >= r0.tv_sec && tv.tv_usec >= 0 && tv.tv_usec < 1000000,
          "gettimeofday");
    /* Each wall-clock reading sits between two monotonic ones, so being
     * preempted between the calls cannot fake a drift (it did up to 0.50.0:
     * the two clocks were read one after the other, and a preemption of more
     * than 1 ms between them failed the check now and then). */
    struct timespec m0b, m1b;
    clock_gettime(CLOCK_MONOTONIC, &m0);
    clock_gettime(CLOCK_REALTIME, &r0);
    clock_gettime(CLOCK_MONOTONIC, &m0b);
    struct timespec nap = {0, 20000000};
    nanosleep(&nap, 0);
    clock_gettime(CLOCK_MONOTONIC, &m1);
    clock_gettime(CLOCK_REALTIME, &r1);
    clock_gettime(CLOCK_MONOTONIC, &m1b);
    long long dr = (long long)(ns_of(&r1) - ns_of(&r0));
    long long lo = (long long)(ns_of(&m1) - ns_of(&m0b)), hi = (long long)(ns_of(&m1b) - ns_of(&m0));
    /* 1 ms slack: the wall clock may be kept at a coarser grain. */
    check(dr >= 20000000 && dr >= lo - 1000000 && dr <= hi + 1000000, "Wanduhr laeuft mit der monotonen Uhr");
    errno = 0;
    check(clock_settime(CLOCK_REALTIME, &r1) == -1 && errno == EPERM, "clock_settime ohne Clock-Cap -> EPERM");

    struct tm g;
    time_t zero = 0, leap = 951782400, before = -1;
    check(gmtime_r(&zero, &g) && g.tm_year == 70 && g.tm_mon == 0 && g.tm_mday == 1 && g.tm_wday == 4 &&
              g.tm_hour == 0,
          "gmtime_r(0) = Do 1970-01-01");
    check(gmtime_r(&leap, &g) && g.tm_year == 100 && g.tm_mon == 1 && g.tm_mday == 29 && g.tm_wday == 2 &&
              g.tm_yday == 59,
          "gmtime_r: 2000-02-29 (Schalttag, Di)");
    check(gmtime_r(&before, &g) && g.tm_year == 69 && g.tm_mon == 11 && g.tm_mday == 31 && g.tm_hour == 23 &&
              g.tm_sec == 59,
          "gmtime_r(-1) = 1969-12-31 23:59:59");
    struct tm odd = {.tm_year = 124, .tm_mon = 11, .tm_mday = 31, .tm_hour = 23, .tm_min = 59, .tm_sec = 60};
    check(timegm(&odd) == 1735689600 && odd.tm_year == 125 && odd.tm_mon == 0 && odd.tm_mday == 1 && odd.tm_sec == 0,
          "timegm normalisiert 2024-12-31 23:59:60 -> 2025-01-01");
    check(timegm(gmtime_r(&leap, &g)) == leap, "timegm(gmtime(t)) == t");
    gmtime_r(&t, &g);
    printf("   [libctest] Wanduhr: %04d-%02d-%02d %02d:%02d:%02d UTC\n", g.tm_year + 1900, g.tm_mon + 1, g.tm_mday,
           g.tm_hour, g.tm_min, g.tm_sec);

    check(sysconf(_SC_PAGESIZE) == 4096, "sysconf(_SC_PAGESIZE)");
    long cpus = sysconf(_SC_NPROCESSORS_CONF);
    long online = sysconf(_SC_NPROCESSORS_ONLN);
    check(cpus >= 1 && online >= 1 && online <= cpus, "sysconf CPUs");
    long phys = sysconf(_SC_PHYS_PAGES), avail = sysconf(_SC_AVPHYS_PAGES);
    check(phys > 1000 && avail > 0 && avail < phys, "sysconf RAM-Seiten");

    struct utsname u;
    check(uname(&u) == 0 && strcmp(u.sysname, "Xernel") == 0 && u.release[0] != 0,
          "uname");
    printf("   [libctest] %s %s %s, %ld CPU(s), \"%s\", Uhr-Aufloesung %ld ns\n",
           u.sysname, u.release, u.machine, cpus, u.version, (long)ns_of(&res));
}

static int fails_with(int r, int e) { return r == -1 && errno == e; }

static void test_files(void) {
    char buf[64];
    struct stat st;

    /* Seeded content from the server. */
    FILE *motd = fopen("/etc/motd", "r");
    check(motd && fgets(buf, sizeof buf, motd) && strcmp(buf, "Willkommen auf Xernel.\n") == 0,
          "fopen/fgets /etc/motd");
    if (motd) fclose(motd);

    check(mkdir("/tmp/t", 0755) == 0, "mkdir");
    errno = 0;
    check(fails_with(mkdir("/tmp/t", 0755), EEXIST), "mkdir doppelt -> EEXIST");

    int fd = open("/tmp/t/a.txt", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    check(fd >= 3, "open O_CREAT");
    check(write(fd, "hallo welt\n", 11) == 11, "write");
    check(close(fd) == 0, "close");

    check(stat("/tmp/t/a.txt", &st) == 0 && S_ISREG(st.st_mode) && st.st_size == 11, "stat Datei");
    check(stat("/tmp/t", &st) == 0 && S_ISDIR(st.st_mode), "stat Verzeichnis");

    fd = open("/tmp/t/a.txt", O_RDWR);
    check(pwrite(fd, "WELT", 4, 6) == 4, "pwrite");
    memset(buf, 0, sizeof buf);
    check(pread(fd, buf, sizeof buf, 0) == 11 && strcmp(buf, "hallo WELT\n") == 0, "pread");
    check(lseek(fd, 0, SEEK_END) == 11, "lseek SEEK_END");
    check(read(fd, buf, 8) == 0, "read am Dateiende -> 0");
    close(fd);

    FILE *f = fopen("/tmp/t/a.txt", "a");
    check(f && fprintf(f, "%d\n", 42) == 3, "fopen \"a\" + fprintf");
    if (f) fclose(f);
    check(stat("/tmp/t/a.txt", &st) == 0 && st.st_size == 14, "Anhaengen vergroessert die Datei");

    /* Bigger than one shared frame: xlibc must split the transfer. */
    enum { BIG = 20000 };
    unsigned char *big = malloc(BIG), *back = malloc(BIG);
    for (int i = 0; i < BIG; i++) big[i] = (unsigned char)(i * 7);
    fd = open("/tmp/t/big.bin", O_CREAT | O_RDWR, 0644);
    check(write(fd, big, BIG) == BIG, "write 20000 B (mehrere Rahmen)");
    check(lseek(fd, 0, SEEK_SET) == 0 && read(fd, back, BIG) == BIG && memcmp(big, back, BIG) == 0,
          "read 20000 B zurueck, identisch");
    check(ftruncate(fd, 100) == 0 && fstat(fd, &st) == 0 && st.st_size == 100, "ftruncate");
    close(fd);
    free(big);
    free(back);

    DIR *d = opendir("/tmp/t");
    int seen_a = 0, seen_big = 0, entries = 0;
    struct dirent *e;
    while (d && (e = readdir(d)) != 0) {
        entries++;
        if (strcmp(e->d_name, "a.txt") == 0 && e->d_type == DT_REG) seen_a = 1;
        if (strcmp(e->d_name, "big.bin") == 0) seen_big = 1;
    }
    check(d && entries == 2 && seen_a && seen_big, "opendir/readdir");
    if (d) closedir(d);

    errno = 0;
    check(fails_with(open("/gibt/es/nicht", O_RDONLY), ENOENT), "open fehlt -> ENOENT");
    check(fails_with(open("/tmp/t", O_WRONLY), EISDIR), "Verzeichnis schreiben -> EISDIR");
    check(fails_with(open("/tmp/t/a.txt/x", O_CREAT | O_WRONLY, 0644), ENOTDIR), "Datei als Verzeichnis -> ENOTDIR");
    check(fails_with(open("/tmp/t/a.txt", O_CREAT | O_EXCL | O_WRONLY, 0644), EEXIST), "O_EXCL -> EEXIST");
    check(fails_with(rmdir("/tmp/t"), ENOTEMPTY), "rmdir nicht leer -> ENOTEMPTY");
    check(fails_with(unlink("/tmp/t"), EISDIR), "unlink Verzeichnis -> EISDIR");
    check(fails_with(write(50, "x", 1), EBADF), "write auf fd 50 -> EBADF");

    /* POSIX: an unlinked file stays readable through an open descriptor. */
    fd = open("/tmp/t/a.txt", O_RDONLY);
    check(unlink("/tmp/t/a.txt") == 0, "unlink");
    check(fails_with(stat("/tmp/t/a.txt", &st), ENOENT), "nach unlink -> ENOENT");
    memset(buf, 0, sizeof buf);
    check(read(fd, buf, 5) == 5 && memcmp(buf, "hallo", 5) == 0, "offener fd ueberlebt unlink");
    close(fd);

    check(remove("/tmp/t/big.bin") == 0 && remove("/tmp/t") == 0, "remove Datei + Verzeichnis");
    check(fails_with(stat("/tmp/t", &st), ENOENT), "Verzeichnis weg");
}

/* Slot in a child where the parent puts the endpoint it should use. */
#define CHILD_EP_SLOT 40

/* Child role "resolver": names through the DNS server the parent runs
 * (XERNEL_DNS in our environment). Each failure has its own exit code. */
static int resolver_child(void) {
    struct addrinfo hints, *res = 0;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo("test.xernel", "80", &hints, &res) != 0 || !res) return 1;
    struct sockaddr_in *sa = (struct sockaddr_in *)res->ai_addr;
    if (sa->sin_addr.s_addr != inet_addr("10.1.2.3") || sa->sin_port != htons(80) || res->ai_socktype != SOCK_STREAM) return 2;
    if (!res->ai_next || ((struct sockaddr_in *)res->ai_next->ai_addr)->sin_addr.s_addr != inet_addr("10.1.2.4")) return 3;
    freeaddrinfo(res);
    /* Unknown name: the server says NXDOMAIN. */
    res = 0;
    if (getaddrinfo("nix.xernel", 0, &hints, &res) != EAI_NONAME || res) return 4;
    struct hostent *h = gethostbyname("TEST.xernel."); /* case and the root dot */
    if (!h || h->h_length != 4 || memcmp(h->h_addr_list[0], "\x0a\x01\x02\x03", 4) != 0) return 5;
    if (gethostbyname("nix.xernel") || h_errno != HOST_NOT_FOUND) return 6;
    if (xernel_dns_cache_hits() < 1) return 11; /* the second test.xernel came from the cache */
    /* /etc/hosts comes before DNS (the parent wrote it). */
    res = 0;
    if (getaddrinfo("mein-alias", "http", &hints, &res) != 0 ||
        ((struct sockaddr_in *)res->ai_addr)->sin_addr.s_addr != inet_addr("10.9.8.7") ||
        ((struct sockaddr_in *)res->ai_addr)->sin_port != htons(80)) return 12;
    freeaddrinfo(res);
    if (getaddrinfo("test.xernel", "gibtsnicht", &hints, &res) != EAI_SERVICE) return 13;
    /* No DNS needed for these. */
    if (getaddrinfo("localhost", "7", &hints, &res) != 0 ||
        ((struct sockaddr_in *)res->ai_addr)->sin_addr.s_addr != htonl(INADDR_LOOPBACK)) return 7;
    freeaddrinfo(res);
    hints.ai_flags = AI_NUMERICHOST;
    if (getaddrinfo("test.xernel", 0, &hints, &res) != EAI_NONAME) return 8;
    if (getaddrinfo("192.168.1.9", "x", &hints, &res) != EAI_SERVICE) return 9;
    hints.ai_flags = 0;
    hints.ai_socktype = 0; /* both types */
    if (getaddrinfo("192.168.1.9", 0, &hints, &res) != 0 || !res->ai_next ||
        res->ai_socktype != SOCK_STREAM || res->ai_next->ai_socktype != SOCK_DGRAM || res->ai_next->ai_next) return 10;
    freeaddrinfo(res);
    return 0;
}

/* Child roles: run instead of the test suite when LIBCTEST_ROLE is set. */
static int child_role(const char *role, int argc, char **argv) {
    if (strcmp(role, "resolver") == 0) return resolver_child();
    if (strcmp(role, "netcrash") == 0 || strcmp(role, "netsleep") == 0) {
        /* Take UDP port 7200, then end without exit(): by a fault, or wait
         * to be killed. Only the sign of life can tell the server. */
        int u = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in sa;
        memset(&sa, 0, sizeof sa);
        sa.sin_family = AF_INET;
        sa.sin_port = htons(7200);
        if (u < 0 || bind(u, (struct sockaddr *)&sa, sizeof sa) != 0) return 1;
        /* Wait for the parent's word on that very port: it has seen the
         * port taken, now we may end (no race with its probing). */
        char cmd[16];
        for (;;) {
            ssize_t n = recv(u, cmd, sizeof cmd, 0);
            if (n == 5 && memcmp(cmd, "crash", 5) == 0 && role[3] == 'c') *(volatile int *)0x50000000 = 1;
        }
    }
    if (strcmp(role, "netuser") == 0) {
        /* Take a port and end without closing: exit has to give it back. */
        int u = socket(AF_INET, SOCK_DGRAM, 0), t = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in sa;
        memset(&sa, 0, sizeof sa);
        sa.sin_family = AF_INET;
        sa.sin_port = htons(7100);
        if (u < 0 || t < 0) return 1;
        if (bind(u, (struct sockaddr *)&sa, sizeof sa) != 0) return 2;
        if (bind(t, (struct sockaddr *)&sa, sizeof sa) != 0 || listen(t, 1) != 0) return 3;
        return 0;
    }
    if (strcmp(role, "args") == 0) {
        /* Exactly what the parent passed, empty strings and spaces included. */
        static const char *want[] = {"kind", "eins", "", "drei mit leerzeichen"};
        if (argc != 4 || argv[4] != 0) return 10 + argc;
        for (int i = 0; i < 4; i++)
            if (strcmp(argv[i], want[i]) != 0) return 20 + i;
        return getenv("LIBCTEST_ROLE") ? 0 : 30; /* env still readable */
    }
    if (strcmp(role, "epowner") == 0) {
        /* Hand the parent an endpoint of ours, then end: it dies with us. */
        xernel_slot_t own;
        if (xernel_endpoint_new(&own) != 0) return 1;
        if (xernel_send(CHILD_EP_SLOT, 7, own) != 0) return 2;
        struct timespec d = {0, 150000000};
        nanosleep(&d, 0);
        return 0;
    }
    if (strcmp(role, "noargs") == 0) return argc == 1 && argv[0][0] == 0 && argv[1] == 0 ? 0 : 1;
    if (strcmp(role, "echo") == 0) {
        /* Answer one call: the payload, upper-cased. */
        struct xernel_msg m;
        xernel_slot_t reply;
        if (xernel_recv(CHILD_EP_SLOT, &m, 0, &reply) != 0 || reply == XERNEL_NO_CAP) return 1;
        for (uint64_t i = 0; i < m.len; i++) m.data[i] = (uint8_t)toupper(m.data[i]);
        m.word += 1;
        return xernel_reply(reply, &m, XERNEL_NO_CAP) == 0 ? 0 : 2;
    }
    if (strcmp(role, "dier") == 0) {
        /* A server that dies mid-call: publish an own endpoint, take one
         * call, never answer it, end while a second call still waits. */
        xernel_slot_t ep, reply;
        struct xernel_msg m;
        if (xernel_endpoint_new(&ep) != 0) return 7;
        if (xernel_name_register("libctest.dier", ep) != 0) return 8;
        if (xernel_recv(ep, &m, 0, &reply) != 0 || reply == XERNEL_NO_CAP) return 9;
        struct timespec d = {0, 30 * 1000000};
        nanosleep(&d, 0);
        return 0;
    }
    if (strcmp(role, "crash_crashd") == 0) {
        /* The one-call way: introduce ourselves to crashd, then crash. */
        if (xernel_crashd_install("libctest-kind", "0.35.0") != 0) return 5;
        *(volatile int *)0x50000000 = 1;
        return 6; /* unreachable */
    }
    if (strcmp(role, "crash_self") == 0) {
        /* Register MYSELF for crash reports, then crash. No supervisor setup. */
        if (xernel_fault_watch_self(CHILD_EP_SLOT) != 0) return 3;
        *(volatile int *)0x50000000 = 1;
        return 4; /* unreachable */
    }
    return 99;
}

static uint64_t now_ns(void);

static void test_native_api(void) {
    xernel_slot_t ep, found, child, cap, none;

    check(xernel_endpoint_new(&ep) == 0 && ep != XERNEL_NO_CAP, "xernel_endpoint_new (eigenes Budget)");

    /* Name service from C. */
    check(xernel_name_register("libctest.echo", ep) == 0, "xernel_name_register");
    errno = 0;
    check(xernel_name_register("libctest.echo", ep) == -1 && errno == EEXIST, "doppelt registrieren -> EEXIST");
    check(xernel_name_lookup("libctest.echo", &found) == 0 && found != XERNEL_NO_CAP, "xernel_name_lookup");
    xernel_slot_free(found);
    check(xernel_name_unregister("libctest.echo") == 0, "xernel_name_unregister");
    errno = 0;
    check(xernel_name_lookup("libctest.echo", &found) == -1 && errno == ENOENT, "nach unregister -> ENOENT");
    /* Waiting for a name (0.57): there at once, or ETIMEDOUT after the limit. */
    check(xernel_name_await("vfs", 1000, &found) == 0 && found != XERNEL_NO_CAP, "xernel_name_await(vfs) sofort");
    xernel_slot_free(found);
    uint64_t w0 = now_ns();
    errno = 0;
    int aw = xernel_name_await("libctest.niemals", 40, &found);
    uint64_t waited = now_ns() - w0;
    check(aw == -1 && errno == ETIMEDOUT && waited >= 40000000ull && waited < 5000000000ull,
          "xernel_name_await ohne Anmeldung -> ETIMEDOUT nach dem Zeitlimit");

    /* Call/Reply: a child serves one call on our endpoint. */
    char *echo_env[] = {"LIBCTEST_ROLE=echo", 0};
    long pid = xernel_spawn("libctest.elf", echo_env, XERNEL_SPAWN_SUSPENDED, &child);
    check(pid > 0 && xernel_cap_grant(child, ep, CHILD_EP_SLOT) == 0 && xernel_resume(child) == 0,
          "xernel_spawn (angehalten) + cap_grant + resume");
    struct xernel_msg m = {.word = 41, .len = 6};
    memcpy(m.data, "xernel", 6);
    check(xernel_call(ep, &m, XERNEL_NO_CAP, &none) == 0 && m.word == 42 && m.len == 6 &&
              memcmp(m.data, "XERNEL", 6) == 0 && none == XERNEL_NO_CAP,
          "xernel_call: Antwort vom Echo-Kind");
    check(xernel_wait(child) == 0, "Echo-Kind beendet, Exit 0");
    xernel_slot_free(child);

    /* Argument vector (0.44): what xernel_spawnv sends arrives as argv. */
    char *args_env[] = {"LIBCTEST_ROLE=args", 0};
    char *args_argv[] = {"kind", "eins", "", "drei mit leerzeichen", 0};
    pid = xernel_spawnv("libctest.elf", args_argv, args_env, 0, &child);
    long args_ec = pid > 0 ? xernel_wait(child) : -1;
    check(args_ec == 0, "xernel_spawnv: argc 4, argv inkl. leerem Argument");
    if (pid > 0) xernel_slot_free(child);
    char *noargs_env[] = {"LIBCTEST_ROLE=noargs", 0};
    pid = xernel_spawn("libctest.elf", noargs_env, 0, &child);
    check(pid > 0 && xernel_wait(child) == 0, "xernel_spawn ohne argv: argc 1, argv[0] leer");
    if (pid > 0) xernel_slot_free(child);
    printf("   [libctest] argv: Kind mit 4 Argumenten (eins leer) -> Exit %ld (0 = alle angekommen), ohne argv argc 1\n", args_ec);

    /* Self-registered crash report: the child routes its OWN faults to us. */
    char *crash_env[] = {"LIBCTEST_ROLE=crash_self", 0};
    pid = xernel_spawn("libctest.elf", crash_env, XERNEL_SPAWN_SUSPENDED, &child);
    check(pid > 0 && xernel_cap_grant(child, ep, CHILD_EP_SLOT) == 0 && xernel_resume(child) == 0,
          "Absturz-Kind gestartet");
    uint64_t kind = 0, fpid = 0;
    struct xernel_fault f = {0};
    check(xernel_recv(ep, &m, &cap, 0) == 0 && xernel_fault_parse(m.word, &kind, &fpid) &&
              kind == XERNEL_FAULT_PAGE && (long)fpid == pid,
          "Selbstanmeldung: Absturzmeldung kommt an");
    check(cap != XERNEL_NO_CAP && xernel_fault_info(cap, &f) == 0 && f.addr == 0x50000000 &&
              f.vector == XERNEL_VECTOR_PAGE_FAULT,
          "xernel_fault_info: Adresse + Vektor");
    check(xernel_wait(child) == 256, "Absturz-Kind: Exit 256");
    printf("   [libctest] Absturzbericht per Selbstanmeldung: pid %ld, Art %lu, Adresse %#lx, ip %#lx\n",
           pid, (unsigned long)f.kind, (unsigned long)f.addr, (unsigned long)f.ip);
    xernel_slot_free(cap);
    xernel_slot_free(child);
    xernel_slot_free(ep);

    /* crashd: a crash becomes a report file. */
    char *crashd_env[] = {"LIBCTEST_ROLE=crash_crashd", "XERNEL_NAMES=6", 0};
    pid = xernel_spawn("libctest.elf", crashd_env, XERNEL_SPAWN_SUSPENDED, &child);
    /* The child needs its own name-service cap: hand on a copy of ours. */
    int started = pid > 0 && xernel_cap_grant(child, 6, 6) == 0 && xernel_resume(child) == 0;
    check(started, "Kind fuer crashd gestartet");
    check(xernel_wait(child) == 256, "crashd-Kind: Exit 256");
    xernel_slot_free(child);
    char path[64], line[64];
    snprintf(path, sizeof path, "/var/crash/libctest-kind-%ld.txt", pid);
    /* crashd writes asynchronously — and, with several CPUs, truly in
     * parallel: the file can exist before its content does (the data lands
     * at fclose). Read until the report is complete. */
    int have_file = 0, saw_addr = 0, saw_version = 0, saw_kind = 0;
    /* Wait by the clock (10 s), not by a number of tries (0.57). */
    uint64_t report_deadline = now_ns() + 10000000000ull;
    while (!(saw_addr && saw_version && saw_kind) && now_ns() < report_deadline) {
        FILE *rep = fopen(path, "r");
        if (rep) {
            have_file = 1;
            while (fgets(line, sizeof line, rep)) {
                if (strcmp(line, "addr: 0x50000000\n") == 0) saw_addr = 1;
                if (strcmp(line, "version: 0.35.0\n") == 0) saw_version = 1;
                if (strcmp(line, "kind: page_fault\n") == 0) saw_kind = 1;
            }
            fclose(rep);
        }
        if (!(saw_addr && saw_version && saw_kind)) sched_yield();
    }
    check(have_file && saw_addr && saw_version && saw_kind, "crashd: Bericht-Datei mit Version, Art, Adresse");
}

/* ---------------------------------------------------------------- threads */

static uint64_t now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000u + (uint64_t)t.tv_nsec;
}

static pthread_mutex_t counter_lock = PTHREAD_MUTEX_INITIALIZER;
static long counter;

static void *count_up(void *arg) {
    long n = (long)arg;
    for (long i = 0; i < n; i++) {
        pthread_mutex_lock(&counter_lock);
        long v = counter;
        if (i % 97 == 0) sched_yield(); /* invite a race if the lock were broken */
        counter = v + 1;
        pthread_mutex_unlock(&counter_lock);
    }
    return (void *)(n * 2);
}

/* A bounded queue: producer thread, consumer = main thread. */
static pthread_mutex_t q_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t q_nonempty = PTHREAD_COND_INITIALIZER;
static pthread_cond_t q_nonfull = PTHREAD_COND_INITIALIZER;
static int queue[4], q_len, q_head;

static void *produce(void *arg) {
    (void)arg;
    for (int i = 1; i <= 100; i++) {
        pthread_mutex_lock(&q_lock);
        while (q_len == 4) pthread_cond_wait(&q_nonfull, &q_lock);
        queue[(q_head + q_len) % 4] = i;
        q_len++;
        pthread_cond_signal(&q_nonempty);
        pthread_mutex_unlock(&q_lock);
    }
    return 0;
}

static void *errno_thread(void *arg) {
    (void)arg;
    errno = 0;
    strtol("1", 0, 1); /* sets EINVAL in THIS thread */
    return (void *)(long)errno;
}

static pthread_once_t once = PTHREAD_ONCE_INIT;
static int once_runs;
static void once_fn(void) { once_runs++; }
static void *call_once(void *arg) { (void)arg; pthread_once(&once, once_fn); return 0; }

static void *file_writer(void *arg) {
    long id = (long)arg;
    char path[32], buf[16];
    snprintf(path, sizeof path, "/tmp/thr%ld.txt", id);
    for (int round = 0; round < 10; round++) {
        FILE *f = fopen(path, "w");
        if (!f) return (void *)1;
        fprintf(f, "t%ld r%d", id, round);
        fclose(f);
        f = fopen(path, "r");
        if (!f || !fgets(buf, sizeof buf, f)) return (void *)2;
        fclose(f);
        char want[16];
        snprintf(want, sizeof want, "t%ld r%d", id, round);
        if (strcmp(buf, want) != 0) return (void *)3;
    }
    remove(path);
    return 0;
}

static void test_threads(void) {
    pthread_t t[4];
    int ok = 1;
    for (long i = 0; i < 4; i++) ok &= pthread_create(&t[i], 0, count_up, (void *)2500L) == 0;
    long rets = 0;
    for (int i = 0; i < 4; i++) {
        void *r = 0;
        ok &= pthread_join(t[i], &r) == 0;
        rets += (long)r;
    }
    check(ok && counter == 10000, "4 Threads x 2500 unter Mutex = 10000");
    check(rets == 4 * 5000, "pthread_join liefert Rueckgabewerte");

    pthread_t prod;
    long sum = 0;
    pthread_create(&prod, 0, produce, 0);
    for (int got = 0; got < 100; got++) {
        pthread_mutex_lock(&q_lock);
        while (q_len == 0) pthread_cond_wait(&q_nonempty, &q_lock);
        sum += queue[q_head];
        q_head = (q_head + 1) % 4;
        q_len--;
        pthread_cond_signal(&q_nonfull);
        pthread_mutex_unlock(&q_lock);
    }
    pthread_join(prod, 0);
    check(sum == 5050, "Erzeuger/Verbraucher mit Condition Variables (Summe 5050)");

    errno = 0;
    pthread_t e;
    void *their = 0;
    pthread_create(&e, 0, errno_thread, 0);
    pthread_join(e, &their);
    check((long)their == EINVAL && errno == 0, "errno ist pro Thread");

    pthread_t o[3];
    for (int i = 0; i < 3; i++) pthread_create(&o[i], 0, call_once, 0);
    for (int i = 0; i < 3; i++) pthread_join(o[i], 0);
    check(once_runs == 1, "pthread_once laeuft genau einmal");

    pthread_mutex_t rm;
    pthread_mutexattr_t ra;
    pthread_mutexattr_init(&ra);
    pthread_mutexattr_settype(&ra, PTHREAD_MUTEX_RECURSIVE);
    pthread_mutex_init(&rm, &ra);
    check(pthread_mutex_lock(&rm) == 0 && pthread_mutex_lock(&rm) == 0 && pthread_mutex_unlock(&rm) == 0 &&
              pthread_mutex_unlock(&rm) == 0 && pthread_mutex_trylock(&rm) == 0,
          "rekursiver Mutex");
    pthread_mutex_unlock(&rm);
    check(pthread_mutex_trylock(&counter_lock) == 0 && pthread_mutex_trylock(&counter_lock) == EBUSY,
          "trylock auf belegtem Mutex -> EBUSY");
    pthread_mutex_unlock(&counter_lock);

    pthread_t w[3];
    long bad = 0;
    for (long i = 0; i < 3; i++) pthread_create(&w[i], 0, file_writer, (void *)i);
    for (int i = 0; i < 3; i++) {
        void *r = 0;
        pthread_join(w[i], &r);
        bad += (long)r;
    }
    check(bad == 0, "3 Threads nutzen gleichzeitig Dateien (eine Sitzung)");

    /* Timed waits: the futex timeout is real time. */
    uint64_t t0 = now_ns();
    struct timespec d = {0, 30 * 1000000};
    check(nanosleep(&d, 0) == 0, "nanosleep");
    uint64_t slept = now_ns() - t0;
    check(slept >= 30000000u && slept < 500000000u, "nanosleep(30 ms) dauert >= 30 ms");

    pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
    pthread_cond_t c = PTHREAD_COND_INITIALIZER;
    struct timespec abs;
    clock_gettime(CLOCK_MONOTONIC, &abs);
    abs.tv_nsec += 40 * 1000000;
    if (abs.tv_nsec >= 1000000000) { abs.tv_sec++; abs.tv_nsec -= 1000000000; }
    t0 = now_ns();
    pthread_mutex_lock(&m);
    int r = pthread_cond_timedwait(&c, &m, &abs);
    pthread_mutex_unlock(&m);
    uint64_t waited = now_ns() - t0;
    check(r == ETIMEDOUT && waited >= 30000000u, "pthread_cond_timedwait -> ETIMEDOUT nach Ablauf");
    printf("   [libctest] Threads: Zaehler %ld, Summe %ld, nanosleep %lu us, timedwait %lu us\n", counter, sum,
           (unsigned long)(slept / 1000), (unsigned long)(waited / 1000));
}

/* Receive with a time limit and poll over several endpoints. */
static xernel_slot_t late_ep;
static void *send_late(void *arg) {
    (void)arg;
    struct timespec d = {0, 30 * 1000000};
    nanosleep(&d, 0);
    xernel_send(late_ep, 77, XERNEL_NO_CAP);
    return 0;
}

/* Backpressure (0.46): an endpoint queues at most XERNEL_QUEUE_MAX sends. */
static xernel_slot_t bp_ep;
static volatile int bp_sent;

static void *blocked_sender(void *arg) {
    (void)arg;
    bp_sent = xernel_send(bp_ep, 1000, XERNEL_NO_CAP) == 0 ? 1 : -1;
    return 0;
}

/* SMP (0.48): two threads play ping-pong through shared memory, without a
 * single system call. On one CPU every hand-over needs a preemption (a timer
 * tick, 10-16 ms); only when both threads truly run at the same time on two
 * CPUs does a round take microseconds. */
#define PINGPONG_ROUNDS 200
static volatile int pp_ball;
static volatile int pp_partner_cpu = -1;

static void *pp_partner(void *arg) {
    (void)arg;
    for (int i = 0; i < PINGPONG_ROUNDS; i++) {
        while (__atomic_load_n(&pp_ball, __ATOMIC_ACQUIRE) != 2 * i + 1) { }
        if (i == PINGPONG_ROUNDS / 2) pp_partner_cpu = sched_getcpu();
        __atomic_store_n(&pp_ball, 2 * i + 2, __ATOMIC_RELEASE);
    }
    return 0;
}

static void test_smp(void) {
    long online = sysconf(_SC_NPROCESSORS_ONLN);
    if (online < 2) {
        printf("   [libctest] SMP: nur %ld CPU online, Parallel-Test entfaellt\n", online);
        return;
    }
    pthread_t t;
    pp_ball = 0;
    check(pthread_create(&t, 0, pp_partner, 0) == 0, "SMP: Partner-Thread gestartet");
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    int my_cpu = -1;
    for (int i = 0; i < PINGPONG_ROUNDS; i++) {
        __atomic_store_n(&pp_ball, 2 * i + 1, __ATOMIC_RELEASE);
        while (__atomic_load_n(&pp_ball, __ATOMIC_ACQUIRE) != 2 * i + 2) { }
        if (i == PINGPONG_ROUNDS / 2) my_cpu = sched_getcpu();
    }
    clock_gettime(CLOCK_MONOTONIC, &b);
    pthread_join(t, 0);
    long us = (b.tv_sec - a.tv_sec) * 1000000L + (b.tv_nsec - a.tv_nsec) / 1000;
    long tick_us = 10000; /* the shortest tick of any port (Arm: 10 ms) */
    printf("   [libctest] SMP: %d Ping-Pong-Runden ohne Syscall in %ld us (CPU %d und %d)\n",
           PINGPONG_ROUNDS, us, my_cpu, pp_partner_cpu);
    check(my_cpu >= 0 && pp_partner_cpu >= 0 && my_cpu != pp_partner_cpu,
          "SMP: die Threads liefen auf zwei CPUs zugleich");
    check(us < PINGPONG_ROUNDS * tick_us / 4, "SMP: Ping-Pong schneller als ein Tick pro Runde");
}

static void test_backpressure(void) {
    xernel_slot_t ep, child, budget, got = XERNEL_NO_CAP;
    struct xernel_msg m;
    check(xernel_endpoint_new(&ep) == 0, "Endpunkt fuer den Rueckstau");
    bp_ep = ep;
    int n = 0;
    errno = 0;
    while (n < 1000 && xernel_send_timeout(ep, (uint64_t)n, XERNEL_NO_CAP, 0) == 0) n++;
    check(n == XERNEL_QUEUE_MAX && errno == ETIMEDOUT, "Warteschlange voll nach 64 SENDs");
    uint64_t t0 = now_ns();
    errno = 0;
    int r = xernel_send_timeout(ep, 999, XERNEL_NO_CAP, 30 * 1000000ull);
    uint64_t waited = now_ns() - t0;
    check(r == -1 && errno == ETIMEDOUT && waited >= 30 * 1000000ull, "send_timeout wartet 30 ms, sendet nichts");

    pthread_t t;
    bp_sent = 0;
    pthread_create(&t, 0, blocked_sender, 0);
    struct timespec d = {0, 30000000};
    nanosleep(&d, 0);
    check(bp_sent == 0, "SEND wartet bei voller Warteschlange");
    check(xernel_recv(ep, &m, 0, 0) == 0 && m.word == 0, "Empfaenger nimmt eine Nachricht");
    pthread_join(t, 0);
    check(bp_sent == 1, "dann kommt der wartende SEND durch");
    int order = 1;
    for (uint64_t i = 1; i < XERNEL_QUEUE_MAX; i++)
        if (xernel_recv(ep, &m, 0, 0) != 0 || m.word != i) order = 0;
    check(order && xernel_recv(ep, &m, 0, 0) == 0 && m.word == 1000, "Reihenfolge bleibt, der Wartende zuletzt");
    errno = 0;
    check(xernel_recv_timeout(ep, &m, 0, 0, 0) == -1 && errno == ETIMEDOUT, "danach leer");

    /* Waiting for room on an endpoint whose owner ends: the send fails. */
    char *env[] = {"LIBCTEST_ROLE=epowner", 0};
    long pid = xernel_spawn("libctest.elf", env, XERNEL_SPAWN_SUSPENDED, &child);
    int up = pid > 0 && xernel_cap_grant(child, ep, CHILD_EP_SLOT) == 0 &&
             xernel_budget_split(XERNEL_BUDGET_SLOT, 1024, &budget) == 0 &&
             xernel_cap_grant(child, budget, XERNEL_BUDGET_SLOT) == 0 && xernel_resume(child) == 0;
    check(up && xernel_recv(ep, &m, &got, 0) == 0 && m.word == 7 && got != XERNEL_NO_CAP,
          "Kind schickt seinen Endpunkt");
    n = 0;
    while (n < 1000 && xernel_send_timeout(got, (uint64_t)n, XERNEL_NO_CAP, 0) == 0) n++;
    t0 = now_ns();
    errno = 0;
    r = xernel_send(got, 1, XERNEL_NO_CAP);
    waited = now_ns() - t0;
    check(n == XERNEL_QUEUE_MAX && r == -1 && errno == EPERM && waited > 50 * 1000000ull,
          "wartender SEND scheitert, wenn der Endpunkt stirbt");
    check(pid > 0 && xernel_wait(child) == 0, "Endpunkt-Kind beendet");
    if (pid > 0) xernel_slot_free(child);
    xernel_slot_free(got);
    xernel_slot_free(ep);
    printf("   [libctest] Rueckstau: %d Nachrichten pro Endpunkt, dann wartet SEND (%llu ms, bis der Besitzer starb)\n",
           XERNEL_QUEUE_MAX, (unsigned long long)(waited / 1000000));
}

static void test_poll(void) {
    xernel_slot_t a = XERNEL_NO_CAP, b = XERNEL_NO_CAP, n, cap, rep;
    struct xernel_msg m;
    uint64_t bits = 0;
    check(xernel_endpoint_new(&a) == 0 && xernel_endpoint_new(&b) == 0, "zwei Endpunkte");
    check(xernel_notification_new(&n) == 0, "xernel_notification_new");

    /* Empty endpoint: the time limit is real time, nothing is taken. */
    uint64_t t0 = now_ns();
    errno = 0;
    int r = xernel_recv_timeout(a, &m, &cap, &rep, 20 * 1000000ull);
    uint64_t limited = now_ns() - t0, waited;
    check(r == -1 && errno == ETIMEDOUT && cap == XERNEL_NO_CAP && rep == XERNEL_NO_CAP,
          "recv_timeout auf leerem Endpunkt -> ETIMEDOUT");
    check(limited >= 20000000u && limited < 500000000u, "recv_timeout(20 ms) wartet >= 20 ms");
    errno = 0;
    check(xernel_recv_timeout(a, &m, 0, 0, 0) == -1 && errno == ETIMEDOUT, "recv_timeout(0) schaut nur nach");
    errno = 0;
    check(xernel_notify_wait(n, 10 * 1000000ull, &bits) == -1 && errno == ETIMEDOUT, "wait(10 ms) ohne Signal -> ETIMEDOUT");

    /* Already queued when binding: signalled at once, nothing missed. */
    check(xernel_send(a, 11, XERNEL_NO_CAP) == 0, "send auf a (vor bind)");
    check(xernel_bind(a, n, 1) == 0 && xernel_bind(b, n, 2) == 0, "bind a->Bit 1, b->Bit 2");
    check(xernel_notify_wait(n, 0, &bits) == 0 && bits == 1, "wartende Nachricht vor bind -> Bit 1");
    check(xernel_recv_timeout(a, &m, 0, 0, 0) == 0 && m.word == 11, "a leeren");

    /* poll: one wait covers both endpoints; a sender thread wakes it early. */
    late_ep = b;
    pthread_t t;
    pthread_create(&t, 0, send_late, 0);
    t0 = now_ns();
    bits = 0;
    r = xernel_notify_wait(n, 2000ull * 1000000ull, &bits);
    waited = now_ns() - t0;
    check(r == 0 && bits == 2, "wait weckt bei Nachricht auf b (Bit 2)");
    check(waited < 1000000000u, "wait endet bei Ankunft, nicht beim Zeitlimit");
    check(xernel_recv_timeout(b, &m, 0, 0, 0) == 0 && m.word == 77, "Nachricht von b abholen");
    pthread_join(t, 0);

    /* Unbind: messages no longer signal. */
    check(xernel_bind(b, XERNEL_NO_CAP, 0) == 0, "unbind b");
    xernel_send(b, 5, XERNEL_NO_CAP);
    errno = 0;
    check(xernel_notify_wait(n, 0, &bits) == -1 && errno == ETIMEDOUT, "nach unbind kein Signal");
    check(xernel_recv_timeout(b, &m, 0, 0, XERNEL_FOREVER) == 0 && m.word == 5, "recv_timeout(FOREVER) holt ab");

    /* Without the capability nothing works. */
    errno = 0;
    check(xernel_bind(a, 63, 1) == -1 && errno == EPERM, "bind ohne Notification-Cap -> EPERM");
    check(xernel_notify_signal(n, 8) == 0 && xernel_notify_wait(n, XERNEL_FOREVER, &bits) == 0 && bits == 8,
          "signal + wait(FOREVER)");
    printf("   [libctest] poll: Zeitlimit %lu us, Wecken nach %lu us\n",
           (unsigned long)(limited / 1000), (unsigned long)(waited / 1000));
    xernel_slot_free(a);
    xernel_slot_free(b);
    xernel_slot_free(n);
}

/* Calls with a time limit, and servers that die. */
static xernel_slot_t dier_ep;
static void *call_dier(void *arg) {
    (void)arg;
    struct xernel_msg m = {.word = 2};
    errno = 0;
    int r = xernel_call(dier_ep, &m, XERNEL_NO_CAP, 0);
    return (void *)(long)(r == -1 && errno == EPIPE);
}

static void test_call_lifetime(void) {
    xernel_slot_t e, child, budget, found;
    struct xernel_msg m = {.word = 1};

    /* CALL with a deadline on an endpoint nobody serves. */
    check(xernel_endpoint_new(&e) == 0 && xernel_endpoint_alive(e) == 1, "eigener Endpunkt lebt");
    xernel_slot_t tok;
    check(xernel_token_new(&tok) == 0 && xernel_token_alive(tok) == 1, "eigenes Lebenszeichen (Token): lebt");
    errno = 0;
    check(xernel_token_alive(e) == -1 && errno == EPERM, "Endpunkt ist kein Token -> EPERM");
    xernel_slot_free(tok);
    uint64_t t0 = now_ns();
    errno = 0;
    int r = xernel_call_timeout(e, &m, XERNEL_NO_CAP, 0, 20 * 1000000ull);
    uint64_t limited = now_ns() - t0;
    check(r == -1 && errno == ETIMEDOUT && limited >= 20000000u && limited < 500000000u,
          "call_timeout(20 ms) ohne Empfaenger -> ETIMEDOUT");
    errno = 0;
    check(xernel_recv_timeout(e, &m, 0, 0, 0) == -1 && errno == ETIMEDOUT,
          "abgelaufener Call wurde zurueckgezogen");

    /* A server dies: one call it holds, one still queued — both fail. */
    char *env[] = {"LIBCTEST_ROLE=dier", "XERNEL_NAMES=6", 0};
    long pid = xernel_spawn("libctest.elf", env, XERNEL_SPAWN_SUSPENDED, &child);
    int up = pid > 0 && xernel_cap_grant(child, 6, 6) == 0 &&
             xernel_budget_split(XERNEL_BUDGET_SLOT, 1024, &budget) == 0 &&
             xernel_cap_grant(child, budget, XERNEL_BUDGET_SLOT) == 0 && xernel_resume(child) == 0;
    check(up, "Server-Kind mit eigenem Budget gestartet");
    /* Since 0.57: sleep in the name service until the child registers. */
    found = XERNEL_NO_CAP;
    if (xernel_name_await("libctest.dier", 30000, &found) != 0) {
        found = XERNEL_NO_CAP;
    }
    check(found != XERNEL_NO_CAP, "Kind hat sich angemeldet (xernel_name_await)");
    dier_ep = found;
    pthread_t t;
    pthread_create(&t, 0, call_dier, 0);
    t0 = now_ns();
    errno = 0;
    m.word = 1;
    r = xernel_call(found, &m, XERNEL_NO_CAP, 0);
    int main_epipe = r == -1 && errno == EPIPE;
    void *thread_epipe = 0;
    pthread_join(t, &thread_epipe);
    uint64_t died = now_ns() - t0;
    check(main_epipe && thread_epipe, "beide Calls -> EPIPE, als der Server starb (gehalten + wartend)");
    check(xernel_wait(child) == 0, "Server-Kind beendet");
    check(xernel_endpoint_alive(found) == 0, "Endpunkt des toten Servers ist tot");
    errno = 0;
    check(xernel_call(found, &m, XERNEL_NO_CAP, 0) == -1 && errno == EPIPE, "Call auf toten Endpunkt -> sofort EPIPE");
    check(xernel_send(found, 1, XERNEL_NO_CAP) == -1, "send auf toten Endpunkt scheitert");
    xernel_slot_free(found);

    /* The name service forgets the dead server's name. */
    errno = 0;
    check(xernel_name_lookup("libctest.dier", &found) == -1 && errno == ENOENT, "Name des toten Servers -> ENOENT");
    check(xernel_name_register("libctest.dier", e) == 0, "Name neu vergeben (kein EEXIST)");
    check(xernel_name_unregister("libctest.dier") == 0, "und wieder abgemeldet");
    xernel_slot_free(e);
    printf("   [libctest] Call-Frist %lu us, toter Server erkannt nach %lu us\n",
           (unsigned long)(limited / 1000), (unsigned long)(died / 1000));
}

/* atexit handlers run last-registered-first. The second one sets a flag the
 * first one checks; a wrong order turns into exit status 99. */
static int second_ran;
static void first_registered(void) {
    if (!second_ran) _exit(99);
    printf("   [libctest] atexit-Handler in richtiger Reihenfolge gelaufen\n");
}
static void second_registered(void) { second_ran = 1; }

/* /data lives on the data disk (since 0.41): a counter that survives a
 * reboot. xtask boots twice on the same disk and expects 1, then 2. */
static void test_persistence(void) {
    struct stat st;
    check(stat("/data", &st) == 0 && S_ISDIR(st.st_mode), "/data vorhanden (Daten-Platte gemountet)");
    errno = 0;
    check(fails_with(rmdir("/data"), EBUSY), "rmdir /data -> EBUSY (Mountpunkt)");

    int boots = 0;
    char line[64];
    FILE *f = fopen("/data/boots", "r");
    if (f) {
        check(fgets(line, sizeof line, f) != NULL, "/data/boots lesbar");
        boots = atoi(line);
        fclose(f);
    }
    boots++;
    f = fopen("/data/boots", "w");
    check(f && fprintf(f, "%d\n", boots) > 0 && fclose(f) == 0, "/data/boots schreiben");

    int r = mkdir("/data/log", 0755);
    check(r == 0 || errno == EEXIST, "mkdir /data/log");
    f = fopen("/data/log/starts", "a");
    check(f && fprintf(f, "start %d\n", boots) > 0 && fclose(f) == 0, "/data/log/starts anhaengen");

    /* Read back: the counter, and one log line per boot so far. */
    int lines = 0;
    f = fopen("/data/boots", "r");
    check(f && fgets(line, sizeof line, f) && atoi(line) == boots, "/data/boots zurueckgelesen");
    if (f) fclose(f);
    f = fopen("/data/log/starts", "r");
    while (f && fgets(line, sizeof line, f)) lines++;
    if (f) fclose(f);
    check(lines == boots, "eine Log-Zeile pro Start");
    printf("   [libctest] Startzaehler /data/boots: %d (Zeilen in /data/log/starts: %d)\n", boots, lines);

    /* A full /data (since 0.57): between the boots xtask puts BALLAST_FILES
     * files into the snapshot; byte i of file k is (i * 7 + k) & 0xff. The
     * system must start with them and hand back every byte. */
    enum { BALLAST_FILES = 4, BALLAST_BYTES = 1000 * 1024 };
    int present = 0, intact = 0;
    long total = 0;
    static unsigned char buf[16384];
    for (int k = 0; k < BALLAST_FILES; k++) {
        char path[32];
        snprintf(path, sizeof path, "/data/ballast%d", k);
        f = fopen(path, "r");
        if (!f) continue;
        present++;
        long off = 0;
        int ok = 1;
        size_t n;
        while ((n = fread(buf, 1, sizeof buf, f)) > 0) {
            for (size_t i = 0; i < n; i++) {
                if (buf[i] != (unsigned char)(((off + (long)i) * 7 + k) & 0xff)) ok = 0;
            }
            off += (long)n;
        }
        fclose(f);
        total += off;
        if (ok && off == BALLAST_BYTES) intact++;
    }
    if (present > 0) {
        check(present == BALLAST_FILES && intact == BALLAST_FILES, "Ballast in /data vollstaendig und unversehrt");
        printf("   [libctest] Bestand /data: %d Ballast-Dateien, %ld Bytes, %d unversehrt\n", present, total, intact);
    }
}

/* Read exactly n bytes (or until EOF/error, or 60 s without data). The
 * limit is the test's own: a socket without SO_RCVTIMEO whose peer never
 * sends would otherwise hang the boot test instead of failing it (0.57:
 * seen after failed connections, "Client -> Server"). */
static size_t recv_all(int fd, unsigned char *buf, size_t n) {
    size_t got = 0;
    while (got < n) {
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, 60000) <= 0) {
            printf("   [libctest] recv_all: 60 s ohne Daten (%lu von %lu Bytes)\n", (unsigned long)got, (unsigned long)n);
            break;
        }
        ssize_t r = recv(fd, buf + got, n - got, 0);
        if (r <= 0) break;
        got += (size_t)r;
    }
    return got;
}

static struct sockaddr_in loop_addr(int port) {
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof sa);
    sa.sin_family = AF_INET;
    sa.sin_port = htons((uint16_t)port);
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    return sa;
}

/* UDP over loopback (since 0.49). */
static void test_udp(void) {
    int a = socket(AF_INET, SOCK_DGRAM, 0), b = socket(AF_INET, SOCK_DGRAM, 0);
    check(a >= 3 && b >= 3, "socket(SOCK_DGRAM)");
    struct sockaddr_in sa = loop_addr(7000), from, me;
    check(bind(a, (struct sockaddr *)&sa, sizeof sa) == 0, "bind UDP 127.0.0.1:7000");
    int c = socket(AF_INET, SOCK_DGRAM, 0);
    errno = 0;
    check(bind(c, (struct sockaddr *)&sa, sizeof sa) == -1 && errno == EADDRINUSE, "zweites bind auf 7000 -> EADDRINUSE");
    close(c);
    check(sendto(b, "ping", 4, 0, (struct sockaddr *)&sa, sizeof sa) == 4, "sendto 127.0.0.1:7000");
    char buf[2048];
    socklen_t fl = sizeof from, ml = sizeof me;
    memset(&from, 0, sizeof from);
    ssize_t n = recvfrom(a, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl);
    check(getsockname(b, (struct sockaddr *)&me, &ml) == 0, "getsockname UDP");
    check(n == 4 && memcmp(buf, "ping", 4) == 0 && from.sin_addr.s_addr == htonl(INADDR_LOOPBACK) &&
              from.sin_port == me.sin_port && fl == sizeof from,
          "recvfrom: Daten und Absender stimmen");
    check(sendto(a, "pong!", 5, 0, (struct sockaddr *)&from, fl) == 5 && recv(b, buf, sizeof buf, 0) == 5 &&
              memcmp(buf, "pong!", 5) == 0,
          "Antwort an den Absender zurueck");
    /* Datagram boundaries hold; a short buffer cuts, the rest is gone. */
    sendto(b, "eins", 4, 0, (struct sockaddr *)&sa, sizeof sa);
    sendto(b, "zweizwei", 8, 0, (struct sockaddr *)&sa, sizeof sa);
    check(recv(a, buf, 2, 0) == 2 && recv(a, buf, sizeof buf, 0) == 8 && memcmp(buf, "zweizwei", 8) == 0,
          "Datagramm-Grenzen bleiben erhalten");
    errno = 0;
    check(recv(a, buf, sizeof buf, MSG_DONTWAIT) == -1 && errno == EAGAIN, "MSG_DONTWAIT ohne Daten -> EAGAIN");
    static char big[9000], bigin[9000];
    errno = 0;
    check(sendto(b, big, sizeof big, 0, (struct sockaddr *)&sa, sizeof sa) == -1 && errno == EMSGSIZE,
          "9000-Byte-Datagramm -> EMSGSIZE");
    struct timeval limit = {3, 0}; /* a lost fragment must fail, not hang */
    setsockopt(a, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
    for (int i = 0; i < 5000; i++) big[i] = (char)(i * 31 + 7);
    check(sendto(b, big, 5000, 0, (struct sockaddr *)&sa, sizeof sa) == 5000 && recv(a, bigin, sizeof bigin, 0) == 5000 &&
              memcmp(big, bigin, 5000) == 0,
          "5000-Byte-Datagramm in IP-Fragmenten, zusammengesetzt und unveraendert");
    /* Nobody on 7999: ICMP port unreachable -> connected UDP hears it. */
    int z = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in nobody = loop_addr(7999);
    errno = 0;
    check(connect(z, (struct sockaddr *)&nobody, sizeof nobody) == 0 && send(z, "?", 1, 0) == 1 &&
              recv(z, buf, sizeof buf, 0) == -1 && errno == ECONNREFUSED,
          "UDP an geschlossenen Port: ICMP unreachable -> ECONNREFUSED");
    close(z);
    /* Connected UDP: send/recv without addresses; others are not heard. */
    check(connect(b, (struct sockaddr *)&sa, sizeof sa) == 0 && send(b, "verbunden", 9, 0) == 9 &&
              recv(a, buf, sizeof buf, 0) == 9,
          "verbundenes UDP: send ohne Adresse");
    int d = socket(AF_INET, SOCK_DGRAM, 0);
    ml = sizeof me;
    getsockname(b, (struct sockaddr *)&me, &ml);
    me.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    sendto(d, "fremd", 5, 0, (struct sockaddr *)&me, sizeof me);
    sendto(a, "echt", 4, 0, (struct sockaddr *)&me, sizeof me);
    check(recv(b, buf, sizeof buf, 0) == 4 && memcmp(buf, "echt", 4) == 0, "verbundenes UDP hoert nur seinen Partner");
    errno = 0;
    check(send(d, "x", 1, 0) == -1 && errno == EDESTADDRREQ, "send auf unverbundenem UDP -> EDESTADDRREQ");
    close(a);
    close(b);
    close(d);
    c = socket(AF_INET, SOCK_DGRAM, 0);
    check(bind(c, (struct sockaddr *)&sa, sizeof sa) == 0, "nach close ist Port 7000 wieder frei");
    close(c);
}

/* The echo server thread: accept one connection, echo until EOF. */
static int echo_listener;
static void *echo_server(void *arg) {
    (void)arg;
    struct sockaddr_in peer;
    socklen_t pl = sizeof peer;
    int c = accept(echo_listener, (struct sockaddr *)&peer, &pl);
    if (c < 0) return (void *)1L;
    static unsigned char buf[4096];
    ssize_t n;
    while ((n = recv(c, buf, sizeof buf, 0)) > 0)
        if (send(c, buf, (size_t)n, 0) != n) return (void *)2L;
    close(c);
    return n == 0 ? 0 : (void *)3L;
}

/* Many short connections, closed the way HTTP servers do (0.57): reply,
 * shutdown(SHUT_WR), read the client's EOF, close. Both FINs are through
 * before the close — until 0.57 such a socket then waited 3 s for its timer,
 * the 40 sockets filled up and new SYNs were dropped (A4: ~1 in 100 requests
 * timed out). */
enum { SHORT_CONNS = 200 };
static int short_listener;
static void *short_server(void *arg) {
    (void)arg;
    for (int i = 0; i < SHORT_CONNS; i++) {
        int c = accept(short_listener, 0, 0);
        if (c < 0) return (void *)1L;
        char req[4];
        if (recv_all(c, (unsigned char *)req, 4) != 4) return (void *)2L;
        if (send(c, "pong", 4, 0) != 4) return (void *)3L;
        shutdown(c, SHUT_WR);
        char b;
        if (recv(c, &b, 1, 0) != 0) return (void *)4L; /* the client's EOF */
        close(c);
    }
    return 0;
}

static void test_tcp_many_short(void) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in sa = loop_addr(8081);
    check(bind(l, (struct sockaddr *)&sa, sizeof sa) == 0 && listen(l, SOMAXCONN) == 0, "bind + listen auf 127.0.0.1:8081");
    struct timeval tv = {10, 0};
    setsockopt(l, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    short_listener = l;
    pthread_t t;
    pthread_create(&t, 0, short_server, 0);
    int ok = 0;
    uint64_t worst = 0;
    for (int i = 0; i < SHORT_CONNS; i++) {
        uint64_t t0 = now_ns();
        int c = socket(AF_INET, SOCK_STREAM, 0);
        setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        char buf[8];
        int good = connect(c, (struct sockaddr *)&sa, sizeof sa) == 0 && send(c, "ping", 4, 0) == 4 &&
                   recv_all(c, (unsigned char *)buf, 4) == 4 && memcmp(buf, "pong", 4) == 0 &&
                   recv(c, buf, 1, 0) == 0;
        close(c);
        uint64_t d = now_ns() - t0;
        if (d > worst) worst = d;
        ok += good;
        if (!good) break; /* fail fast: the server thread may be gone */
    }
    void *rv = (void *)9L;
    pthread_join(t, &rv);
    close(l);
    /* Right away (well within the old 3-s timer), the sockets must be free
     * again: take as many as the server gives. (Timing alone proves nothing
     * here: the boot test drops every 7th data segment, also on loopback.) */
    enum { PROBE = 40 };
    int probe[PROBE], got = 0;
    while (got < PROBE && (probe[got] = socket(AF_INET, SOCK_STREAM, 0)) >= 0) got++;
    for (int i = 0; i < got; i++) close(probe[i]);
    printf("   [libctest] %d kurze Verbindungen: %d ok, laengste %lu ms; danach %d Sockets frei\n", SHORT_CONNS, ok,
           (unsigned long)(worst / 1000000), got);
    check(ok == SHORT_CONNS && rv == 0, "200 kurze Verbindungen (shutdown, EOF, close) alle bedient");
    check(got >= 36, "nach dem Schliessen sind die Sockets sofort wieder frei");
}

/* TCP servers over loopback (since 0.49). */
static void test_tcp_server(void) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in sa = loop_addr(8080), peer, me;
    check(bind(l, (struct sockaddr *)&sa, sizeof sa) == 0 && listen(l, 4) == 0, "bind + listen auf 127.0.0.1:8080");
    struct timeval quick = {0, 200000};
    setsockopt(l, SOL_SOCKET, SO_RCVTIMEO, &quick, sizeof quick);
    errno = 0;
    check(accept(l, 0, 0) == -1 && errno == EAGAIN, "accept ohne Verbindung -> EAGAIN nach SO_RCVTIMEO");

    /* Without a thread: connect completes against the backlog, accept later. */
    int c = socket(AF_INET, SOCK_STREAM, 0);
    check(connect(c, (struct sockaddr *)&sa, sizeof sa) == 0, "connect 127.0.0.1:8080 (in den Backlog)");
    socklen_t pl = sizeof peer, ml = sizeof me;
    int s = accept(l, (struct sockaddr *)&peer, &pl);
    check(s >= 3, "accept liefert die Verbindung");
    check(getsockname(c, (struct sockaddr *)&me, &ml) == 0 && peer.sin_port == me.sin_port &&
              peer.sin_addr.s_addr == htonl(INADDR_LOOPBACK),
          "accept meldet den Absender (= getsockname des Clients)");
    struct sockaddr_in p2;
    socklen_t p2l = sizeof p2;
    check(getpeername(c, (struct sockaddr *)&p2, &p2l) == 0 && p2.sin_port == htons(8080), "getpeername: Port 8080");
    char buf[64];
    check(send(c, "hallo", 5, 0) == 5 && recv_all(s, (unsigned char *)buf, 5) == 5 && memcmp(buf, "hallo", 5) == 0,
          "Client -> Server");
    check(send(s, "zurueck", 7, 0) == 7 && recv_all(c, (unsigned char *)buf, 7) == 7, "Server -> Client");
    close(s);
    check(recv(c, buf, sizeof buf, 0) == 0, "Server schliesst -> Client liest EOF");
    close(c);

    /* With a thread blocked in accept while we connect and talk. */
    echo_listener = l;
    pthread_t t;
    pthread_create(&t, 0, echo_server, 0);
    c = socket(AF_INET, SOCK_STREAM, 0);
    check(connect(c, (struct sockaddr *)&sa, sizeof sa) == 0, "connect, waehrend ein Thread in accept wartet");
    enum { BIG = 20000 };
    static unsigned char out[BIG], in[BIG];
    for (int i = 0; i < BIG; i++) out[i] = (unsigned char)(i * 13 + 1);
    struct timeval tv = {30, 0};
    setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    check(send(c, out, BIG, 0) == BIG && recv_all(c, in, BIG) == BIG && memcmp(in, out, BIG) == 0,
          "20000 Bytes Echo ueber den eigenen Server (Verlust auch auf Loopback)");
    close(c);
    void *rv = (void *)9L;
    pthread_join(t, &rv);
    check(rv == 0, "Server-Thread: accept, Echo bis EOF, close");

    /* A connection nobody accepted dies with the listener. */
    c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (struct sockaddr *)&sa, sizeof sa);
    close(l);
    setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    errno = 0;
    check(recv(c, buf, sizeof buf, 0) == -1 && errno == ECONNRESET, "Listener zu -> wartende Verbindung bekommt RST");
    close(c);
    c = socket(AF_INET, SOCK_STREAM, 0);
    errno = 0;
    check(connect(c, (struct sockaddr *)&sa, sizeof sa) == -1 && errno == ECONNREFUSED, "connect auf geschlossenen Port -> ECONNREFUSED");
    close(c);
    int ud = socket(AF_INET, SOCK_DGRAM, 0);
    errno = 0;
    check(listen(ud, 1) == -1 && errno == EOPNOTSUPP, "listen auf UDP -> EOPNOTSUPP");
    close(ud);
}

static int poll_target;
static void *send_later(void *arg) {
    (void)arg;
    struct timespec d = {0, 100000000};
    nanosleep(&d, 0);
    struct sockaddr_in sa = loop_addr(7300);
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    sendto(s, "spaet", 5, 0, (struct sockaddr *)&sa, sizeof sa);
    close(s);
    return 0;
}

/* poll/select, O_NONBLOCK, shutdown, getsockopt (since 0.50). */
static void test_socket_poll(void) {
    int u = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in sa = loop_addr(7300);
    char buf[64];
    check(bind(u, (struct sockaddr *)&sa, sizeof sa) == 0, "SOCK_NONBLOCK-Socket gebunden");
    errno = 0;
    check(recv(u, buf, sizeof buf, 0) == -1 && errno == EAGAIN, "O_NONBLOCK: recv ohne Daten -> EAGAIN sofort");
    check((fcntl(u, F_GETFL) & O_NONBLOCK) && fcntl(u, F_SETFL, 0) == 0 && !(fcntl(u, F_GETFL) & O_NONBLOCK),
          "fcntl F_GETFL/F_SETFL O_NONBLOCK");
    struct pollfd p[3] = {{u, POLLIN, 0}, {1, POLLOUT, 0}, {57, POLLIN, 0}};
    check(poll(p, 1, 100) == 0 && p[0].revents == 0, "poll ohne Daten -> 0 nach Zeitlimit");
    check(poll(p, 3, 0) == 2 && p[1].revents == POLLOUT && p[2].revents == POLLNVAL, "poll: Konsole bereit, ungueltiger fd -> POLLNVAL");
    poll_target = u;
    pthread_t t;
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    pthread_create(&t, 0, send_later, 0);
    p[0].revents = 0;
    int rc = poll(p, 1, 5000);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ms = (long)((t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000);
    pthread_join(t, 0);
    check(rc == 1 && p[0].revents == POLLIN && ms < 2000, "poll wacht auf, sobald ein Datagramm kommt");
    check(recv(u, buf, sizeof buf, 0) == 5, "das Datagramm ist danach lesbar");

    /* select over a listener and a UDP socket. */
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in la = loop_addr(8090);
    bind(l, (struct sockaddr *)&la, sizeof la);
    listen(l, 2);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (struct sockaddr *)&la, sizeof la);
    fd_set r;
    FD_ZERO(&r);
    FD_SET(l, &r);
    FD_SET(u, &r);
    struct timeval tv = {2, 0};
    int n = select(l > u ? l + 1 : u + 1, &r, 0, 0, &tv);
    check(n == 1 && FD_ISSET(l, &r) && !FD_ISSET(u, &r), "select: Listener mit wartender Verbindung lesbar, UDP nicht");
    int s = accept(l, 0, 0);
    int so = 0;
    socklen_t sl = sizeof so;
    check(getsockopt(s, SOL_SOCKET, SO_TYPE, &so, &sl) == 0 && so == SOCK_STREAM && sl == sizeof so &&
              getsockopt(u, SOL_SOCKET, SO_TYPE, &so, &sl) == 0 && so == SOCK_DGRAM,
          "getsockopt SO_TYPE");
    /* Half close: the client is done writing, can still read. */
    check(shutdown(c, SHUT_WR) == 0, "shutdown(SHUT_WR)");
    check(recv(s, buf, sizeof buf, 0) == 0, "Gegenseite liest EOF nach SHUT_WR");
    check(send(s, "noch was", 8, 0) == 8 && recv_all(c, (unsigned char *)buf, 8) == 8 && memcmp(buf, "noch was", 8) == 0,
          "nach SHUT_WR kommt noch etwas an");
    errno = 0;
    check(send(c, "x", 1, 0) == -1 && errno == EPIPE, "send nach SHUT_WR -> EPIPE");
    struct pollfd q = {c, POLLIN, 0};
    close(s);
    check(poll(&q, 1, 2000) == 1 && (q.revents & POLLIN) && recv(c, buf, sizeof buf, 0) == 0, "poll meldet EOF als POLLIN");
    close(c);
    /* A connection reset while waiting: SO_ERROR says why. */
    fcntl(l, F_SETFL, O_NONBLOCK);
    errno = 0;
    check(accept(l, 0, 0) == -1 && errno == EAGAIN, "O_NONBLOCK: accept ohne Verbindung -> EAGAIN");
    c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (struct sockaddr *)&la, sizeof la);
    close(l); /* unaccepted: c gets an RST */
    q.fd = c;
    q.revents = 0;
    int err = 0;
    sl = sizeof err;
    check(poll(&q, 1, 2000) == 1 && (q.revents & (POLLHUP | POLLERR)) &&
              getsockopt(c, SOL_SOCKET, SO_ERROR, &err, &sl) == 0 && err == ECONNRESET,
          "RST: poll meldet POLLHUP/POLLERR, SO_ERROR = ECONNRESET");
    errno = 0;
    check(getsockopt(c, SOL_SOCKET, 99, &err, &sl) == -1 && errno == ENOPROTOOPT, "unbekannte Option -> ENOPROTOOPT");
    close(c);
    close(u);
}

/* The DNS server thread: answers A queries on 127.0.0.1:5353 until told to
 * stop ("test.xernel" = 10.1.2.3 and 10.1.2.4, everything else NXDOMAIN). */
static volatile int dns_stop;
static int dns_answered;
static void *dns_server(void *arg) {
    int u = *(int *)arg;
    struct timeval quick = {0, 100000};
    setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &quick, sizeof quick);
    unsigned char q[512];
    while (!dns_stop) {
        struct sockaddr_in from;
        socklen_t fl = sizeof from;
        ssize_t n = recvfrom(u, q, sizeof q - 40, 0, (struct sockaddr *)&from, &fl);
        if (n < 17) continue;
        /* The question name, as text, lower case. */
        char name[256];
        size_t k = 0, i = 12;
        while (i < (size_t)n && q[i] && k < 200) {
            if (k) name[k++] = '.';
            for (int j = 1; j <= q[i]; j++) name[k++] = (char)tolower(q[i + j]);
            i += q[i] + 1u;
        }
        name[k] = 0;
        size_t end = i + 5; /* the zero, type, class */
        q[2] = 0x81;
        q[3] = 0x80;
        if (strcmp(name, "test.xernel") == 0) {
            q[7] = 2; /* two answers, the name as a pointer to the question */
            for (int a = 0; a < 2; a++) {
                unsigned char rr[16] = {0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 1, 2, (unsigned char)(3 + a)};
                memcpy(q + end, rr, 16);
                end += 16;
            }
        } else {
            q[3] = 0x83; /* NXDOMAIN */
        }
        sendto(u, q, end, 0, (struct sockaddr *)&from, fl);
        dns_answered++;
    }
    return 0;
}

static void test_dns(void) {
    int u = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in sa = loop_addr(5353);
    check(bind(u, (struct sockaddr *)&sa, sizeof sa) == 0, "DNS-Testserver auf 127.0.0.1:5353");
    mkdir("/etc", 0755);
    FILE *hf = fopen("/etc/hosts", "w");
    check(hf && fputs("# Testeintraege\n127.0.0.1 localhost\n10.9.8.7   meinserver mein-alias  # Kommentar\n", hf) >= 0 &&
              fclose(hf) == 0,
          "/etc/hosts geschrieben");
    pthread_t t;
    dns_stop = 0;
    pthread_create(&t, 0, dns_server, &u);
    xernel_slot_t child;
    char *env[] = {"LIBCTEST_ROLE=resolver", "XERNEL_NAMES=6", "XERNEL_DNS=127.0.0.1:5353", 0};
    long pid = xernel_spawn("libctest.elf", env, XERNEL_SPAWN_SUSPENDED, &child);
    int ok = pid > 0 && xernel_cap_grant(child, 6, 6) == 0 && xernel_resume(child) == 0;
    check(ok, "Resolver-Kind gestartet");
    long st = ok ? xernel_wait(child) : -1;
    if (ok) xernel_slot_free(child);
    dns_stop = 1;
    pthread_join(t, 0);
    close(u);
    check(st == 0, "getaddrinfo/gethostbyname ueber DNS (zwei A-Records, NXDOMAIN, localhost, numerisch)");
    if (st != 0) printf("   [libctest] Resolver-Kind: Exit %ld\n", st);
    /* Sockets and sessions of an ended process come back. */
    int all = 1;
    for (int i = 0; i < 16 && all; i++) {
        char *nenv[] = {"LIBCTEST_ROLE=netuser", "XERNEL_NAMES=6", 0};
        all = xernel_spawn("libctest.elf", nenv, XERNEL_SPAWN_SUSPENDED, &child) > 0 && xernel_cap_grant(child, 6, 6) == 0 &&
              xernel_resume(child) == 0;
        long code = all ? xernel_wait(child) : -1;
        if (all) xernel_slot_free(child);
        if (code != 0) {
            printf("   [libctest] netuser %d: Exit %ld\n", i, code);
            all = 0;
        }
    }
    check(all, "16 Kinder nacheinander: Port 7100 und Sitzung kommen beim Ende zurueck");

    /* Ends without exit(): the server learns it from the child's token. */
    for (int kind = 0; kind < 2; kind++) {
        char *cenv[] = {kind ? "LIBCTEST_ROLE=netsleep" : "LIBCTEST_ROLE=netcrash", "XERNEL_NAMES=6", 0};
        int started = xernel_spawn("libctest.elf", cenv, XERNEL_SPAWN_SUSPENDED, &child) > 0 &&
                      xernel_cap_grant(child, 6, 6) == 0 && xernel_resume(child) == 0;
        struct sockaddr_in p7200 = loop_addr(7200);
        int probe = socket(AF_INET, SOCK_DGRAM, 0);
        /* Wait until the child holds the port (bind fails), at most 5 s. */
        int held = 0;
        for (int i = 0; started && i < 500 && !held; i++) {
            errno = 0;
            if (bind(probe, (struct sockaddr *)&p7200, sizeof p7200) == 0) {
                close(probe); /* the child is not there yet: give it back */
                probe = socket(AF_INET, SOCK_DGRAM, 0);
                struct timespec d = {0, 10000000};
                nanosleep(&d, 0);
            } else {
                held = errno == EADDRINUSE;
            }
        }
        if (kind) {
            xernel_kill(child, 9);
        } else if (held) {
            int s = socket(AF_INET, SOCK_DGRAM, 0);
            sendto(s, "crash", 5, 0, (struct sockaddr *)&p7200, sizeof p7200);
            close(s);
        }
        long code = started ? xernel_wait(child) : -1;
        if (started) xernel_slot_free(child);
        /* Then the port must come back within 2 s (the server looks every
         * 100 ms). */
        struct timespec t0, t1;
        clock_gettime(CLOCK_MONOTONIC, &t0);
        int back = 0;
        for (int i = 0; held && i < 200 && !back; i++) {
            back = bind(probe, (struct sockaddr *)&p7200, sizeof p7200) == 0;
            if (!back) {
                struct timespec d = {0, 10000000};
                nanosleep(&d, 0);
            }
        }
        clock_gettime(CLOCK_MONOTONIC, &t1);
        close(probe);
        long ms = (long)((t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000);
        check(held && code == (kind ? 9 : 256) && back,
              kind ? "Kind per KILL getoetet: der Server gibt Port 7200 selbst frei"
                   : "Kind stuerzt ab: der Server gibt Port 7200 selbst frei");
        printf("   [libctest] %s ohne exit: Port nach %ld ms wieder frei\n", kind ? "KILL" : "Absturz", ms);
    }
    printf("   [libctest] Netz-Server: UDP, eigener TCP-Server (listen/accept), DNS (%d Anfragen beantwortet)\n", dns_answered);
}

/* Sockets through the network server (since 0.42). SLIRP runs `cat` as a
 * TCP echo server at 10.0.2.100:9 (xtask guestfwd). */
static void test_network(void) {
    struct in_addr a;
    check(inet_pton(AF_INET, "10.0.2.100", &a) == 1 && a.s_addr == htonl(0x0a000264), "inet_pton");
    check(inet_pton(AF_INET, "10.0.2.300", &a) == 0 && inet_addr("1.2.3") == INADDR_NONE, "inet_pton/inet_addr lehnen Unsinn ab");
    errno = 0;
    check(socket(10, SOCK_STREAM, 0) == -1 && errno == EAFNOSUPPORT, "socket(AF_INET6) -> EAFNOSUPPORT");

    int fd = socket(AF_INET, SOCK_STREAM, 0);
    check(fd >= 3, "socket(AF_INET, SOCK_STREAM)");
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof sa);
    sa.sin_family = AF_INET;
    sa.sin_port = htons(9);
    sa.sin_addr.s_addr = inet_addr("10.0.2.100");
    check(connect(fd, (struct sockaddr *)&sa, sizeof sa) == 0, "connect 10.0.2.100:9 (TCP-Handshake)");

    const char *hello = "HALLO NETZ\n";
    unsigned char back[64];
    check(send(fd, hello, 11, 0) == 11, "send");
    check(recv_all(fd, back, 11) == 11 && memcmp(back, hello, 11) == 0, "recv: Echo stimmt");

    /* Many segments: windowing, retransmission timer, reassembly. */
    enum { BIG = 20000 };
    static unsigned char out[BIG], in[BIG];
    for (int i = 0; i < BIG; i++) out[i] = (unsigned char)(i * 7 + 3);
    /* Generous: the server loses every 7th data segment on purpose, and the
     * peer resends with its own back-off. */
    struct timeval tv = { 30, 0 };
    check(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv) == 0, "setsockopt SO_RCVTIMEO");
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    check(send(fd, out, BIG, 0) == BIG, "send 20000 Bytes");
    size_t got = recv_all(fd, in, BIG);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long echo_ms = (long)((t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000);
    check(got == BIG && memcmp(in, out, BIG) == 0, "20000 Bytes Echo zurueck, unveraendert");
    /* The server sleeps on the card's interrupt (since 0.54): after 20000
     * bytes over the wire it must have taken some. */
    long long irqs = (long long)xernel_net_interrupts();
    check(irqs > 0, "Netzkarte meldet Empfang per Interrupt");

    /* read/write work on a socket descriptor too. */
    char c = 0;
    check(write(fd, "x", 1) == 1 && read(fd, &c, 1) == 1 && c == 'x', "write/read auf Socket-fd");

    struct timeval quick = { 0, 200000 };
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &quick, sizeof quick);
    errno = 0;
    check(recv(fd, back, sizeof back, 0) == -1 && errno == EAGAIN, "recv ohne Daten -> EAGAIN nach SO_RCVTIMEO");
    errno = 0;
    check(lseek(fd, 0, SEEK_SET) == -1 && errno == ESPIPE, "lseek auf Socket -> ESPIPE");
    check(close(fd) == 0, "close(Socket)");
    errno = 0;
    check(send(fd, "x", 1, 0) == -1 && errno == EBADF, "send nach close -> EBADF");

    /* Two connections at once: each gets its own echo. */
    int s1 = socket(AF_INET, SOCK_STREAM, 0), s2 = socket(AF_INET, SOCK_STREAM, 0);
    sa.sin_port = htons(9);
    check(connect(s1, (struct sockaddr *)&sa, sizeof sa) == 0 && connect(s2, (struct sockaddr *)&sa, sizeof sa) == 0,
          "zwei Verbindungen gleichzeitig");
    check(send(s1, "eins\n", 5, 0) == 5 && send(s2, "zwei\n", 5, 0) == 5, "auf beiden senden");
    check(recv_all(s2, back, 5) == 5 && memcmp(back, "zwei\n", 5) == 0, "Echo auf Verbindung 2");
    check(recv_all(s1, back, 5) == 5 && memcmp(back, "eins\n", 5) == 0, "Echo auf Verbindung 1");
    close(s1);
    close(s2);

    /* Nobody listens on the gateway's port 1: refused, not hung. */
    int r = socket(AF_INET, SOCK_STREAM, 0);
    sa.sin_port = htons(1);
    sa.sin_addr.s_addr = inet_addr("10.0.2.2");
    errno = 0;
    int rc = connect(r, (struct sockaddr *)&sa, sizeof sa);
    check(rc == -1 && (errno == ECONNREFUSED || errno == ETIMEDOUT), "connect ohne Gegenstelle -> Fehler statt Haengen");
    printf("   [libctest] Netz: Echo ueber TCP (11 + 20000 Bytes hin und zurueck in %ld ms, %lld Interrupts der Netzkarte), zwei Verbindungen, connect ohne Gegenstelle -> %s\n",
           echo_ms, irqs, strerror(errno));
    close(r);
}

int main(int argc, char **argv, char **envp) {
    const char *role = getenv("LIBCTEST_ROLE");
    if (role) return child_role(role, argc, argv);
    printf("   [libctest] C-Programm laeuft auf Xernel (pid %d)\n", getpid());
    atexit(first_registered);
    atexit(second_registered);

    test_printf();
    test_string();
    test_strtol();
    test_malloc();
    test_env_and_io(argc, argv, envp);
    test_time_and_sysinfo();
    test_files();
    test_persistence();
    test_native_api();
    test_threads();
    test_poll();
    test_smp();
    test_backpressure();
    test_call_lifetime();
    test_network();
    test_udp();
    test_tcp_server();
    test_tcp_many_short();
    test_socket_poll();
    test_dns();

    printf("   [libctest] %d/%d Pruefungen bestanden\n", checks - failures, checks);
    return failures;
}
