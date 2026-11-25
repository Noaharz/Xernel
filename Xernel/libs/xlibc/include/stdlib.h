/* xlibc — stdlib.h */
#ifndef _XLIBC_STDLIB_H
#define _XLIBC_STDLIB_H

#include <stddef.h>

#define EXIT_SUCCESS 0
#define EXIT_FAILURE 1

void *malloc(size_t n);
void *calloc(size_t count, size_t size);
void *realloc(void *p, size_t n);
void  free(void *p);

_Noreturn void exit(int status);
_Noreturn void _Exit(int status);
_Noreturn void abort(void);
int   atexit(void (*fn)(void));

char *getenv(const char *name);

int                atoi(const char *s);
long               atol(const char *s);
long               strtol(const char *s, char **end, int base);
long long          strtoll(const char *s, char **end, int base);
unsigned long      strtoul(const char *s, char **end, int base);
unsigned long long strtoull(const char *s, char **end, int base);

int       abs(int x);
long      labs(long x);
long long llabs(long long x);

void  qsort(void *base, size_t n, size_t size, int (*cmp)(const void *, const void *));
void *bsearch(const void *key, const void *base, size_t n, size_t size,
              int (*cmp)(const void *, const void *));

#endif
