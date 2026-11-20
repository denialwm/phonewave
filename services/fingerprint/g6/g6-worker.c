/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* g6-worker: the Pixel 6's Goodix G6 optical sensor, through its signed
 * trusted app (g6.app, loaded by trusty-apploader) in Trusty, as the stock
 * HAL (libgf_hal) drives it: the app's session over Trusty IPC with a shared
 * dma-buf, power, reset and interrupt through /dev/tee_fp, the factory
 * calibration from the mfg_data partition, read-only.
 *
 * g6-worker probe|open|list|enroll|verify FIRMWARE, or delete FIRMWARE ID,
 * started by the fingerprint helper, which it answers in its UFW1/UFF1
 * records on stdout and whose commands it reads on stdin. Templates stay in
 * Trusty's storage. An enrollment's authorization token comes from Denial's
 * enrollment broker (or the helper's "hat"), never a PIN. Only metadata
 * leaves this process; diagnostics go to stderr. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/dma-heap.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t worker_stopping;

#define GOODIX_NATIVE_GROUP 941003u
#include "../goodix/goodix-authorization.h"
#include "g6-packets.h"

#define TIPC_IOC_CONNECT _IOW('r', 0x80, char *)
struct tipc_iov { uint64_t base, len; };
struct trusty_shm { int32_t fd; uint32_t transfer; };
struct tipc_send_msg_req { uint64_t iov, shm, iov_cnt, shm_cnt; };
#define TIPC_IOC_SEND_MSG _IOW('r', 0x81, struct tipc_send_msg_req)

#define G6_PORT "com.goodix.fingerprint.test"
#define G6_CALIBRATION "/dev/disk/by-partlabel/mfg_data"
#define G6_MAX_PRINTS 5u

struct g6 {
    int fp, tipc, heap_fd;
    uint8_t *m;
    bool powered, session, authenticating;
    uint32_t ids[G6_MAX_IDS], count;
    FILE *records;
};

static int64_t milliseconds(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void stop_worker(int sig) { (void)sig; worker_stopping = 1; }

/* The helper's commands, one line each. */
static int worker_control(char *line, size_t size, int timeout_ms)
{
    size_t used = 0;
    int64_t end = milliseconds() + timeout_ms;
    while (!worker_stopping && used + 1 < size) {
        int64_t left = end - milliseconds();
        if (left <= 0) return -ETIMEDOUT;
        struct pollfd p = {.fd = STDIN_FILENO, .events = POLLIN};
        int ready = poll(&p, 1, left > 1000 ? 1000 : (int)left);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || p.revents & (POLLERR | POLLNVAL)) return -EIO;
        if (!ready) continue;
        char c;
        ssize_t n = read(STDIN_FILENO, &c, 1);
        if (n < 0 && errno == EINTR) continue;
        if (n != 1) return -ECANCELED;
        if (c == '\n') { line[used] = 0; return 0; }
        if (c < ' ' || c > '~') return -EPROTO;
        line[used++] = c;
    }
    return worker_stopping ? -ECANCELED : -EMSGSIZE;
}

static int expect(const char *command, int timeout_ms)
{
    char line[16];
    int ret = worker_control(line, sizeof(line), timeout_ms);
    return ret ? ret : strcmp(line, command) ? -ECANCELED : 0;
}

static int record(struct g6 *g, const char *line)
{
    return fprintf(g->records, "%s\n", line) < 0 || fflush(g->records) ? -EPIPE : 0;
}

/* One message: words as their own iovecs, as the stock TrustyApp sends. */
static int tipc_send(struct g6 *g, uint32_t kind, uint32_t value, bool share)
{
    uint32_t words[2] = {kind, value};
    struct tipc_iov iov[2] = {{(uintptr_t)&words[0], 4}, {(uintptr_t)&words[1], 4}};
    struct trusty_shm shm = {.fd = g->heap_fd, .transfer = 0};
    struct tipc_send_msg_req req = {.iov = (uintptr_t)iov, .shm = share ? (uintptr_t)&shm : 0,
                                    .iov_cnt = 2, .shm_cnt = share};
    return ioctl(g->tipc, TIPC_IOC_SEND_MSG, &req) < 0 ? -errno : 0;
}

static int tipc_reply(struct g6 *g, void *data, size_t size)
{
    for (;;) {
        struct pollfd p = {.fd = g->tipc, .events = POLLIN};
        int ready = poll(&p, 1, 30000);
        if (ready < 0 && errno == EINTR) continue;
        if (ready <= 0) return ready ? -errno : -ETIMEDOUT;
        ssize_t n = read(g->tipc, data, size);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return -errno;
        return (size_t)n == size ? 0 : -EPROTO;
    }
}

/* A packet through the shared buffer; its result word, or -errno. */
static int call(struct g6 *g, void *packet, size_t size)
{
    uint32_t reply[2];
    if (size > G6_SHARED) return -EMSGSIZE;
    memcpy(g->m, packet, size);
    int ret = tipc_send(g, 4, (uint32_t)size, false);
    if (!ret) ret = tipc_reply(g, reply, sizeof(reply));
    if (ret) return ret;
    memcpy(packet, g->m, size);
    explicit_bzero(g->m, size);
    return (int)g6_result(packet);
}

/* A simple command: its size, zero fields but the given words. */
static int simple(struct g6 *g, uint32_t target, uint32_t cmd, size_t size,
                  size_t offset, uint32_t value)
{
    uint8_t p[G6_SIMPLE_MAX] = {0};
    if (size > sizeof(p)) return -EMSGSIZE;
    g6_header(p, target, cmd);
    if (offset) g6_put32(p + offset, value);
    int ret = call(g, p, size);
    explicit_bzero(p, size);
    return ret;
}

/* The sensor commands of the stock HAL's init retry a 1112 after a reset. */
static int sensor(struct g6 *g, uint32_t cmd, size_t size)
{
    int ret = 0;
    for (unsigned attempt = 0; attempt < 4; attempt++) {
        ret = simple(g, 1002, cmd, size, 0, 0);
        if (ret != G6_RESET_NEEDED) break;
        if (ioctl(g->fp, TEE_FP_IOC_RESET) < 0) return -errno;
    }
    return ret;
}

/* DataSynchronizer::injectMtCali: the factory calibration, read only. */
static int inject_calibration(struct g6 *g)
{
    int fd = open(G6_CALIBRATION, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -errno;
    uint8_t header[G6_CALI_HEADER];
    int ret = pread(fd, header, sizeof(header), 0) == (ssize_t)sizeof(header) ? 0 : -EIO;
    uint32_t size = 0;
    if (!ret) ret = g6_calibration_size(header, &size);
    uint8_t *payload = NULL;
    size_t total = 0;
    if (!ret) {
        total = (size_t)size + G6_CALI_DATA;
        payload = calloc(1, total);
        if (!payload) ret = -ENOMEM;
    }
    if (!ret && pread(fd, payload + G6_CALI_DATA, size, sizeof(header)) != (ssize_t)size) ret = -EIO;
    close(fd);
    if (!ret) g6_calibration_payload(payload, header);
    for (size_t offset = 0; !ret;) {
        size_t chunk = total - offset > G6_INJECT_CHUNK ? G6_INJECT_CHUNK : total - offset;
        g6_inject_packet(g->m, G6_INJECT_KIND_CALIBRATION, offset == 0, payload + offset,
                         chunk, total, total - offset - chunk);
        uint32_t reply[2];
        ret = tipc_send(g, 4, G6_INJECT_PACKET, false);
        if (!ret) ret = tipc_reply(g, reply, sizeof(reply));
        if (!ret) ret = (int)g6_result(g->m);
        explicit_bzero(g->m, G6_INJECT_PACKET);
        offset += chunk;
        if (offset == total) break;
    }
    if (payload) { explicit_bzero(payload, total); free(payload); }
    return ret;
}

/* Power, the app's session and its shared buffer, then the stock HAL's
 * init: sensor, algorithm, calibration, data path. */
static int g6_open(struct g6 *g)
{
    g->fp = open("/dev/tee_fp", O_RDWR | O_CLOEXEC);
    if (g->fp < 0) return -errno;
    if (ioctl(g->fp, TEE_FP_IOC_ENABLE_POWER) < 0) return -errno;
    g->powered = true;

    int heap = open("/dev/dma_heap/system", O_RDWR | O_CLOEXEC);
    if (heap < 0) return -errno;
    struct dma_heap_allocation_data alloc = {.len = G6_SHARED, .fd_flags = O_RDWR | O_CLOEXEC};
    int ret = ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &alloc) < 0 ? -errno : 0;
    close(heap);
    if (ret) return ret;
    g->heap_fd = (int)alloc.fd;
    g->m = mmap(NULL, G6_SHARED, PROT_READ | PROT_WRITE, MAP_SHARED, g->heap_fd, 0);
    if (g->m == MAP_FAILED) { g->m = NULL; return -errno; }

    g->tipc = open("/dev/trusty-ipc-dev0", O_RDWR | O_CLOEXEC);
    if (g->tipc < 0) return -errno;
    if (ioctl(g->tipc, TIPC_IOC_CONNECT, G6_PORT) < 0) return -errno;
    uint32_t setup;
    ret = tipc_send(g, 2, G6_SHARED, true);
    if (!ret) ret = tipc_reply(g, &setup, sizeof(setup));
    if (ret) return ret;
    /* CaEntry::trustyInit: the raw "ta_start". */
    uint32_t reply[2];
    memcpy(g->m, "ta_start", 8);
    ret = tipc_send(g, 4, 8, false);
    if (!ret) ret = tipc_reply(g, reply, sizeof(reply));
    if (ret) return ret;
    g->session = true;

    int64_t start = milliseconds();
    ret = sensor(g, 9, 36);                         /* wake up */
    if (!ret) ret = sensor(g, 0, 32);               /* init */
    if (!ret) ret = sensor(g, 1, 48);               /* detect */
    if (!ret) ret = sensor(g, 2, 584);              /* CustomizedSensor init */
    if (!ret) ret = simple(g, 1001, 0, 48, 0, 0);   /* DelmarAlgo init */
    if (!ret) ret = inject_calibration(g);
    if (!ret) ret = simple(g, 1000, 13, 32, 0, 0);
    if (!ret) {
        uint8_t path[292] = {0};
        g6_header(path, 1000, 0);
        memcpy(path + 0x24, G6_DATA_PATH, sizeof(G6_DATA_PATH) - 1);
        ret = call(g, path, sizeof(path));
    }
    fprintf(stderr, "G6 session ready in %lld ms: %d\n", (long long)(milliseconds() - start), ret);
    return ret > 0 ? -EIO : ret;
}

/* The prints: 1000/7. */
static int g6_list(struct g6 *g)
{
    uint8_t p[G6_LIST_SIZE] = {0};
    g6_header(p, 1000, 7);
    int ret = call(g, p, sizeof(p));
    if (!ret) ret = g6_list_ids(p, g->ids, &g->count);
    return ret > 0 ? -EIO : ret;
}

static bool known(const struct g6 *g, uint32_t id)
{
    for (uint32_t i = 0; i < g->count; i++) if (g->ids[i] == id) return true;
    return false;
}

static void g6_close(struct g6 *g)
{
    if (g->session) {
        if (g->authenticating) simple(g, 1000, 8, 32, 0, 0); /* ends the authentication */
        simple(g, 1002, 8, 32, 0, 0);               /* the sensor sleeps */
    }
    if (g->tipc >= 0) close(g->tipc);
    if (g->m) { explicit_bzero(g->m, G6_SHARED); munmap(g->m, G6_SHARED); }
    if (g->heap_fd >= 0) close(g->heap_fd);
    if (g->fp >= 0) {
        if (g->powered) ioctl(g->fp, TEE_FP_IOC_DISABLE_POWER);
        close(g->fp);
    }
}

/* The token for the app's challenge: Denial's broker, else the helper. */
static int authorization(uint64_t challenge, uint8_t token[69], FILE *records)
{
    if (authorization_available()) return worker_authorize(NULL, challenge, token);
    if (fprintf(records, "UFW1 challenge %llu\n", (unsigned long long)challenge) < 0 || fflush(records))
        return -EPIPE;
    char line[16];
    int ret = worker_control(line, sizeof(line), 30000);
    if (ret) return ret;
    if (strcmp(line, "hat")) return -ENOKEY;
    size_t used = 0;
    while (used < 69) {
        ssize_t n = read(STDIN_FILENO, token + used, 69 - used);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -ENOKEY;
        used += (size_t)n;
    }
    return 0;
}

/* The stock HAL's enrollment start: challenge, authenticator, prints,
 * then the token for that challenge. */
static int enroll_begin(struct g6 *g)
{
    uint8_t p[G6_START_SIZE] = {0};
    g6_header(p, 1000, 14);
    int ret = call(g, p, G6_CHALLENGE_SIZE);
    uint64_t challenge = g6_get64(p + 0x20);
    if (!ret && !challenge) ret = -EPROTO;
    if (!ret) ret = simple(g, 1000, 5, 40, 0, 0);
    if (!ret) ret = g6_list(g);
    if (!ret) {
        memset(p, 0, sizeof(p));
        g6_header(p, 1014, 1);
        g6_put64(p + 0x20, challenge);
        ret = call(g, p, 48);
    }
    uint8_t token[69] = {0};
    if (!ret) ret = authorization(challenge, token, g->records);
    if (!ret) {
        memset(p, 0, sizeof(p));
        g6_header(p, 1000, 3);
        memcpy(p + G6_START_TOKEN, token, sizeof(token));
        ret = call(g, p, sizeof(p));
    }
    explicit_bzero(token, sizeof(token));
    explicit_bzero(p, sizeof(p));
    if (ret > 0) fprintf(stderr, "G6 enrollment start refused: %d\n", ret);
    return ret > 0 ? -EACCES : ret;
}

/* One image: the sensor sleeps and wakes (without it the image's CRC
 * fails), captures and reads it, at the sensor's centre with the stock
 * HAL's touch geometry. A positive result is the image's own. */
static int capture(struct g6 *g, bool enroll, uint32_t index)
{
    int ret = simple(g, 1002, 8, 32, 0, 0);
    if (enroll) {
        if (!ret) ret = simple(g, 1001, 22, 56, 0, 0);
        if (!ret) ret = simple(g, 1002, 9, 36, 0, 0);
    } else {
        if (!ret) ret = simple(g, 1002, 9, 36, 0, 0);
        if (!ret) ret = simple(g, 1001, 22, 56, 0, 0);
    }
    if (ret) return ret < 0 ? ret : -EIO;
    uint8_t p[G6_CAPTURE_SIZE] = {0};
    g6_capture_packet(p, enroll ? 1 : 2, index);
    ret = call(g, p, sizeof(p));
    if (ret) return ret;
    uint8_t r[G6_READ_SIZE] = {0};
    g6_read_packet(r);
    ret = call(g, r, sizeof(r));
    explicit_bzero(r, sizeof(r));
    return ret;
}

static int affinity(struct g6 *g, uint32_t cpu) { return simple(g, 1014, 0, 36, 0x20, cpu); }

/* Enrollment errors no further touch mends: its challenge and token. */
static bool enrollment_fatal(int status)
{
    return status == 1058 || status == 1059 || status == 1142 || status == 1182;
}

static int save(struct g6 *g, uint32_t id)
{
    int ret = simple(g, 1001, 24, 44, 0x24, id);
    if (!ret) ret = simple(g, 1001, 4, G6_STATE_SIZE, 0, 0);
    if (!ret) ret = affinity(g, 6);
    if (!ret) ret = simple(g, 1000, 9, 40, 0x24, id);
    int r = affinity(g, 4);
    if (!ret) ret = r;
    if (!ret) ret = simple(g, 1001, 4, G6_STATE_SIZE, 0, 0);
    if (!ret) {
        uint8_t p[44] = {0};
        g6_header(p, 1001, 29);
        g6_put32(p + 0x24, id);
        g6_put32(p + 0x28, 0x19);
        ret = call(g, p, sizeof(p));
    }
    if (!ret) ret = simple(g, 1002, 8, 32, 0, 0);
    if (!ret) ret = simple(g, 1000, 5, 40, 0, 0);
    if (!ret) ret = g6_list(g);
    if (!ret && !known(g, id)) ret = -EPROTO;
    return ret > 0 ? -EIO : ret;
}

static int enroll(struct g6 *g, uint32_t *result_id)
{
    if (g->count >= G6_MAX_PRINTS) return -ENOSPC;
    int ret = enroll_begin(g);
    if (!ret) ret = record(g, "UFW1 prepared");
    uint32_t last = 100, total = 0;
    for (uint32_t attempt = 1; !ret && attempt <= 100; attempt++) {
        ret = expect("capture", 120000);
        if (ret) break;
        uint32_t code = 3, remaining = last, id = 0;
        int image = capture(g, true, attempt);
        if (image < 0) { ret = image; break; }
        ret = record(g, "UFW1 captured");
        if (!ret && !image) {
            ret = affinity(g, 6);
            uint8_t p[G6_ADD_SIZE] = {0};
            g6_add_packet(p);
            int added = ret ? ret : call(g, p, sizeof(p));
            int r = affinity(g, 4);
            if (added < 0) ret = added;
            else if (!added) {
                ret = r ? r : g6_added(p, &remaining, &id);
                if (!ret && remaining > last) ret = -EPROTO;
                if (!ret) code = 0;
            } else if (enrollment_fatal(added)) {
                fprintf(stderr, "G6 enrollment ended by the app: %d\n", added);
                ret = -EACCES;
            } else {
                fprintf(stderr, "G6 enrollment image refused: %d\n", added);
                ret = r;
            }
            explicit_bzero(p, sizeof(p));
        } else if (!ret) {
            fprintf(stderr, "G6 image not read: %d\n", image);
        }
        if (ret) break;
        bool final = !code && !remaining;
        if (!code && !final) ret = simple(g, 1001, 4, G6_STATE_SIZE, 0, 0);
        if (ret) break;
        if (!code && !total) total = remaining + 1;
        if (fprintf(g->records, "UFW1 sample %u %u %u %u\n", code, remaining, final ? id : 0, total) < 0 ||
            fflush(g->records)) { ret = -EPIPE; break; }
        ret = expect("finish", 30000);
        if (ret) break;
        if (final) {
            if (!id || known(g, id)) { ret = -EPROTO; break; }
            ret = save(g, id);
            if (!ret) *result_id = id;
            return ret;
        }
        last = remaining;
        ret = record(g, "UFW1 idle");
    }
    return ret ? ret : -ETIMEDOUT;
}

/* After a comparison, as stock: the post-match update for a match, then
 * the result for the app. */
static int compared(struct g6 *g, int status, uint32_t id, uint32_t closest)
{
    int ret = 0;
    for (uint32_t step = 1; !status && !ret && step <= 3; step++) {
        uint8_t p[56] = {0};
        g6_header(p, 1000, 12);
        g6_put32(p + 0x24, 2);
        g6_put32(p + 0x2c, id);
        p[0x34] = (uint8_t)step; p[0x35] = 1; p[0x36] = 1;
        ret = call(g, p, sizeof(p));
    }
    uint8_t p[56] = {0};
    g6_header(p, 1000, 17);
    g6_put32(p + 0x20, (uint32_t)status);
    g6_put32(p + 0x24, status ? closest : id);
    int r = call(g, p, sizeof(p));
    if (!ret) ret = r;
    r = simple(g, 1001, 26, 32, 0, 0);
    if (!ret) ret = r;
    return ret > 0 ? -EIO : ret;
}

static int verify(struct g6 *g, uint32_t *code, uint32_t *result_id)
{
    if (!g->count) return -ENODATA;
    int ret = record(g, "UFW1 standby");
    if (!ret) ret = expect("activate", 86400000);
    if (!ret) {
        uint8_t p[G6_SESSION_SIZE] = {0};
        g6_header(p, 1000, 1);
        ret = call(g, p, sizeof(p));
        if (!ret) g->authenticating = true;
        ret = ret > 0 ? -EIO : ret;
    }
    if (!ret) ret = record(g, "UFW1 prepared");
    if (!ret) ret = expect("capture", 30000);
    if (ret) return ret;
    *code = 3; *result_id = 0;
    int image = capture(g, false, 0);
    if (image < 0) return image;
    ret = record(g, "UFW1 captured");
    if (!ret && !image) {
        uint8_t p[G6_COMPARE_SIZE] = {0};
        g6_compare_packet(p);
        ret = affinity(g, 6);
        int status = ret ? ret : call(g, p, sizeof(p));
        int r = affinity(g, 4);
        uint32_t id = g6_get32(p + G6_COMPARE_ID);
        explicit_bzero(p, sizeof(p)); /* The reply holds the match's token. */
        if (status < 0) ret = status;
        else if (!status) {
            if (!known(g, id)) ret = -EPROTO;
            else { *code = 0; *result_id = id; }
        } else *code = g6_compare_code(status);
        if (!ret) ret = r;
        if (!ret) ret = compared(g, status, id, id);
        if (status > 0) fprintf(stderr, "G6 comparison: %d\n", status);
    } else if (!ret) fprintf(stderr, "G6 image not read: %d\n", image);
    if (!ret && fprintf(g->records, "UFW1 sample %u 0 %u 0\n", *code, *result_id) < 0) ret = -EPIPE;
    if (!ret && fflush(g->records)) ret = -EPIPE;
    if (!ret) ret = expect("finish", 30000);
    return ret;
}

static int remove_print(struct g6 *g, uint32_t id)
{
    if (!known(g, id)) return -ENOENT;
    uint32_t before = g->count;
    int ret = simple(g, 1000, 6, G6_REMOVE_SIZE, 0x24, id);
    if (!ret) ret = g6_list(g);
    if (!ret && (g->count + 1 != before || known(g, id))) ret = -EPROTO;
    return ret > 0 ? -EIO : ret;
}

/* Probe and open only look: Trusty's channel and the sensor's node. */
static int passive(void)
{
    struct stat st;
    return !stat("/dev/trusty-ipc-dev0", &st) && S_ISCHR(st.st_mode) &&
           !stat("/dev/tee_fp", &st) && S_ISCHR(st.st_mode) ? 0 : -ENODEV;
}

int main(int argc, char **argv)
{
    bool deleting = argc == 4 && !strcmp(argv[1], "delete");
    if (geteuid() != 0 || (argc != 3 && !deleting)) return 2;
    const char *op = argv[1];
    if (strcmp(op, "probe") && strcmp(op, "open") && strcmp(op, "list") &&
        strcmp(op, "enroll") && strcmp(op, "verify") && !deleting) return 2;
    if (prctl(PR_SET_DUMPABLE, 0)) return 2;
    /* The app itself is loaded at boot; this is the tail's copy. */
    int fw = open(argv[2], O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    struct stat st;
    if (fw < 0) return 2;
    bool bad = fstat(fw, &st) || !S_ISREG(st.st_mode) || st.st_uid || (st.st_mode & 022) || !st.st_size;
    close(fw);
    if (bad) return 2;
    uint32_t identifier = 0;
    if (deleting) {
        char *end; errno = 0;
        unsigned long v = strtoul(argv[3], &end, 10);
        if (errno || *end || !v || v > UINT32_MAX || argv[3][0] == '0') return 2;
        identifier = (uint32_t)v;
    }
    int fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
    if (fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    FILE *records = fdopen(fd, "w");
    if (!records) { close(fd); return 2; }
    signal(SIGPIPE, SIG_IGN);
    struct sigaction stop = {.sa_handler = stop_worker};
    sigemptyset(&stop.sa_mask);
    sigaction(SIGTERM, &stop, NULL); sigaction(SIGINT, &stop, NULL); sigaction(SIGHUP, &stop, NULL);

    int status;
    uint32_t code = 0, id = 0;
    bool cleaned = false;
    if (!strcmp(op, "probe") || !strcmp(op, "open")) {
        status = passive();
    } else {
        struct g6 g = {.fp = -1, .tipc = -1, .heap_fd = -1, .records = records};
        status = g6_open(&g);
        if (!status) status = g6_list(&g);
        if (!status) {
            if (!strcmp(op, "enroll")) status = enroll(&g, &id);
            else if (!strcmp(op, "verify")) status = verify(&g, &code, &id);
            else if (deleting) status = remove_print(&g, identifier);
        }
        if (!status && !strcmp(op, "list"))
            for (uint32_t i = 0; i < g.count; i++) fprintf(records, "UFF1 item %u\n", g.ids[i]);
        g6_close(&g);
        cleaned = true;
        fprintf(stderr, "G6 worker operation=%s status=%d\n", op, status);
    }
    if (cleaned && (!strcmp(op, "enroll") || !strcmp(op, "verify")) &&
        (fprintf(records, "UFW1 cleaned\n") < 0 || fflush(records))) status = -EPIPE;
    if (!status && (fprintf(records, "UFF1 result %u %u\n", code, id) < 0 || fflush(records))) status = -EPIPE;
    if (fclose(records)) status = 1;
    return status ? 1 : 0;
}
