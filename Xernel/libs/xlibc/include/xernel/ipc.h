/* xlibc — <xernel/ipc.h>: capabilities, IPC and the name service for C.
 *
 * A capability is named by a slot (xernel_slot_t). Functions that receive a
 * cap pick a free slot themselves and report it (XERNEL_NO_CAP if none came).
 * Return: 0 / value on success, -1 + errno on error. A kernel refusal gives
 * no reason; it is reported as EPERM (almost always a missing capability). */
#ifndef _XLIBC_XERNEL_IPC_H
#define _XLIBC_XERNEL_IPC_H

#include <stdint.h>

typedef uint64_t xernel_slot_t;
#define XERNEL_NO_CAP ((xernel_slot_t)-1)
#define XERNEL_MSG_DATA 104
#define XERNEL_FOREVER ((uint64_t)-1)   /* timeout_ns: no limit */

/* One message: a word plus up to 104 payload bytes. `badge` is filled in on
 * receive: the badge of the cap the sender used (0 = unbadged). */
struct xernel_msg {
    uint64_t word;
    uint64_t badge;
    uint64_t len;
    uint8_t  data[XERNEL_MSG_DATA];
};

xernel_slot_t xernel_slot_alloc(void);           /* XERNEL_NO_CAP + EMFILE if full */
void          xernel_slot_free(xernel_slot_t s);  /* drops the cap, frees the slot */

int xernel_endpoint_new(xernel_slot_t *out);      /* needs Untyped budget */
/* An endpoint queues at most XERNEL_QUEUE_MAX sends (0.46); when full,
 * xernel_send waits for a receiver to take one (or fails if it dies). */
#define XERNEL_QUEUE_MAX 64
int xernel_send(xernel_slot_t ep, uint64_t word, xernel_slot_t cap);
/* The same, waiting at most timeout_ns for room (0: just try):
 * -1 + ETIMEDOUT = still full, nothing sent. */
int xernel_send_timeout(xernel_slot_t ep, uint64_t word, xernel_slot_t cap, uint64_t timeout_ns);
/* Calls fail with EPIPE when nobody will answer: the endpoint is dead (the
 * process that created it ended) or the receiver died holding the call. */
int xernel_call(xernel_slot_t ep, struct xernel_msg *m, xernel_slot_t cap,
                xernel_slot_t *recv_cap);
/* With a time limit in ns: ETIMEDOUT (a request nobody had taken yet is
 * withdrawn; one already taken may still be acted on). */
int xernel_call_timeout(xernel_slot_t ep, struct xernel_msg *m, xernel_slot_t cap,
                        xernel_slot_t *recv_cap, uint64_t timeout_ns);
/* An endpoint lives as long as the process that created it:
 * 1 alive, 0 dead, -1 (EPERM) no endpoint. */
int xernel_endpoint_alive(xernel_slot_t ep);
/* A sign of life of this process (since 0.50): send it to a server, which
 * asks xernel_token_alive() to notice our end — exit, crash or kill. Free:
 * needs no budget. 1 alive, 0 ended, -1 (EPERM) no token. */
int xernel_token_new(xernel_slot_t *out);
int xernel_token_alive(xernel_slot_t slot);
int xernel_recv(xernel_slot_t ep, struct xernel_msg *m, xernel_slot_t *cap,
                xernel_slot_t *reply);
/* Like xernel_recv with a time limit in ns (XERNEL_FOREVER: none; 0: just
 * look). Timeout: -1 + ETIMEDOUT, nothing taken, *cap and *reply = NO_CAP. */
int xernel_recv_timeout(xernel_slot_t ep, struct xernel_msg *m, xernel_slot_t *cap,
                        xernel_slot_t *reply, uint64_t timeout_ns);
int xernel_reply(xernel_slot_t reply, const struct xernel_msg *m, xernel_slot_t cap);
/* Copy the unbadged endpoint cap `ep` with a fixed badge (!= 0) into *out. */
int xernel_cap_mint(xernel_slot_t ep, uint64_t badge, xernel_slot_t *out);

/* Notifications: a word of readiness bits. Signals accumulate (OR), a wait
 * takes them all. Bind endpoints to one notification (one bit each) and a
 * single xernel_notify_wait covers all of them — poll. Messages that are already
 * queued when binding signal at once. */
int xernel_notification_new(xernel_slot_t *out);  /* needs Untyped budget */
int xernel_notify_signal(xernel_slot_t n, uint64_t bits);
int xernel_notify_wait(xernel_slot_t n, uint64_t timeout_ns, uint64_t *bits); /* ETIMEDOUT */
int xernel_bind(xernel_slot_t ep, xernel_slot_t n, uint64_t bits); /* n = NO_CAP: unbind */

/* The name service (found via XERNEL_NAMES; ENOSYS without it).
 * Errors: ENOENT (no such name), EEXIST (taken), EPERM (not yours), EINVAL. */
int xernel_name_register(const char *name, xernel_slot_t cap);
int xernel_name_lookup(const char *name, xernel_slot_t *out);
/* Since 0.57: like xernel_name_lookup, but sleep until the name is
 * published, at most timeout_ms. -1 + ETIMEDOUT if it never came. */
int xernel_name_await(const char *name, uint64_t timeout_ms, xernel_slot_t *out);
int xernel_name_unregister(const char *name);

#endif
