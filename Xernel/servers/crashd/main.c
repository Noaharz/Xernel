/* crashd — the crash-report service. Written in plain C on xlibc.
 *
 * Published as "crashd" at the name service. A program introduces itself
 * (XERNEL_CRASHD_OP_HELLO with "name\0version\0") and gets back its own
 * badged cap, which it hands to xernel_fault_watch_self(). The kernel stamps
 * that badge on the fault report, so crashd knows unforgeably whose crash it
 * is, asks the kernel for the details (xernel_fault_info) and writes
 * /var/crash/<name>-<pid>.txt through the ordinary file API. */

#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <xernel/crashd.h>
#include <xernel/fault.h>
#include <xernel/ipc.h>

#define MAX_CLIENTS 32
#define NAME_LEN 48

struct client {
    char name[NAME_LEN];
    char version[NAME_LEN];
};

static struct client clients[MAX_CLIENTS]; /* index = badge - 1 */
static unsigned next_badge = 1;

static const char *kind_name(uint64_t k) {
    switch (k) {
    case XERNEL_FAULT_PAGE: return "page_fault";
    case XERNEL_FAULT_PROTECTION: return "protection";
    case XERNEL_FAULT_INVALID_OPCODE: return "invalid_opcode";
    case XERNEL_FAULT_ARITHMETIC: return "arithmetic";
    default: return "other";
    }
}

static void copy_field(char *dst, const uint8_t *src, size_t avail) {
    size_t n = strnlen((const char *)src, avail);
    if (n >= NAME_LEN) n = NAME_LEN - 1;
    memcpy(dst, src, n);
    dst[n] = 0;
    /* Names end up in a file name: keep it to a safe alphabet. */
    for (size_t i = 0; i < n; i++) {
        char c = dst[i];
        int ok = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
                 c == '.' || c == '_' || c == '-';
        if (!ok) dst[i] = '_';
    }
}

static void hello(xernel_slot_t ep, struct xernel_msg *m, xernel_slot_t reply) {
    struct xernel_msg r = {0};
    xernel_slot_t badged;
    if (next_badge > MAX_CLIENTS || xernel_cap_mint(ep, next_badge, &badged) != 0) {
        r.word = (uint64_t)-ENOSPC;
        xernel_reply(reply, &r, XERNEL_NO_CAP);
        return;
    }
    struct client *c = &clients[next_badge - 1];
    size_t len = m->len < XERNEL_MSG_DATA ? m->len : XERNEL_MSG_DATA;
    copy_field(c->name, m->data, len);
    size_t first = strnlen((const char *)m->data, len) + 1;
    if (first < len) copy_field(c->version, m->data + first, len - first);
    else strcpy(c->version, "?");
    next_badge++;
    xernel_reply(reply, &r, badged); /* the client gets a copy */
    xernel_slot_free(badged);
}

static void report(struct xernel_msg *m, xernel_slot_t proc) {
    uint64_t kind = 0, pid = 0;
    xernel_fault_parse(m->word, &kind, &pid);
    struct xernel_fault f = {0};
    int have = proc != XERNEL_NO_CAP && xernel_fault_info(proc, &f) == 0;
    const struct client *c = (m->badge >= 1 && m->badge <= MAX_CLIENTS && clients[m->badge - 1].name[0])
                                 ? &clients[m->badge - 1]
                                 : 0;
    const char *name = c ? c->name : "unbekannt";
    char path[96];
    snprintf(path, sizeof path, "%s/%s-%lu.txt", XERNEL_CRASH_DIR, name, (unsigned long)pid);
    FILE *out = fopen(path, "w");
    if (out) {
        fprintf(out, "app: %s\nversion: %s\npid: %lu\nkind: %s\n", name, c ? c->version : "?",
                (unsigned long)pid, kind_name(kind));
        if (have)
            fprintf(out, "addr: %#lx\nip: %#lx\ncode: %#lx\nvector: %lu\n", (unsigned long)f.addr,
                    (unsigned long)f.ip, (unsigned long)f.code, (unsigned long)f.vector);
        fclose(out);
        printf("[crashd] Bericht geschrieben: %s\n", path);
    } else {
        printf("[crashd] konnte %s nicht schreiben (errno %d)\n", path, errno);
    }
    if (proc != XERNEL_NO_CAP) xernel_slot_free(proc);
}

int main(void) {
    xernel_slot_t ep;
    if (xernel_endpoint_new(&ep) != 0 || xernel_name_register("crashd", ep) != 0) {
        printf("[crashd] Start fehlgeschlagen (errno %d)\n", errno);
        return 1;
    }
    mkdir("/var", 0755);
    mkdir(XERNEL_CRASH_DIR, 0755);
    printf("[crashd] bereit: Berichte nach %s\n", XERNEL_CRASH_DIR);
    for (;;) {
        struct xernel_msg m;
        xernel_slot_t cap, reply;
        if (xernel_recv(ep, &m, &cap, &reply) != 0) continue;
        if (xernel_fault_parse(m.word, 0, 0)) {
            report(&m, cap);
            cap = XERNEL_NO_CAP;
        } else if (m.word == XERNEL_CRASHD_OP_HELLO && reply != XERNEL_NO_CAP) {
            hello(ep, &m, reply);
            reply = XERNEL_NO_CAP;
        } else if (reply != XERNEL_NO_CAP) {
            struct xernel_msg r = {.word = (uint64_t)-ENOSYS};
            xernel_reply(reply, &r, XERNEL_NO_CAP);
            reply = XERNEL_NO_CAP;
        }
        if (cap != XERNEL_NO_CAP) xernel_slot_free(cap);
        if (reply != XERNEL_NO_CAP) xernel_slot_free(reply);
    }
}
