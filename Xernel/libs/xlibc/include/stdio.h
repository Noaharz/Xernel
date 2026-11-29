/* xlibc — stdio.h
 *
 * Unbuffered streams: stdin/stdout/stderr on the console, fopen on files.
 * printf has no floating-point conversions (Xernel user code is soft-float). */
#ifndef _XLIBC_STDIO_H
#define _XLIBC_STDIO_H

#include <stddef.h>
#include <stdarg.h>

#define EOF (-1)

typedef struct FILE FILE;

extern FILE *const stdin;
extern FILE *const stdout;
extern FILE *const stderr;

int printf(const char *restrict fmt, ...) __attribute__((format(printf, 1, 2)));
int fprintf(FILE *restrict f, const char *restrict fmt, ...) __attribute__((format(printf, 2, 3)));
int snprintf(char *restrict dst, size_t cap, const char *restrict fmt, ...) __attribute__((format(printf, 3, 4)));
int sprintf(char *restrict dst, const char *restrict fmt, ...) __attribute__((format(printf, 2, 3)));
int vprintf(const char *restrict fmt, va_list ap);
int vfprintf(FILE *restrict f, const char *restrict fmt, va_list ap);
int vsnprintf(char *restrict dst, size_t cap, const char *restrict fmt, va_list ap);
int vsprintf(char *restrict dst, const char *restrict fmt, va_list ap);

int    fputc(int c, FILE *f);
int    putc(int c, FILE *f);
int    putchar(int c);
int    fputs(const char *restrict s, FILE *restrict f);
int    puts(const char *s);
size_t fwrite(const void *restrict p, size_t size, size_t n, FILE *restrict f);
int    fflush(FILE *f);

int   fgetc(FILE *f);
int   getc(FILE *f);
int   getchar(void);
char *fgets(char *restrict s, int n, FILE *restrict f);

void  perror(const char *msg);

#ifndef SEEK_SET
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#endif

FILE  *fopen(const char *restrict path, const char *restrict mode);
int    fclose(FILE *f);
size_t fread(void *restrict p, size_t size, size_t n, FILE *restrict f);
int    fseek(FILE *f, long off, int whence);
long   ftell(FILE *f);
void   rewind(FILE *f);
int    feof(FILE *f);
int    ferror(FILE *f);
void   clearerr(FILE *f);
int    fileno(FILE *f);
int    remove(const char *path);

#endif
