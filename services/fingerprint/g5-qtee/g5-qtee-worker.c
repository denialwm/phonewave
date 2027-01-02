/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* g5-qtee-worker: the OnePlus 8's Goodix G5 optical sensor through its
 * stock signed app (gfp9608, assembled from the stock vendor firmware) in
 * QTEE's IQSEEComCompatAppLoader, as the stock HAL (libgf_hal_G5_oplus)
 * drives it: the app's session over the compat loader's envelope, power,
 * reset and interrupt through /dev/tee_fp. The G5 and G6 variants share header and endian helpers.
 * The OPlus commands use a 28-byte header, with aligned 64-bit fields.
 *
 * g5-qtee-worker probe|open|list|enroll|verify FIRMWARE, or delete FIRMWARE ID,
 * started by the fingerprint helper, which it answers in its UFW1/UFF1
 * records on stdout and whose commands it reads on stdin. Templates stay in
 * the app's storage. An enrollment's authorization token comes from Denial's
 * enrollment broker, never a PIN. Only metadata
 * leaves this process; diagnostics go to stderr. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/tee_fp.h>
#include <linux/qcom_qseecom.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <stddef.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t worker_stopping;
/* The helper's commands: stdin, or a resident session's client. */
static int control_fd = STDIN_FILENO;
static bool resident_serving;
static void resident_notify(const char *message);

#define GOODIX_NATIVE_GROUP 941003u
#include "../goodix/goodix-authorization.h"
#include "../goodix/keymaster-wrapped-key.h"
#include "../g6/g6-packets.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

/* The stock HAL's data path on this phone; the app keeps the prints there. */
#define G5Q_DATA_PATH "/data/vendor/fingerprint"
#define G5Q_MAX_PRINTS 5u
#define G5Q_RUNTIME "/run/phonewave-fingerprint"
#define G5Q_SOCKET G5Q_RUNTIME "/worker.sock"

static struct qcomtee_param in(void *p, size_t n)
{ return (struct qcomtee_param){.attr=QCOMTEE_UBUF_INPUT,.ubuf={p,n}}; }
static struct qcomtee_param out(void *p, size_t n)
{ return (struct qcomtee_param){.attr=QCOMTEE_UBUF_OUTPUT,.ubuf={p,n}}; }
static struct qcomtee_param obj(struct qcomtee_object *p)
{ return (struct qcomtee_param){.attr=QCOMTEE_OBJREF_INPUT,.object=p}; }
static struct qcomtee_param newobj(void)
{ return (struct qcomtee_param){.attr=QCOMTEE_OBJREF_OUTPUT}; }
static int tee_call(int fd, unsigned long op, ...)
{
    va_list ap; va_start(ap,op); void *p=va_arg(ap,void *); va_end(ap);
    int old;
    pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old);
    int ret = ioctl(fd,op,p), saved = errno;
    pthread_setcanceltype(old, NULL);
    errno = saved;
    return ret;
}

static int g5_storage_name(const char *path, char name[80]);
#define GOODIX_STORAGE_NAME g5_storage_name
#define GOODIX_TEMPLATE_ROOT G5Q_DATA_PATH "/"
static int invoke(struct qcomtee_object *, const char *, uint32_t, struct qcomtee_param *, int);
#include "../goodix/goodix-storage.h"

/* Only factory calibration from this unit, read-only. Never resolve an
 * Android path or another group's templates on the host. */
static int g5_storage_name(const char *path, char name[80])
{
    static const char prefix[] = "/mnt/vendor/persist/data/";
    static const char *const factory[] = {
        "gf_persist.so",
        "gf_persist.so_bak",
        "gf_persist_unlock.so",
        "gf_persist_flesh_base.so",
        "gf_persist_flesh_base.so_bak",
        "gf_persist_flesh_unlock_base.so",
        "gf_persist_back_base.so",
        "gf_persist_back_base.so_bak",
        "gf_persist_back_unlock_base.so",
        "gf_preprocess.so",
        "gf_preprocess.so_bak",
        "gf_preprocess_unlock.so",
        "gf_algo_init.so",
        "gf_algo_init_bak.so",
        "gf_algo_init_unlock.so",
        "gf_spmt_pass.so",
        "gf_spmt_pass_bak.so",
        "gf_spmt_pass_unlock.so",
        "autoCalibrationParams.so_0"
    };
    if (!memchr(path, 0, TZ_CM_MAX_NAME_LEN)) { errno = EINVAL; return -1; }
    if (!strncmp(path, prefix, sizeof(prefix)-1)) {
        const char *base = path + sizeof(prefix)-1;
        for (size_t i = 0; i < sizeof(factory)/sizeof(*factory); i++) {
            if (!strcmp(base, factory[i])) {
                snprintf(name, 80, "%s", factory[i]);
                return 0;
            }
        }
    }
    if (!strncmp(path, GOODIX_TEMPLATE_ROOT, sizeof(GOODIX_TEMPLATE_ROOT)-1)) {
        const char *base = path + sizeof(GOODIX_TEMPLATE_ROOT)-1;
        snprintf(name, 80, "auth_token_%u.so", GOODIX_NATIVE_GROUP);
        if (!strcmp(base, name)) return 1;
        for (unsigned slot = 0; slot < G5Q_MAX_PRINTS; slot++) {
            for (unsigned backup = 0; backup < 2; backup++) {
                snprintf(name, 80, "finger_%u_%u%s.so", GOODIX_NATIVE_GROUP, slot,
                         backup ? "_bak" : "");
                if (!strcmp(base, name)) return 1;
            }
        }
    }
    errno = EACCES;
    return -1;
}

struct g5 {
    int fp;
    struct goodix_storage storage;
    struct qcomtee_object *root, *env, *loader, *app, *memory;
    uint8_t *m;
    bool powered, session, authenticating;
    /* A QTEE call failed: the session is not trusted any more. */
    bool broken;
    bool asleep;
    uint32_t calibration;
    uint32_t sequence;
    uint32_t ids[G6_MAX_IDS], count;
    FILE *records;
};

static int invoke(struct qcomtee_object *o, const char *name, uint32_t op,
                  struct qcomtee_param *p, int count)
{
    qcomtee_result_t result = UINT32_MAX;
    int ret = qcomtee_object_invoke(o, op, p, count, &result);
    if (ret || result) fprintf(stderr, "%s: transport=%d service=%d\n", name, ret, (int32_t)result);
    return ret ? -1 : (int32_t)result;
}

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
        struct pollfd p = {.fd = control_fd, .events = POLLIN};
        if (resident_serving) resident_notify("WATCHDOG=1");
        int ready = poll(&p, 1, left > 1000 ? 1000 : (int)left);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || (p.revents & (POLLERR | POLLNVAL))) return -EIO;
        if (!ready) continue;
        char c;
        ssize_t n = read(control_fd, &c, 1);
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

static int record(struct g5 *g, const char *line)
{
    return fprintf(g->records, "%s\n", line) < 0 || fflush(g->records) ? -EPIPE : 0;
}

/* A packet through the compat envelope; its result word, or an error. */
static int call(struct g5 *g, void *packet, size_t size)
{
    uint32_t request[16] = {0}, request_out[16] = {0}, response[16] = {0};
    /* The app's architecture argument must select ELF64. */
    uint32_t offsets[4] = {0, 0, 0, 0}, is64 = 1;
    if (size < 28 || size > 4096 || size % 4) return -EMSGSIZE;
    memcpy(g->m, packet, size);
    request[2] = (uint32_t)size;
    request[3] = ++g->sequence;
    struct timespec now;
    struct tm local;
    if (clock_gettime(CLOCK_REALTIME, &now) || !localtime_r(&now.tv_sec, &local)) {
        explicit_bzero(g->m, size);
        return -EIO;
    }
    uint64_t ms = ((local.tm_hour * 60 + local.tm_min) * 60 + local.tm_sec) * 1000ULL
        + now.tv_nsec / 1000000;
    memcpy(request + 4, &ms, sizeof(ms));
    struct qcomtee_param p[] = {in(request, 64), in(response, 64), in(offsets, 16),
        in(&is64, 4), out(request_out, 64), out(response, 64), obj(g->memory),
        obj(NULL), obj(NULL), obj(NULL)};
    if (invoke(g->app, "G5 command", 0, p, 10)) { g->broken = true; return -EIO; }
    if (p[5].ubuf.size < 32) { g->broken = true; return -EPROTO; }
    memcpy(packet, g->m, size);
    explicit_bzero(g->m, size);
    uint32_t envelope = response[7], protocol = g6_result(packet);
    if (envelope && !protocol) {
        fprintf(stderr, "G5 envelope status %u\n", envelope);
        g->broken = true;
        return -EIO;
    }
    return (int)(envelope ? envelope : protocol);
}

/* Keymaster is preloaded on the legacy QSEECOM interface, while G5
 * uses the QTEE loader. The two sessions share no userspace buffers. */
static int keymaster_exchange(void *context, const void *request, size_t size,
                              void *response, size_t *response_size)
{
    (void)context;
    if (size != 8 || *response_size != KEYMASTER_WRAPPED_KEY_SIZE) return -EINVAL;
    int fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
    if (fd < 0) return -errno;
    struct qcom_qseecom_lookup app = {.name = "keymaster64"};
    int ret = ioctl(fd, QCOM_QSEECOM_IOC_LOOKUP, &app) < 0 ? -errno : 0;
    if (!ret && !app.app_id) ret = -ENOENT;
    if (!ret) {
        struct qcom_qseecom_send send = {
            .app_id = app.app_id, .req_len = size, .rsp_len = *response_size,
            .req_ptr = (uintptr_t)request, .rsp_ptr = (uintptr_t)response,
        };
        if (ioctl(fd, QCOM_QSEECOM_IOC_SEND, &send) < 0) ret = -errno;
    }
    close(fd);
    return ret;
}

/* On this Keymaster 4.0 platform Gatekeeper is already operational.
 * CaEntry::startTap forwards the opaque fingerprint reply to the loaded
 * recipient before sensor initialization. Never persist the reply. */
static int init_hw_auth(struct g5 *g)
{
    uint8_t packet[28 + KEYMASTER_WRAPPED_KEY_SIZE] = {0};
    struct keymaster_wrapped_key_result result;
    g6_header(packet, 1000, 10);
    int ret = keymaster_fingerprint_wrapped_key(keymaster_exchange, NULL, packet + 28, &result);
    if (!ret) ret = call(g, packet, sizeof(packet));
    explicit_bzero(packet, sizeof(packet));
    if (ret) fprintf(stderr, "G5 hardware authentication initialization failed: %d\n", ret);
    return ret ? -EIO : 0;
}

/* A simple command: its size, zero fields but the given words. */
static int simple(struct g5 *g, uint32_t target, uint32_t cmd, size_t size,
                  size_t offset, uint32_t value)
{
    uint8_t p[G6_SIMPLE_MAX] = {0};
    if (size > sizeof(p)) return -EMSGSIZE;
    g6_header(p, target, cmd);
    if (target == 1000 && (cmd == 6 || cmd == 9))
        g6_put32(p + 0x1c, GOODIX_NATIVE_GROUP);
    if (offset) g6_put32(p + offset, value);
    int ret = call(g, p, size);
    explicit_bzero(p, size);
    return ret;
}

/* The sensor commands of the stock HAL's init retry a 1112 after a reset. */
static int sensor(struct g5 *g, uint32_t cmd, size_t size)
{
    int ret = 0;
    for (unsigned attempt = 0; attempt < 4; attempt++) {
        if (cmd == 2) {
            uint8_t init[272] = {0};
            g6_header(init, 1002, cmd);
            g6_put32(init + 0x10c, 1);
            ret = call(g, init, sizeof(init));
            if (!ret) g->calibration = g6_get32(init + 0xbc);
            explicit_bzero(init, sizeof(init));
        } else ret = simple(g, 1002, cmd, size, 0, 0);
        if (ret != G6_RESET_NEEDED) break;
        if (ioctl(g->fp, TEE_FP_IOC_RESET) < 0) return -errno;
    }
    return ret;
}

/* Power, the app's session and its buffers, then the stock HAL's init. */
static int g5_open(struct g5 *g, const char *firmware)
{
    g->fp = open("/dev/tee_fp", O_RDWR | O_CLOEXEC);
    if (g->fp < 0) return -errno;
    if (ioctl(g->fp, TEE_FP_IOC_ENABLE_POWER) < 0) return -errno;
    g->powered = true;

    g->root = qcomtee_object_root_init("/dev/tee0", tee_call, NULL, NULL);
    if (!g->root) return -ENODEV;
    uint32_t uid = geteuid();
    unsigned char credentials[] = {0xa2, 1, 0x1a, uid >> 24, uid >> 16, uid >> 8, uid, 3, 0x6c,
        'g', 'o', 'o', 'd', 'i', 'x', '-', 'p', 'r', 'o', 'b', 'e'};
    struct qcomtee_param reg[] = {in(credentials, sizeof(credentials)), newobj()};
    if (invoke(g->root, "registerLegacy", 1, reg, 2)) return -EACCES;
    g->env = reg[1].object;
    if (storage_start(&g->storage, g->root, g->env, "/var/lib/phonewave-fingerprint/calibration",
                      "/var/lib/phonewave-fingerprint/g5", true)) return -EIO;
    uint32_t loader_id = 122;
    struct qcomtee_param open_args[] = {in(&loader_id, 4), newobj()};
    if (invoke(g->env, "open IQSEEComCompatAppLoader", 0, open_args, 2)) return -EIO;
    g->loader = open_args[1].object;

    char name[] = "gfp9608";
    uint32_t arch = 0;
    struct qcomtee_param find[] = {in(name, sizeof(name) - 1), out(&arch, 4), newobj()};
    int present = invoke(g->loader, "lookup gfp9608", 2, find, 3);
    if (!present) {
        /* Another session holds the app; never change it. */
        qcomtee_object_refs_dec(find[2].object);
        return -EBUSY;
    }
    int fw = open(firmware, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    if (fw < 0) return -errno;
    struct stat st;
    if (fstat(fw, &st) || !S_ISREG(st.st_mode) || st.st_size < 64 || st.st_size > 32 * 1024 * 1024) {
        close(fw);
        return -EPROTO;
    }
    size_t size = (size_t)st.st_size, offset = 0;
    struct qcomtee_object *image = NULL;
    int ret = qcomtee_memory_object_alloc(size, g->root, &image);
    unsigned char *bytes = ret ? NULL : qcomtee_memory_object_addr(image);
    while (!ret && offset < size) {
        ssize_t n = read(fw, bytes + offset, size - offset);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { ret = -EIO; break; }
        offset += (size_t)n;
    }
    if (!ret && memcmp(bytes, "\177ELF\002\001", 6)) ret = -EPROTO;
    close(fw);
    struct qcomtee_param p[] = {in(name, sizeof(name) - 1), obj(image), newobj()};
    if (!ret && !invoke(g->loader, "load gfp9608", 0, p, 3)) g->app = p[2].object;
    if (image) qcomtee_memory_object_release(image);
    if (!g->app) { ret = -EIO; goto failed; }

    ret = qcomtee_memory_object_alloc(4096, g->root, &g->memory);
    if (ret) goto failed;
    g->m = qcomtee_memory_object_addr(g->memory);
    memset(g->m, 0, 4096);
    g->session = true;

    int64_t start = milliseconds();
    ret = init_hw_auth(g);
    if (!ret) ret = sensor(g, 9, 32);               /* wake up */
    if (!ret) ret = sensor(g, 0, 28);               /* init */
    if (!ret) ret = sensor(g, 1, 44);               /* detect */
    if (!ret) ret = sensor(g, 2, 272);              /* CustomizedSensor init */
    if (!ret) ret = simple(g, 1002, 11, 32, 0, 0); /* SPMT status */
    if (!ret) {
        uint8_t algo[40] = {0};
        g6_header(algo, 1001, 0);
        ret = call(g, algo, sizeof(algo));
        g->calibration |= g6_get32(algo + 0x1c);
        explicit_bzero(algo, sizeof(algo));
    }
    if (!ret) ret = simple(g, 1001, 20, 40, 0, 0);
    /* DelmarFingerprintCore::checkEnrollAuthReady combines both states. */
    if (!ret && (g->calibration & 3) != 3) {
        fprintf(stderr, "G5 calibration incomplete\n");
        ret = -ENODATA;
    }
    if (!ret) ret = simple(g, 1000, 13, 28, 0, 0);
    if (!ret) {
        uint8_t path[288] = {0};
        g6_header(path, 1000, 0);
        g6_put32(path + 0x1c, GOODIX_NATIVE_GROUP);
        memcpy(path + 0x20, G5Q_DATA_PATH, sizeof(G5Q_DATA_PATH) - 1);
        ret = call(g, path, sizeof(path));
    }
    fprintf(stderr, "G5-QTEE session ready in %lld ms: %d\n", (long long)(milliseconds() - start), ret);
    return ret > 0 ? -EIO : ret;
failed:
    g->broken = true;
    return ret < 0 ? ret : -EIO;
}

/* The prints: 1000/7. */
static int g5_list(struct g5 *g)
{
    uint8_t p[112] = {0};
    g6_header(p, 1000, 7);
    int ret = call(g, p, sizeof(p));
    if (ret) return ret > 0 ? -EIO : ret;
    g->count = 0;
    for (unsigned i = 0; i < G5Q_MAX_PRINTS; i++) {
        uint32_t id = g6_get32(p + 0x48 + i * 4);
        if (!id) continue;
        if (g6_get32(p + 0x20 + i * 4) != GOODIX_NATIVE_GROUP) return -EPROTO;
        for (uint32_t j = 0; j < g->count; j++)
            if (g->ids[j] == id) return -EPROTO;
        g->ids[g->count++] = id;
    }
    return 0;
}

static bool known(const struct g5 *g, uint32_t id)
{
    for (uint32_t i = 0; i < g->count; i++) if (g->ids[i] == id) return true;
    return false;
}

static void g5_close(struct g5 *g)
{
    if (g->session && !g->broken) {
        if (g->authenticating) simple(g, 1000, 8, 28, 0, 0); /* ends the authentication */
        if (!g->asleep) simple(g, 1002, 8, 28, 0, 0);
    }
    if (g->app) {
        invoke(g->app, "unload owned gfp9608", 2, NULL, 0);
        qcomtee_object_refs_dec(g->app);
        g->app = NULL;
    }
    if (g->memory) {
        explicit_bzero(g->m, 4096);
        qcomtee_memory_object_release(g->memory);
        g->memory = NULL;
        g->m = NULL;
    }
    storage_stop(&g->storage);
    if (g->loader) { qcomtee_object_refs_dec(g->loader); g->loader = NULL; }
    if (g->env) { qcomtee_object_refs_dec(g->env); g->env = NULL; }
    if (g->root) { qcomtee_object_refs_dec(g->root); g->root = NULL; }
    if (g->fp >= 0) {
        if (g->powered) ioctl(g->fp, TEE_FP_IOC_DISABLE_POWER);
        close(g->fp);
        g->fp = -1;
    }
}

/* FingerprintCore::preEnroll returns the challenge in an aligned u64.
 * The packed enrollment token follows the group and the single flag byte. */
static int enroll_begin(struct g5 *g)
{
    uint8_t p[108] = {0};
    g6_header(p, 1000, 2);
    int ret = call(g, p, G6_CHALLENGE_SIZE);
    uint64_t challenge = g6_get64(p + 0x20);
    if (!ret && !challenge) ret = -EPROTO;
    uint8_t token[69] = {0};
    if (!ret) ret = worker_authorize(NULL, challenge, token);
    if (!ret && g->asleep) {
        g->asleep = false;
        ret = sensor(g, 9, 32);
        if (ret > 0) ret = -EIO;
    }
    if (!ret) {
        memset(p, 0, sizeof(p));
        g6_header(p, 1000, 3);
        g6_put32(p + 0x1c, GOODIX_NATIVE_GROUP);
        memcpy(p + 0x21, token, sizeof(token));
        ret = call(g, p, sizeof(p));
    }
    explicit_bzero(token, sizeof(token));
    explicit_bzero(p, sizeof(p));
    if (ret > 0) fprintf(stderr, "G5 enrollment start refused: %d\n", ret);
    return ret > 0 ? -EACCES : ret;
}

/* The OPlus HAL sets one active sensor and uses a fixed coordinate
 * selector. It does not send the enrollment attempt number. */
static int capture(struct g5 *g, bool enroll)
{
    int ret = g->asleep ? sensor(g, 9, 32) : 0;
    g->asleep = false;
    if (!ret) ret = simple(g, 1001, 15, 48, 0, 0);
    if (ret) return ret < 0 ? ret : -EIO;
    uint8_t p[56] = {0};
    g6_header(p, 1002, 3);
    g6_put32(p + 0x20, enroll ? 1 : 2);
    g6_put64(p + 0x28, 1);
    ret = call(g, p, sizeof(p));
    if (ret) {
        fprintf(stderr, "G5 capture failed: %d\n", ret);
        return ret;
    }
    /* UFW1 capture carries no touch coordinates. CustomizedDelmarSensor
     * falls back to the optical centre for both pairs on the 1080 panel. */
    uint8_t r[80] = {0};
    g6_header(r, 1002, 101);
    g6_put64(r + 0x20, 1);
    g6_put32(r + 0x34, 540);
    g6_put32(r + 0x38, 1910);
    memcpy(r + 0x2c, r + 0x34, 8);
    g6_put32(r + 0x3c, 0x42a80000); /* 84.0f */
    g6_put32(r + 0x40, 127);
    ret = call(g, r, sizeof(r));
    explicit_bzero(r, sizeof(r));
    return ret;
}

/* Enrollment errors no further touch mends: its challenge and token. */
static bool enrollment_fatal(int status)
{
    return status == 1057 || status == 1058 || status == 1059 || status == 1142;
}

static int save(struct g5 *g, uint32_t id)
{
    int ret = simple(g, 1000, 9, 36, 0x20, id);
    if (ret) fprintf(stderr, "G5 template save failed: %d\n", ret);
    if (!ret) ret = g5_list(g);
    if (!ret && !known(g, id)) ret = -EPROTO;
    return ret > 0 ? -EIO : ret;
}

static int enroll_images(struct g5 *g, uint32_t *result_id, uint8_t p[56])
{
    int ret = record(g, "UFW1 prepared");
    g6_put32(p + 0x1c, GOODIX_NATIVE_GROUP);
    p[0x28] = 40;
    uint32_t last = 100, total = 0;
    for (uint32_t attempt = 1; !ret && attempt <= 100; attempt++) {
        ret = expect("capture", 120000);
        if (ret) break;
        uint32_t code = 3, remaining = last, id = 0;
        int image = capture(g, true);
        if (image < 0) { ret = image; break; }
        ret = record(g, "UFW1 captured");
        if (!ret && !image) {
            g6_header(p, 1001, 1);
            g6_put32(p + 12, 0);
            g6_put64(p + 0x30, 1);
            int added = call(g, p, 56);
            if (added < 0) ret = added;
            else if (!added) {
                remaining = p[0x28] | (uint32_t)p[0x29] << 8;
                id = g6_get32(p + 0x20);
                if (g6_get32(p + 0x1c) != GOODIX_NATIVE_GROUP) ret = -EPROTO;
                if (!ret && remaining > last) ret = -EPROTO;
                if (!ret) code = 0;
            } else if (enrollment_fatal(added)) {
                fprintf(stderr, "G5 enrollment ended by the app: %d\n", added);
                ret = -EACCES;
            } else {
                fprintf(stderr, "G5 enrollment image refused: %d\n", added);
            }
        } else if (!ret) {
            fprintf(stderr, "G5 image not read: %d\n", image);
        }
        if (ret) break;
        bool final = !code && !remaining;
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

static int enroll(struct g5 *g, uint32_t *result_id)
{
    if (g->count >= G5Q_MAX_PRINTS) return -ENOSPC;
    uint8_t p[56] = {0};
    int ret = enroll_begin(g);
    if (!ret) ret = enroll_images(g, result_id, p);
    explicit_bzero(p, sizeof(p));
    if (!g->broken) {
        int end = simple(g, 1000, 4, 28, 0, 0);
        if (end) g->broken = true;
        if (!ret && end) ret = -EIO;
    }
    return ret;
}

static int verify(struct g5 *g, uint32_t *code, uint32_t *result_id)
{
    if (!g->count) return -ENODATA;
    int ret = record(g, "UFW1 standby");
    if (!ret) ret = expect("activate", 86400000);
    if (!ret) {
        uint8_t p[40] = {0};
        g6_header(p, 1000, 1);
        g6_put32(p + 0x1c, GOODIX_NATIVE_GROUP);
        ret = call(g, p, sizeof(p));
        if (!ret) g->authenticating = true;
        ret = ret > 0 ? -EIO : ret;
    }
    if (!ret) ret = record(g, "UFW1 prepared");
    if (!ret) ret = expect("capture", 30000);
    if (ret) return ret;
    *code = 3; *result_id = 0;
    int image = capture(g, false);
    if (image < 0) return image;
    ret = record(g, "UFW1 captured");
    if (!ret && !image) {
        uint8_t p[176] = {0};
        g6_header(p, 1001, 2);
        g6_put64(p + 0x88, 1);
        int status = call(g, p, sizeof(p));
        uint32_t group = g6_get32(p + 0x2c), id = g6_get32(p + 0x30);
        explicit_bzero(p, sizeof(p)); /* The reply holds the match's token. */
        if (status < 0) ret = status;
        else if (!status) {
            if (group != GOODIX_NATIVE_GROUP || !known(g, id)) ret = -EPROTO;
            else { *code = 0; *result_id = id; }
        } else *code = g6_compare_code(status);
        if (status > 0) fprintf(stderr, "G5 comparison: %d\n", status);
    } else if (!ret) fprintf(stderr, "G5 image not read: %d\n", image);
    if (!ret && fprintf(g->records, "UFW1 sample %u 0 %u 0\n", *code, *result_id) < 0) ret = -EPIPE;
    if (!ret && fflush(g->records)) ret = -EPIPE;
    if (!ret) ret = expect("finish", 30000);
    return ret;
}

static int remove_print(struct g5 *g, uint32_t id)
{
    if (!known(g, id)) return -ENOENT;
    uint32_t before = g->count;
    int ret = simple(g, 1000, 6, 120, 0x20, id);
    if (!ret) ret = g5_list(g);
    if (!ret && (g->count + 1 != before || known(g, id))) ret = -EPROTO;
    return ret > 0 ? -EIO : ret;
}

/* Probe and open only look: the TEE nodes. */
static int passive(void)
{
    struct stat tee, fp;
    return !stat("/dev/tee0", &tee) && S_ISCHR(tee.st_mode) &&
           !stat("/dev/tee_fp", &fp) && S_ISCHR(fp.st_mode) ? 0 : -ENODEV;
}

/* After an operation the resident session stays open: the authentication
 * ends and the sensor sleeps until the next one. */
static int g5_settle(struct g5 *g)
{
    int ret = 0;
    if (g->authenticating) {
        ret = simple(g, 1000, 8, 28, 0, 0);
        g->authenticating = false;
    }
    int r = g->asleep ? 0 : simple(g, 1002, 8, 28, 0, 0);
    g->asleep = !r;
    if (!ret) ret = r;
    if (ret) g->broken = true;
    return ret;
}

/* One operation and its records. A cold one opens the app's session and
 * closes it; a resident one keeps it. */
static int operate(struct g5 *g, bool cold, const char *op, uint32_t identifier,
                   FILE *records, const char *firmware)
{
    int status;
    uint32_t code = 0, id = 0;
    bool cleaned = false, interactive = !strcmp(op, "enroll") || !strcmp(op, "verify");
    if (!strcmp(op, "probe") || !strcmp(op, "open")) {
        status = passive();
    } else {
        g->records = records;
        status = cold ? g5_open(g, firmware) : 0;
        if (!status) status = g5_list(g);
        if (!status) {
            if (!strcmp(op, "enroll")) status = enroll(g, &id);
            else if (!strcmp(op, "verify")) status = verify(g, &code, &id);
            else if (!strcmp(op, "delete")) status = remove_print(g, identifier);
        }
        if (!status && !strcmp(op, "list"))
            for (uint32_t i = 0; i < g->count; i++) fprintf(records, "UFF1 item %u\n", g->ids[i]);
        if (cold) { g5_close(g); cleaned = true; }
        else cleaned = !g5_settle(g);

        fprintf(stderr, "G5 worker operation=%s status=%d%s\n", op, status, cold ? "" : " (resident)");
    }
    if (cleaned && interactive && (fprintf(records, "UFW1 cleaned\n") < 0 || fflush(records))) status = -EPIPE;
    if (!cleaned && interactive) status = status ? status : -EIO;
    if (!status && (fprintf(records, "UFF1 result %u %u\n", code, id) < 0 || fflush(records))) status = -EPIPE;
    return status;
}

static void resident_notify(const char *message)
{
    const char *path = getenv("NOTIFY_SOCKET");
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    if (!path || !*path || strlen(path) >= sizeof(address.sun_path)) return;
    size_t length = strlen(path);
    memcpy(address.sun_path, path, length + 1);
    if (path[0] == '@') address.sun_path[0] = 0;
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd >= 0) {
        sendto(fd, message, strlen(message), MSG_NOSIGNAL, (struct sockaddr *)&address,
               offsetof(struct sockaddr_un, sun_path) + length + 1);
        close(fd);
    }
}

static int resident_write(int fd, const void *data, size_t size)
{
    const uint8_t *bytes = data;
    while (size && !worker_stopping) {
        ssize_t n = send(fd, bytes, size, MSG_NOSIGNAL);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -1;
        bytes += n; size -= (size_t)n;
    }
    return size ? -1 : 0;
}

/* "UFFC1 OPERATION" or "UFFC1 delete ID", as the Goodix resident takes. */
static int resident_request(char *line, const char **op, uint32_t *identifier)
{
    if (strncmp(line, "UFFC1 ", 6)) return -1;
    *op = line + 6; *identifier = 0;
    if (!strncmp(*op, "delete ", 7)) {
        const char *number = *op + 7; char *end; errno = 0;
        unsigned long v = strtoul(number, &end, 10);
        if (errno || *end || !v || v > UINT32_MAX || number[0] == '0') return -1;
        *op = "delete"; *identifier = (uint32_t)v;
        return 0;
    }
    static const char *const allowed[] = {"probe", "open", "list", "enroll", "verify"};
    for (size_t i = 0; i < sizeof(allowed) / sizeof(*allowed); i++)
        if (!strcmp(*op, allowed[i])) return 0;
    return -1;
}

static bool runtime_private(void)
{
    struct stat d;
    return !lstat(G5Q_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
}

/* The resident session: the app's session opened once and kept, the
 * sensor asleep between requests, one request at a time on G5Q_SOCKET. A
 * session whose QTEE call failed is closed and opened again. */
static int resident_serve(const char *firmware)
{
    if (!runtime_private()) return 1;
    int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct stat owned;
    bool bound = false;
    int ret = 1;
    if (listener < 0) return 1;
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    memcpy(address.sun_path, G5Q_SOCKET, sizeof(G5Q_SOCKET));
    struct g5 g = {.fp = -1};
    int64_t start = milliseconds();
    int opened = g5_open(&g, firmware);
    if (!opened) opened = g5_settle(&g);
    if (opened) {
        fprintf(stderr, "G5-QTEE resident session did not open: %s\n", strerror(opened < 0 ? -opened : EIO));
        goto done;
    }
    unlink(G5Q_SOCKET);
    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) || lstat(G5Q_SOCKET, &owned)) goto done;
    bound = true;
    if (chmod(G5Q_SOCKET, 0600) || listen(listener, 4)) goto done;
    resident_serving = true;
    fprintf(stderr, "G5-QTEE resident session ready after %lld ms\n", (long long)(milliseconds() - start));
    resident_notify("READY=1\nSTATUS=Holding the G5 session; sensor asleep between requests");
    while (!worker_stopping) {
        resident_notify("WATCHDOG=1");
        if (g.broken) {
            fprintf(stderr, "G5-QTEE resident session failed: opening it again\n");
            g5_close(&g);
            g = (struct g5){.fp = -1};
            if (g5_open(&g, firmware) || g5_settle(&g)) {
                fprintf(stderr, "G5-QTEE resident session did not open again\n");
                goto done;
            }
        }
        struct pollfd p = {.fd = listener, .events = POLLIN};
        int ready = poll(&p, 1, 1000);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || (p.revents & (POLLERR | POLLHUP | POLLNVAL))) goto done;
        if (!ready) continue;
        int client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
        if (client < 0) { if (errno == EINTR) continue; goto done; }
        struct ucred peer; socklen_t size = sizeof(peer);
        if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &size) || size != sizeof(peer) || peer.uid) {
            close(client); continue;
        }
        control_fd = client;
        char line[80]; const char *op; uint32_t identifier;
        if (worker_control(line, sizeof(line), 2000) || resident_request(line, &op, &identifier)) {
            close(client); control_fd = STDIN_FILENO; continue;
        }
        FILE *records = fdopen(dup(client), "w");
        if (!records) { close(client); goto done; }
        (void)operate(&g, false, op, identifier, records, firmware);
        fclose(records); close(client); control_fd = STDIN_FILENO;
    }
    ret = 0;
done:
    resident_serving = false;
    close(listener);
    if (bound) {
        struct stat current;
        if (!lstat(G5Q_SOCKET, &current) && current.st_dev == owned.st_dev && current.st_ino == owned.st_ino)
            unlink(G5Q_SOCKET);
    }
    g5_close(&g);
    return ret;
}

/* The resident session, if this same program serves one as root. */
static int resident_connect(void)
{
    struct stat node, self, server;
    if (!runtime_private() || lstat(G5Q_SOCKET, &node) || !S_ISSOCK(node.st_mode) || node.st_uid ||
        (node.st_mode & 077)) return -1;
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -1;
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    memcpy(address.sun_path, G5Q_SOCKET, sizeof(G5Q_SOCKET));
    struct ucred peer; socklen_t size = sizeof(peer);
    char executable[80];
    if (connect(fd, (struct sockaddr *)&address, sizeof(address)) ||
        getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &size) || size != sizeof(peer) || peer.uid || peer.pid <= 1)
        goto fail;
    snprintf(executable, sizeof(executable), "/proc/%d/exe", peer.pid);
    if (stat("/proc/self/exe", &self) || stat(executable, &server) ||
        self.st_dev != server.st_dev || self.st_ino != server.st_ino) goto fail;
    return fd;
fail:
    close(fd);
    return -1;
}

/* Relays the helper's commands to the resident session and its records
 * back, as the Goodix resident client does; the end of the helper's stream
 * cancels the operation. */
static int resident_client(int fd, const char *op, const char *identifier, FILE *records)
{
    char request[80];
    int ret = 1, n = snprintf(request, sizeof(request), "UFFC1 %s%s%s\n", op, identifier ? " " : "",
                              identifier ? identifier : "");
    if (n <= 0 || n >= (int)sizeof(request) || resident_write(fd, request, (size_t)n)) goto done;
    char received[16385] = {0};
    size_t total = 0;
    bool cancelled = false, interactive = !strcmp(op, "verify") || !strcmp(op, "enroll");
    int64_t deadline = INT64_MAX;
    for (;;) {
        if (worker_stopping && !cancelled) { shutdown(fd, SHUT_WR); cancelled = true; deadline = milliseconds() + 15000; }
        if (milliseconds() >= deadline) break;
        struct pollfd p[2] = {{.fd = fd, .events = POLLIN},
                              {.fd = cancelled || !interactive ? -1 : STDIN_FILENO, .events = POLLIN}};
        int ready = poll(p, 2, 100);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || (p[0].revents & (POLLERR | POLLNVAL))) break;
        if (p[0].revents & (POLLIN | POLLHUP)) {
            char buffer[1024];
            ssize_t count = read(fd, buffer, sizeof(buffer));
            if (!count) {
                if (!cancelled && (!strncmp(received, "UFF1 result ", 12) || strstr(received, "\nUFF1 result ")))
                    ret = 0;
                break;
            }
            if (count < 0 && errno == EINTR) continue;
            if ((size_t)count > sizeof(received) - 1 - total) break;
            memcpy(received + total, buffer, (size_t)count);
            total += (size_t)count;
            if (fwrite(buffer, 1, (size_t)count, records) != (size_t)count || fflush(records)) break;
        }
        if (p[1].revents & (POLLIN | POLLHUP)) {
            uint8_t buffer[256];
            ssize_t count = read(STDIN_FILENO, buffer, sizeof(buffer));
            if (count < 0 && errno == EINTR) continue;
            if (count <= 0) { shutdown(fd, SHUT_WR); cancelled = true; deadline = milliseconds() + 15000; }
            else {
                int failed = resident_write(fd, buffer, (size_t)count);
                explicit_bzero(buffer, sizeof(buffer));
                if (failed) break;
            }
        }
    }
done:
    shutdown(fd, SHUT_RDWR);
    close(fd);
    return ret;
}

/* The tail's copy of the app, which this worker loads into QTEE. */
static bool firmware_ok(const char *path)
{
    int fw = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    struct stat st;
    if (fw < 0) return false;
    bool bad = fstat(fw, &st) || !S_ISREG(st.st_mode) || st.st_uid || (st.st_mode & 022) || !st.st_size;
    close(fw);
    return !bad;
}

int main(int argc, char **argv)
{
    bool deleting = argc == 4 && !strcmp(argv[1], "delete");
    bool serving = argc == 3 && !strcmp(argv[1], "serve");
    if (geteuid() != 0 || (argc != 3 && !deleting)) return 2;
    const char *op = argv[1];
    if (strcmp(op, "probe") && strcmp(op, "open") && strcmp(op, "list") &&
        strcmp(op, "enroll") && strcmp(op, "verify") && !deleting && !serving) return 2;
    if (prctl(PR_SET_DUMPABLE, 0) || !firmware_ok(argv[2])) return 2;
    uint32_t identifier = 0;
    if (deleting) {
        char *end; errno = 0;
        unsigned long v = strtoul(argv[3], &end, 10);
        if (errno || *end || !v || v > UINT32_MAX || argv[3][0] == '0') return 2;
        identifier = (uint32_t)v;
    }
    signal(SIGPIPE, SIG_IGN);
    struct sigaction stop = {.sa_handler = stop_worker};
    sigemptyset(&stop.sa_mask);
    sigaction(SIGTERM, &stop, NULL); sigaction(SIGINT, &stop, NULL); sigaction(SIGHUP, &stop, NULL);
    if (serving) return resident_serve(argv[2]);

    int fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
    if (fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    FILE *records = fdopen(fd, "w");
    if (!records) { close(fd); return 2; }
    int status;
    int resident = strcmp(op, "probe") && strcmp(op, "open") ? resident_connect() : -1;
    if (resident >= 0) {
        status = resident_client(resident, op, deleting ? argv[3] : NULL, records);
    } else {
        /* No resident session: this attempt opens its own. */
        struct g5 g = {.fp = -1};
        status = operate(&g, true, op, identifier, records, argv[2]);
    }
    if (fclose(records)) status = 1;
    return status ? 1 : 0;
}
