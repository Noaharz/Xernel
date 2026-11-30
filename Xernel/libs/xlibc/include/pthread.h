/* xlibc — pthread.h on Xernel threads and the futex.
 *
 * Limits: 16 live threads per process; 32 keys; pthread_exit in the main
 * thread ends the process; stacks of detached threads are not reused;
 * pthread_cond_timedwait reads abstime on CLOCK_MONOTONIC (no wall clock). */
#ifndef _XLIBC_PTHREAD_H
#define _XLIBC_PTHREAD_H

#include <stddef.h>
#include <stdint.h>
#include <time.h>

typedef uint64_t pthread_t;
typedef struct { int __detached; size_t __stacksize; unsigned char __pad[40]; } pthread_attr_t;
typedef struct { unsigned __state; int __kind; unsigned __owner; unsigned __count; unsigned char __pad[24]; } pthread_mutex_t;
typedef struct { int __kind; } pthread_mutexattr_t;
typedef struct { unsigned __seq; unsigned char __pad[44]; } pthread_cond_t;
typedef struct { int __unused; } pthread_condattr_t;
typedef int pthread_once_t;
typedef unsigned pthread_key_t;

#define PTHREAD_MUTEX_INITIALIZER {0}
#define PTHREAD_COND_INITIALIZER  {0}
#define PTHREAD_ONCE_INIT 0
#define PTHREAD_CREATE_JOINABLE 0
#define PTHREAD_CREATE_DETACHED 1
#define PTHREAD_MUTEX_NORMAL     0
#define PTHREAD_MUTEX_RECURSIVE  1
#define PTHREAD_MUTEX_ERRORCHECK 2
#define PTHREAD_MUTEX_DEFAULT    PTHREAD_MUTEX_NORMAL

int pthread_attr_init(pthread_attr_t *a);
int pthread_attr_destroy(pthread_attr_t *a);
int pthread_attr_setdetachstate(pthread_attr_t *a, int detach);
int pthread_attr_setstacksize(pthread_attr_t *a, size_t size);

int  pthread_create(pthread_t *t, const pthread_attr_t *a, void *(*start)(void *), void *arg);
int  pthread_join(pthread_t t, void **ret);
int  pthread_detach(pthread_t t);
pthread_t pthread_self(void);
int  pthread_equal(pthread_t a, pthread_t b);
_Noreturn void pthread_exit(void *ret);

int pthread_mutexattr_init(pthread_mutexattr_t *a);
int pthread_mutexattr_destroy(pthread_mutexattr_t *a);
int pthread_mutexattr_settype(pthread_mutexattr_t *a, int kind);
int pthread_mutex_init(pthread_mutex_t *m, const pthread_mutexattr_t *a);
int pthread_mutex_destroy(pthread_mutex_t *m);
int pthread_mutex_lock(pthread_mutex_t *m);
int pthread_mutex_trylock(pthread_mutex_t *m);
int pthread_mutex_unlock(pthread_mutex_t *m);

int pthread_cond_init(pthread_cond_t *c, const pthread_condattr_t *a);
int pthread_cond_destroy(pthread_cond_t *c);
int pthread_cond_wait(pthread_cond_t *c, pthread_mutex_t *m);
int pthread_cond_timedwait(pthread_cond_t *c, pthread_mutex_t *m, const struct timespec *abstime);
int pthread_cond_signal(pthread_cond_t *c);
int pthread_cond_broadcast(pthread_cond_t *c);

int pthread_once(pthread_once_t *o, void (*f)(void));

int   pthread_key_create(pthread_key_t *k, void (*destructor)(void *));
int   pthread_key_delete(pthread_key_t k);
void *pthread_getspecific(pthread_key_t k);
int   pthread_setspecific(pthread_key_t k, const void *v);

#endif
