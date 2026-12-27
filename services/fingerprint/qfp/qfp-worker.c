/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm 3D Sonic QFS4008 (fp_qcom_v1) worker behind the shared fingerprint
 * helper: UFF1 and UFW1 records on the inherited stdout, commands on stdin.
 *
 * Uses upstream qcomtee (/dev/tee0) and /dev/tee_fp. Serves only Legacy FS
 * (0x0a) for read-only calibration and isolated Linux templates (and 0x0b time
 * only if goodix-secure-storage is not active). Borrows keymaster64 (never
 * unloads it) for the fingerprint wrapped key during enrollment.
 *
 * Keeps the sensor warm across verification misses (Warm=true) over
 * /run/phonewave-fingerprint/verify.sock so retries avoid the ~1.2 s BGE
 * calibration reload. Only metadata leaves this process.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <linux/tee_fp.h>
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
#include <time.h>
#include <unistd.h>

#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include "qfp-protocol.h"
#include "qfp-files.h"
#include "../goodix/keymaster-shared-secret.h"
#include "../goodix/keymaster-wrapped-key.h"
#include "../goodix/keymaster-qti.h"
#include "../goodix/shared-gpfs.h"

#define QFP_WARM_DIRECTORY "/run/phonewave-fingerprint"
#define QFP_WARM_SOCKET QFP_WARM_DIRECTORY "/verify.sock"
#define QFP_WARM_MS 5000
#define QFP_TIME_SERVICE_ID 0x0bu
#define QFP_TIME_BUF_LEN (20u * 1024u)
#define QFP_CAPTURE_MAX_TAKES 3u
#define QFP_CAPTURE_RETRY_US 40000u

#define GOODIX_NATIVE_GROUP QFP_USER_ID_NUM

static volatile sig_atomic_t worker_stopping;
static int worker_control_fd = STDIN_FILENO;
static int worker_hat_fd = -1;

static void stop_worker(int signal_number)
{
    (void)signal_number;
    worker_stopping = 1;
}

#include "../goodix/goodix-authorization.h"

static struct qcomtee_param p_in(void *p, size_t n)
{
    return (struct qcomtee_param){.attr = QCOMTEE_UBUF_INPUT, .ubuf = {p, n}};
}
static struct qcomtee_param p_out(void *p, size_t n)
{
    return (struct qcomtee_param){.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {p, n}};
}
static struct qcomtee_param p_obj(struct qcomtee_object *p)
{
    return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_INPUT, .object = p};
}
static struct qcomtee_param p_newobj(void)
{
    return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_OUTPUT};
}

static int tee_call(int fd, unsigned long op, ...)
{
    va_list ap;
    va_start(ap, op);
    void *p = va_arg(ap, void *);
    va_end(ap);
    int old;
    pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old);
    int ret = ioctl(fd, op, p), saved = errno;
    pthread_setcanceltype(old, NULL);
    errno = saved;
    return ret;
}

static int invoke(struct qcomtee_object *o, const char *name, uint32_t op,
                  struct qcomtee_param *p, int count)
{
    qcomtee_result_t result = UINT32_MAX;
    int ret = qcomtee_object_invoke(o, op, p, count, &result);
    if (ret || result)
        fprintf(stderr, "QFP %s: transport=%d service=%d\n", name, ret, (int32_t)result);
    return ret ? -1 : (int32_t)result;
}

static int64_t milliseconds(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return -1;
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static uint64_t req_timestamp_ms(void)
{
    int64_t ms = milliseconds();
    return ms > 0 ? (uint64_t)ms : 1u;
}

/* Fallback 0x0b time listener when goodix-secure-storage is not running. */
static int handle_time(uint8_t *b, size_t size)
{
    if (size < 44) return 2;
    uint32_t cmd = qfp_get_le32(b);
    memset(b, 0, size);
    qfp_put_le32(b, cmd);
    struct timespec ts = {0, 0};
    clock_gettime(CLOCK_REALTIME, &ts);
    if (cmd == 0x302u || cmd == 0x305u) {
        qfp_put_le32(b + 4, (uint32_t)ts.tv_sec);
        qfp_put_le32(b + 8, (uint32_t)ts.tv_nsec);
        qfp_put_le32(b + 12, 0);
    } else if (cmd == 0x303u) {
        struct tm gm;
        gmtime_r(&ts.tv_sec, &gm);
        int32_t f[9] = { gm.tm_sec, gm.tm_min, gm.tm_hour, gm.tm_mday,
                         gm.tm_mon, gm.tm_year, gm.tm_wday, gm.tm_yday, gm.tm_isdst };
        for (unsigned i = 0; i < 9; i++)
            qfp_put_le32(b + 4 + i * 4, (uint32_t)f[i]);
        qfp_put_le32(b + 40, 0);
    } else if (cmd == 0x304u) {
        uint64_t ms = (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)ts.tv_nsec / 1000000ULL;
        qfp_put_le64(b + 4, ms);
    } else if (cmd == 0x306u) {
        qfp_put_le32(b + 4, 0);
    } else {
        qfp_put_le32(b + 4, (uint32_t)-1);
    }
    return 0;
}

struct qfp_device;

struct qfp_listener {
    struct qcomtee_object callback;
    struct qcomtee_object *memory;
    struct qfp_fs *fs;
    size_t size;
    uint32_t id;
    uint32_t is64;
};

static qcomtee_result_t listener_dispatch(struct qcomtee_object *object, qcomtee_op_t op,
                                          struct qcomtee_param *p, int n)
{
    if (op == 1 && !n) return 0;
    if (op || n != 6 || p[0].attr != QCOMTEE_UBUF_OUTPUT ||
        p[1].attr != QCOMTEE_UBUF_OUTPUT || p[1].ubuf.size < 4)
        return 2;
    for (int i = 2; i < 6; i++)
        if (p[i].attr != QCOMTEE_OBJREF_OUTPUT) return 2;

    struct qfp_listener *l = container_of(object, struct qfp_listener, callback);
    void *mem = qcomtee_memory_object_addr(l->memory);
    int ret = 2;
    if (l->id == FILE_SERVICE_ID)
        ret = qfp_fs_dispatch(l->fs, mem, l->size);
    else if (l->id == QFP_TIME_SERVICE_ID)
        ret = handle_time(mem, l->size);

    p[0].ubuf.addr = NULL;
    p[0].ubuf.size = 0;
    l->is64 = 1;
    p[1].ubuf.addr = &l->is64;
    p[1].ubuf.size = 4;
    for (int i = 2; i < 6; i++) p[i].object = NULL;
    return ret ? 2 : 0;
}

static int listener_supported(qcomtee_op_t op)
{
    return op <= 1 || op == QCOMTEE_OBJREF_OP_RELEASE;
}

static void listener_release(struct qcomtee_object *o)
{
    struct qfp_listener *l = container_of(o, struct qfp_listener, callback);
    if (l->memory) {
        explicit_bzero(qcomtee_memory_object_addr(l->memory), l->size);
        qcomtee_memory_object_release(l->memory);
    }
    free(l);
}

static void listener_error(struct qcomtee_object *o, int e)
{
    (void)o;
    if (e) fprintf(stderr, "QFP listener callback error=%d\n", e);
}

static struct qcomtee_object_ops listener_ops = {
    .release = listener_release,
    .dispatch = listener_dispatch,
    .error = listener_error,
    .supported = listener_supported,
};

static void *listener_worker(void *root)
{
    for (;;) {
        pthread_testcancel();
        if (qcomtee_object_process_one(root)) break;
    }
    return NULL;
}

struct qfp_device {
    struct qcomtee_object *root, *env, *loader, *app, *registration;
    struct qfp_listener *listeners[2];
    struct qfp_fs fs;
    pthread_t thread;
    int control;
    bool thread_started, powered, framework_open, cleanup_ok;
    uint32_t ids[QFP_MAX_FINGERS];
    uint32_t count;
};

static int private_directory(const char *path)
{
    if (mkdir(path, 0700) && errno != EEXIST) return -1;
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    struct stat st;
    if (fd >= 0 && (fstat(fd, &st) || st.st_uid || (st.st_mode & 077))) {
        close(fd);
        errno = EACCES;
        return -1;
    }
    return fd;
}

static int listeners_start(struct qfp_device *d)
{
    d->fs.cal_dir = open(QFP_CALIBRATION_DIR, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    d->fs.tpl_dir = private_directory(QFP_TEMPLATE_DIR);
    if (d->fs.cal_dir < 0 || d->fs.tpl_dir < 0) {
        perror("QFP fingerprint state");
        return -1;
    }
    uint32_t reg_id = 87;
    struct qcomtee_param args[] = {p_in(&reg_id, 4), p_newobj()};
    if (invoke(d->env, "open IRegisterListenerCBO", 0, args, 2)) return -1;
    d->registration = args[1].object;

    int err = pthread_create(&d->thread, NULL, listener_worker, d->root);
    if (err) { errno = err; perror("QFP listener thread"); return -1; }
    d->thread_started = true;

    const struct { uint32_t id; size_t size; bool required; } defs[2] = {
        { FILE_SERVICE_ID, FILE_SERVICE_BUF_LEN, true },
        { QFP_TIME_SERVICE_ID, QFP_TIME_BUF_LEN, false },
    };
    int count = shared_gpfs_active() ? 1 : 2;
    for (int i = 0; i < count; i++) {
        struct qfp_listener *l = calloc(1, sizeof(*l));
        if (!l) return -1;
        l->id = defs[i].id;
        l->size = defs[i].size;
        l->fs = &d->fs;
        if (qcomtee_object_cb_init(&l->callback, &listener_ops, d->root)) {
            free(l);
            return -1;
        }
        d->listeners[i] = l;
        if (qcomtee_memory_object_alloc(l->size, d->root, &l->memory)) return -1;
        memset(qcomtee_memory_object_addr(l->memory), 0, l->size);
        qcomtee_object_refs_inc(&l->callback);
        struct qcomtee_param reg[] = {p_in(&l->id, 4), p_obj(&l->callback), p_obj(l->memory)};
        qcomtee_result_t status = UINT32_MAX;
        int r = qcomtee_object_invoke(d->registration, 0, reg, 3, &status);
        if (r) qcomtee_object_refs_dec(&l->callback);
        if (r || status) {
            fprintf(stderr, "QFP register listener %#x: transport=%d service=%d\n",
                    l->id, r, (int32_t)status);
            if (defs[i].required) return -1;
        }
    }
    return 0;
}

static void listeners_stop(struct qfp_device *d)
{
    if (d->registration) {
        qcomtee_object_refs_dec(d->registration);
        d->registration = NULL;
    }
    if (d->thread_started) {
        pthread_cancel(d->thread);
        pthread_join(d->thread, NULL);
        d->thread_started = false;
    }
    for (int i = 0; i < 2; i++) {
        if (d->listeners[i]) {
            qcomtee_object_refs_dec(&d->listeners[i]->callback);
            d->listeners[i] = NULL;
        }
    }
    qfp_fs_destroy(&d->fs);
}

static int qfp_send_cmd(struct qcomtee_object *app, const char *label,
                        const void *req, size_t req_len,
                        void *rsp, size_t rsp_len)
{
    uint8_t *req_out = calloc(1, req_len);
    if (!req_out) return -ENOMEM;
    uint32_t offsets[4] = {0}, is64 = 1;
    memset(rsp, 0, rsp_len);
    struct qcomtee_param p[] = {
        p_in((void *)req, req_len), p_in(rsp, rsp_len),
        p_in(offsets, sizeof(offsets)), p_in(&is64, sizeof(is64)),
        p_out(req_out, req_len), p_out(rsp, rsp_len),
        p_obj(NULL), p_obj(NULL), p_obj(NULL), p_obj(NULL),
    };
    int ret = invoke(app, label, 0, p, 10);
    if (!ret && p[5].ubuf.size != rsp_len) ret = -EPROTO;
    explicit_bzero(req_out, req_len);
    free(req_out);
    return ret;
}

static int keymaster_exchange(void *context, const void *request, size_t request_size,
                              void *response, size_t *response_size)
{
    unsigned char request_out[KEYMASTER_REQUEST_CAPACITY] = {0};
    uint32_t offsets[4] = {0}, is64 = 1;
    if (request_size > sizeof(request_out) || *response_size > KEYMASTER_REPLY_CAPACITY)
        return -EMSGSIZE;
    struct qcomtee_param p[] = {
        p_in((void *)request, request_size), p_in(response, *response_size),
        p_in(offsets, sizeof(offsets)), p_in(&is64, sizeof(is64)),
        p_out(request_out, request_size), p_out(response, *response_size),
        p_obj(NULL), p_obj(NULL), p_obj(NULL), p_obj(NULL),
    };
    int ret = invoke(context, "Keymaster command", 0, p, 10);
    *response_size = p[5].ubuf.size;
    explicit_bzero(request_out, sizeof(request_out));
    return ret;
}

static struct qcomtee_object *borrow_keymaster(struct qcomtee_object *loader)
{
    char name[] = "keymaster64";
    uint32_t arch = 0;
    struct qcomtee_param find[] = {p_in(name, sizeof(name) - 1), p_out(&arch, 4), p_newobj()};
    if (invoke(loader, "lookup keymaster64", 2, find, 3)) return NULL;
    struct qcomtee_object *app = find[2].object;
    if (arch == 2) return app;
    fprintf(stderr, "QFP expected ELF64 keymaster64, got arch=%u\n", arch);
    qcomtee_object_refs_dec(app);
    return NULL;
}

static int auth_key_setup(struct qfp_device *d)
{
    struct qcomtee_object *km = borrow_keymaster(d->loader);
    if (!km) return -EIO;
    uint8_t reply[KEYMASTER_WRAPPED_KEY_SIZE] = {0};
    uint8_t req[QFP_SET_KEY_REQ_SIZE] = {0};
    uint8_t rsp[QFP_SET_KEY_RSP_SIZE] = {0};
    struct keymaster_agreement_result agreement = {0};

    int ret = keymaster_shared_secret_agree_single_tee(keymaster_exchange, km, &agreement);
    if (ret == -EPROTO && !agreement.exchange_status && agreement.stage &&
        !strcmp(agreement.stage, "check readiness")) {
        ret = keymaster_qti_shared_secret(keymaster_exchange, km);
    }
    if (ret) {
        fprintf(stderr, "QFP keymaster agreement failed: ret=%d stage=%s km=%d\n",
                ret, agreement.stage ? agreement.stage : "", agreement.keymint_status);
        goto done;
    }

    struct keymaster_wrapped_key_result wrapped = {0};
    ret = keymaster_fingerprint_wrapped_key(keymaster_exchange, km, reply, &wrapped);
    if (ret || wrapped.length == 0 || wrapped.length > QFP_ENCAP_KEY_MAX ||
        wrapped.offset + wrapped.length > sizeof(reply)) {
        fprintf(stderr, "QFP wrapped key failed: ret=%d status=%d len=%u\n",
                ret, wrapped.status, wrapped.length);
        ret = -EIO;
        goto done;
    }

    ret = qfp_build_set_encap_key(req, QFP_VER_SET_ENCAPSULATED_KEY,
                                  reply + wrapped.offset, wrapped.length, req_timestamp_ms());
    if (!ret)
        ret = qfp_send_cmd(d->app, "setEncapsulatedKeyVer", req, sizeof(req), rsp, sizeof(rsp));
    if (!ret && qfp_get_le32s(rsp) != QFP_STATUS_OK) {
        fprintf(stderr, "QFP setEncapsulatedKeyVer status=%d\n", qfp_get_le32s(rsp));
        ret = -EIO;
    }

done:
    explicit_bzero(reply, sizeof(reply));
    explicit_bzero(req, sizeof(req));
    /* Borrowed via lookup: never unload keymaster64. */
    qcomtee_object_refs_dec(km);
    return ret;
}

static struct qcomtee_object *load_ta(struct qcomtee_object *root,
                                      struct qcomtee_object *loader,
                                      int fd, size_t size)
{
    struct qcomtee_object *mem = NULL, *app = NULL;
    size_t offset = 0;
    if (qcomtee_memory_object_alloc(size, root, &mem)) return NULL;
    uint8_t *bytes = qcomtee_memory_object_addr(mem);
    while (offset < size) {
        ssize_t n = pread(fd, bytes + offset, size - offset, (off_t)offset);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) goto done;
        offset += (size_t)n;
    }
    if (memcmp(bytes, "\177ELF\002\001", 6)) goto done;
    char name[] = QFP_TA_NAME;
    struct qcomtee_param p[] = {p_in(name, sizeof(name) - 1), p_obj(mem), p_newobj()};
    if (!invoke(loader, "load fp_qcom_v1", 0, p, 3)) app = p[2].object;
done:
    qcomtee_memory_object_release(mem);
    return app;
}

static bool contains_id(const uint32_t *ids, uint32_t count, uint32_t id)
{
    for (uint32_t i = 0; i < count; i++)
        if (ids[i] == id) return true;
    return false;
}

static int list_templates(struct qfp_device *d)
{
    uint8_t req[QFP_RETRIEVE_ENROLLEE_REQ_SIZE];
    uint8_t rsp[QFP_RETRIEVE_ENROLLEE_RSP_SIZE];
    if (qfp_build_retrieve_enrollee(req, QFP_VER_RETRIEVE_ENROLLEE,
                                    QFP_USER_ID_STR, req_timestamp_ms()))
        return -EINVAL;
    int ret = qfp_send_cmd(d->app, "retrieveEnrolleeVer", req, sizeof(req), rsp, sizeof(rsp));
    if (ret) return -EIO;
    uint32_t ids[QFP_MAX_FINGERS] = {0}, count = 0;
    ret = qfp_parse_retrieve_enrollee_rsp(rsp, sizeof(rsp), ids, &count);
    if (ret) {
        fprintf(stderr, "QFP retrieveEnrolleeVer failed: status=%d count=%u\n",
                qfp_get_le32s(rsp), rsp[0x88]);
        return ret;
    }
    memcpy(d->ids, ids, sizeof(ids));
    d->count = count;
    return 0;
}

static int framework_open(struct qfp_device *d)
{
    uint8_t req[QFP_OPEN_FRAMEWORK_REQ_SIZE];
    uint8_t rsp[QFP_OPEN_FRAMEWORK_RSP_SIZE];
    uint32_t ver = QFP_VER_OPEN_FRAMEWORK, stage = 1, retry_in = 0;

    for (unsigned attempt = 0; attempt < 24 && !worker_stopping; attempt++) {
        qfp_build_open_framework(req, ver, stage, retry_in, req_timestamp_ms());
        if (qfp_send_cmd(d->app, "openFrameworkVer", req, sizeof(req), rsp, sizeof(rsp)))
            return -EIO;
        struct qfp_open_rsp parsed;
        if (qfp_parse_open_framework_rsp(rsp, sizeof(rsp), &parsed)) return -EPROTO;
        if (parsed.status != QFP_STATUS_OK && parsed.version && parsed.version != ver) {
            ver = parsed.version;
            continue;
        }
        if (parsed.status != QFP_STATUS_OK) {
            fprintf(stderr, "QFP openFrameworkVer stage=%u status=%d\n", stage, parsed.status);
            return -EIO;
        }
        if (parsed.next_stage == 0 || parsed.next_stage == 5) {
            d->framework_open = true;
            return 0;
        }
        if (parsed.next_stage == stage) {
            retry_in = parsed.retry_count;
            usleep(20000);
        } else {
            stage = parsed.next_stage;
            retry_in = 0;
        }
    }
    return worker_stopping ? -ECANCELED : -ETIMEDOUT;
}

static int device_open_and_init(struct qfp_device *d, const char *firmware)
{
    int64_t start = milliseconds();
    int fd = open(firmware, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_uid ||
        (st.st_mode & 022) || st.st_size < 64 || st.st_size > 32 * 1024 * 1024) {
        if (fd >= 0) close(fd);
        return -EACCES;
    }

    int ret = -EIO;
    d->root = qcomtee_object_root_init("/dev/tee0", tee_call, NULL, NULL);
    if (!d->root) { ret = -ENODEV; goto done; }

    uint32_t uid = geteuid();
    unsigned char credentials[] = {
        0xa2, 1, 0x1a, (uint8_t)(uid >> 24), (uint8_t)(uid >> 16),
        (uint8_t)(uid >> 8), (uint8_t)uid, 3, 0x6a,
        'q', 'f', 'p', '-', 'w', 'o', 'r', 'k', 'e', 'r'
    };
    struct qcomtee_param reg[] = {p_in(credentials, sizeof(credentials)), p_newobj()};
    if (invoke(d->root, "registerLegacy", 1, reg, 2)) { ret = -EACCES; goto done; }
    d->env = reg[1].object;

    uint32_t loader_id = 122;
    struct qcomtee_param open_args[] = {p_in(&loader_id, 4), p_newobj()};
    if (invoke(d->env, "open IQSEEComCompatAppLoader", 0, open_args, 2)) goto done;
    d->loader = open_args[1].object;

    /* A warm worker that just timed out may still be unloading fp_qcom_v1. */
    for (int tries = 0;; tries++) {
        char name[] = QFP_TA_NAME;
        uint32_t arch = 0;
        struct qcomtee_param find[] = {p_in(name, sizeof(name) - 1), p_out(&arch, 4), p_newobj()};
        qcomtee_result_t svc = UINT32_MAX;
        int r = qcomtee_object_invoke(d->loader, 2, find, 3, &svc);
        if (r) goto done;
        if ((int32_t)svc == 23) break;
        if (svc) goto done;
        qcomtee_object_refs_dec(find[2].object);
        if (tries == 20 || worker_stopping) { ret = -EBUSY; goto done; }
        usleep(50000);
    }

    d->control = open("/dev/tee_fp", O_RDWR | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    struct stat node;
    struct tee_fp_state state;
    if (d->control < 0 || fstat(d->control, &node) || !S_ISCHR(node.st_mode) || node.st_uid ||
        (node.st_mode & 077) || ioctl(d->control, TEE_FP_IOC_GET_STATE, &state) ||
        state.version != 1 || state.powered) {
        ret = -EACCES;
        goto done;
    }

    if (listeners_start(d)) goto done;
    d->app = load_ta(d->root, d->loader, fd, (size_t)st.st_size);
    if (!d->app) goto done;

    if (ioctl(d->control, TEE_FP_IOC_ENABLE_POWER)) goto done;
    d->powered = true;
    if (ioctl(d->control, TEE_FP_IOC_GET_STATE, &state) || state.version != 1 || !state.powered)
        goto done;

    ret = framework_open(d);
    if (ret) goto done;

    /* Verify ASIC communication. */
    {
        uint8_t req[QFP_CHECK_ASIC_REQ_SIZE], rsp[QFP_CHECK_ASIC_RSP_SIZE];
        qfp_build_check_asic(req, QFP_VER_CHECK_ASIC_STATUS, req_timestamp_ms());
        if (qfp_send_cmd(d->app, "checkAsicStatusVer", req, sizeof(req), rsp, sizeof(rsp))) {
            ret = -EIO;
            goto done;
        }
        int32_t status = -1, asic = -1;
        if (qfp_parse_check_asic_rsp(rsp, sizeof(rsp), &status, &asic) || status != 0 || asic != 0) {
            fprintf(stderr, "QFP checkAsicStatusVer failed: status=%d asic=%d\n", status, asic);
            ret = -EIO;
            goto done;
        }
    }

    /* Point TA template storage at Linux's isolated user 941003 directory. */
    {
        uint8_t req[QFP_SET_STORAGE_REQ_SIZE], rsp[QFP_SET_STORAGE_RSP_SIZE];
        if (qfp_build_set_storage(req, QFP_VER_SET_ACTIVE_STORAGE_PATH,
                                  QFP_USER_ID_STR, QFP_TEMPLATE_DIR, req_timestamp_ms()) ||
            qfp_send_cmd(d->app, "setActiveStoragePathVer", req, sizeof(req), rsp, sizeof(rsp))) {
            ret = -EIO;
            goto done;
        }
        int32_t status = qfp_get_le32s(rsp);
        if (!qfp_storage_status_ok(status)) {
            fprintf(stderr, "QFP setActiveStoragePathVer failed: status=%d\n", status);
            ret = -EIO;
            goto done;
        }
    }

    ret = list_templates(d);
    if (!ret) {
        fprintf(stderr, "QFP sensor ready ms=%" PRId64 " templates=%u\n",
                milliseconds() - start, d->count);
    }

done:
    close(fd);
    return worker_stopping ? -ECANCELED : ret;
}

static int device_close(struct qfp_device *d)
{
    int status = 0;
    if (d->app) {
        if (d->framework_open) {
            uint8_t req[QFP_CLOSE_FRAMEWORK_REQ_SIZE], rsp[QFP_CLOSE_FRAMEWORK_RSP_SIZE];
            qfp_build_close_framework(req, QFP_VER_CLOSE_FRAMEWORK, req_timestamp_ms());
            if (qfp_send_cmd(d->app, "closeFrameworkVer", req, sizeof(req), rsp, sizeof(rsp)) ||
                qfp_get_le32s(rsp) != QFP_STATUS_OK)
                status = 1;
            d->framework_open = false;
        }
        if (invoke(d->app, "unload fp_qcom_v1", 2, NULL, 0)) status = 1;
        qcomtee_object_refs_dec(d->app);
        d->app = NULL;
    }
    if (d->control >= 0) {
        struct tee_fp_state state;
        if (d->powered && ioctl(d->control, TEE_FP_IOC_DISABLE_POWER)) status = 1;
        if (ioctl(d->control, TEE_FP_IOC_GET_STATE, &state) || state.version != 1 || state.powered)
            status = 1;
        close(d->control);
        d->control = -1;
        d->powered = false;
    }
    listeners_stop(d);
    if (d->loader) { qcomtee_object_refs_dec(d->loader); d->loader = NULL; }
    if (d->env) { qcomtee_object_refs_dec(d->env); d->env = NULL; }
    if (d->root) { qcomtee_object_refs_dec(d->root); d->root = NULL; }
    d->cleanup_ok = !status;
    return status;
}

static int read_control(char *line, size_t capacity, int timeout_ms)
{
    int64_t now = milliseconds();
    if (now < 0) return -EIO;
    int64_t deadline = now + timeout_ms;
    size_t used = 0;
    while (!worker_stopping && used + 1 < capacity) {
        now = milliseconds();
        if (now < 0) return -EIO;
        if (now >= deadline) return -ETIMEDOUT;
        int wait = (int)(deadline - now);
        if (wait > 1000) wait = 1000;
        struct pollfd p = {.fd = worker_control_fd, .events = POLLIN};
        int ready = poll(&p, 1, wait);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0) return -errno;
        if (!ready) continue;
        if (p.revents & (POLLERR | POLLNVAL)) return -EIO;
        if (p.revents & (POLLIN | POLLHUP)) {
            char c;
            ssize_t n = read(worker_control_fd, &c, 1);
            if (n < 0 && errno == EINTR) continue;
            if (n != 1) return -ECANCELED;
            if (c == '\n') { line[used] = 0; return 0; }
            if (c < ' ' || c > '~') return -EPROTO;
            line[used++] = c;
        }
    }
    return worker_stopping ? -ECANCELED : -EMSGSIZE;
}

static int read_hat_from_fd(uint8_t token[QFP_HAT_WIRE_SIZE])
{
    int fd = worker_hat_fd;
    if (fd < 0) {
        char line[16];
        int ret = read_control(line, sizeof(line), 30000);
        if (ret) return ret;
        if (strcmp(line, "hat")) return -ENOKEY;
        fd = worker_control_fd;
    }
    int64_t deadline = milliseconds() + 30000;
    size_t used = 0;
    while (used < QFP_HAT_WIRE_SIZE && !worker_stopping) {
        int64_t rem = deadline - milliseconds();
        if (rem <= 0) return -ETIMEDOUT;
        struct pollfd p = {.fd = fd, .events = POLLIN};
        int ready = poll(&p, 1, rem > 1000 ? 1000 : (int)rem);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || (p.revents & (POLLERR | POLLNVAL))) return -EIO;
        if (!ready) continue;
        ssize_t n = read(fd, token + used, QFP_HAT_WIRE_SIZE - used);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -ENOKEY;
        used += (size_t)n;
    }
    return worker_stopping ? -ECANCELED : 0;
}

static int emit(FILE *records, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int n = vfprintf(records, fmt, ap);
    va_end(ap);
    return (n < 0 || fflush(records)) ? -EPIPE : 0;
}

static bool warm_directory(void)
{
    struct stat dir;
    return !lstat(QFP_WARM_DIRECTORY, &dir) && S_ISDIR(dir.st_mode) &&
           !dir.st_uid && !(dir.st_mode & 077);
}

static bool warm_present(void)
{
    struct stat node;
    return warm_directory() && !lstat(QFP_WARM_SOCKET, &node) &&
           S_ISSOCK(node.st_mode) && !node.st_uid;
}

static int worker_passive(void)
{
    struct stat driver, node;
    if (stat("/sys/bus/platform/drivers/tee-fp", &driver) || !S_ISDIR(driver.st_mode))
        return 1;
    int fd = open("/dev/tee_fp", O_RDWR | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0) return (errno == EBUSY && warm_present()) ? 0 : 1;
    struct tee_fp_state state;
    int bad = fstat(fd, &node) || !S_ISCHR(node.st_mode) || node.st_uid ||
              (node.st_mode & 077) || ioctl(fd, TEE_FP_IOC_GET_STATE, &state) ||
              state.version != 1 || (state.powered && !warm_present());
    close(fd);
    return bad ? 1 : 0;
}

static int worker_rest(FILE *records)
{
    if (!warm_directory()) return -EACCES;
    int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (listener < 0) return -errno;
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    memcpy(addr.sun_path, QFP_WARM_SOCKET, sizeof(QFP_WARM_SOCKET));
    unlink(QFP_WARM_SOCKET);
    mode_t mask = umask(077);
    int ret = (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || listen(listener, 1))
              ? -errno : 0;
    umask(mask);

    if (!ret) ret = emit(records, "UFW1 resting\n");
    int bridge = -1;
    int64_t deadline = milliseconds() + QFP_WARM_MS;
    while (!ret && bridge < 0) {
        int64_t now = milliseconds();
        if (worker_stopping) ret = -ECANCELED;
        else if (now < 0 || now >= deadline) ret = -ETIMEDOUT;
        if (ret) break;
        struct pollfd p = {.fd = listener, .events = POLLIN};
        int wait = (deadline - now > 1000) ? 1000 : (int)(deadline - now);
        int ready = poll(&p, 1, wait);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0) { ret = -errno; break; }
        if (ready > 0 && (p.revents & POLLIN)) {
            bridge = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
            struct ucred peer;
            socklen_t sz = sizeof(peer);
            if (bridge >= 0 && (getsockopt(bridge, SOL_SOCKET, SO_PEERCRED, &peer, &sz) ||
                                sz != sizeof(peer) || peer.uid)) {
                close(bridge);
                bridge = -1;
            }
        }
    }
    unlink(QFP_WARM_SOCKET);
    close(listener);
    if (!ret && (dup2(bridge, fileno(records)) < 0 || dup2(bridge, worker_control_fd) < 0))
        ret = -errno;
    if (bridge >= 0) close(bridge);
    clearerr(records);
    if (!ret)
        fprintf(stderr, "QFP worker warm for next attempt after %" PRId64 " ms\n",
                milliseconds() - deadline + QFP_WARM_MS);
    return ret;
}

static int do_verify_attempt(struct qfp_device *d, FILE *records,
                             uint32_t *code_out, uint32_t *id_out, bool *resting_out)
{
    *resting_out = false;
    *code_out = 1;
    *id_out = 0;
    if (d->count == 0) return -ENODATA;

    int ret = emit(records, "UFW1 prepared\n");
    if (ret) return ret;

    char cmd[16];
    ret = read_control(cmd, sizeof(cmd), 120000);
    if (ret) return ret;
    if (!strcmp(cmd, "rest")) { *resting_out = true; return -ECANCELED; }
    if (strcmp(cmd, "capture")) return -ECANCELED;

    int64_t t0 = milliseconds();
    uint8_t req[QFP_IDENTIFY_CAPTURE_REQ_SIZE];
    uint8_t rsp[QFP_IDENTIFY_CAPTURE_RSP_SIZE];
    struct qfp_identify_rsp parsed = {0};

    for (unsigned take = 0; take < QFP_CAPTURE_MAX_TAKES && !worker_stopping; take++) {
        if (qfp_build_identify_capture(req, QFP_VER_IDENTIFY_CAPTURE,
                                       QFP_USER_ID_STR, req_timestamp_ms()))
            return -EINVAL;
        ret = qfp_send_cmd(d->app, "identifyCaptureVer", req, sizeof(req), rsp, sizeof(rsp));
        if (!ret)
            ret = qfp_parse_identify_capture_rsp(rsp, sizeof(rsp), QFP_USER_ID_STR, &parsed);
        /* Response buffer carries an auth token at +0x3a0: always scrub it. */
        explicit_bzero(rsp, sizeof(rsp));
        if (ret) return ret;
        if (parsed.outcome != QFP_IDENTIFY_RETRY || take + 1 == QFP_CAPTURE_MAX_TAKES)
            break;
        usleep(QFP_CAPTURE_RETRY_US);
    }
    if (worker_stopping) return -ECANCELED;

    uint32_t code = 3, id = 0;
    if (parsed.outcome == QFP_IDENTIFY_MATCH) {
        if (!contains_id(d->ids, d->count, parsed.finger_id)) return -EPROTO;
        code = 0;
        id = parsed.finger_id;
    } else if (parsed.outcome == QFP_IDENTIFY_NO_MATCH) {
        code = 1;
    }

    fprintf(stderr, "QFP identify match=%d outcome=%d code=%u duration_ms=%" PRId64 "\n",
            parsed.match_result, (int)parsed.outcome, code, milliseconds() - t0);

    ret = emit(records, "UFW1 captured\n");
    if (!ret) ret = emit(records, "UFW1 sample %u 0 %u 0\n", code, id);
    if (ret) return ret;

    ret = read_control(cmd, sizeof(cmd), 15000);
    if (ret) return ret;
    if (code != 0 && !strcmp(cmd, "rest")) {
        *resting_out = true;
        return -ECANCELED;
    }
    if (strcmp(cmd, "finish")) return -ECANCELED;

    *code_out = code;
    *id_out = id;
    return 0;
}

static int do_enroll(struct qfp_device *d, FILE *records, bool check_only,
                     uint32_t *id_out)
{
    *id_out = 0;
    if (d->count >= QFP_MAX_FINGERS) return -ENOSPC;

    uint32_t old_ids[QFP_MAX_FINGERS];
    uint32_t old_count = d->count;
    memcpy(old_ids, d->ids, sizeof(old_ids));

    int ret = auth_key_setup(d);
    if (ret) return ret;

    uint64_t challenge = 0;
    {
        uint8_t req[QFP_GEN_CHALLENGE_REQ_SIZE], rsp[QFP_GEN_CHALLENGE_RSP_SIZE];
        qfp_build_generate_challenge(req, QFP_VER_GENERATE_CHALLENGE, req_timestamp_ms());
        ret = qfp_send_cmd(d->app, "generateChallengeVer", req, sizeof(req), rsp, sizeof(rsp));
        if (!ret) ret = qfp_parse_generate_challenge_rsp(rsp, sizeof(rsp), &challenge);
        if (ret) return ret;
    }

    bool active = false, committed = false;
    uint8_t hat[QFP_HAT_WIRE_SIZE] = {0};
    uint8_t auth_token[QFP_AUTH_TOKEN_SIZE] = {0};

    if (worker_hat_fd < 0 && authorization_available()) {
        ret = worker_authorize(NULL, challenge, hat);
    } else {
        if (worker_hat_fd < 0)
            ret = emit(records, "UFW1 challenge %" PRIu64 "\n", challenge);
        if (!ret) ret = read_hat_from_fd(hat);
    }
    if (!ret) {
        qfp_unpack_auth_token(hat, auth_token);
        explicit_bzero(hat, sizeof(hat));
        uint8_t req[QFP_VERIFY_ENROLL_REQ_SIZE], rsp[QFP_VERIFY_ENROLL_RSP_SIZE];
        qfp_build_verify_enroll(req, QFP_VER_VERIFY_ENROLL, auth_token, req_timestamp_ms());
        explicit_bzero(auth_token, sizeof(auth_token));
        ret = qfp_send_cmd(d->app, "verifyEnrollVer", req, sizeof(req), rsp, sizeof(rsp));
        explicit_bzero(req, sizeof(req));
        if (!ret && qfp_get_le32s(rsp) != QFP_STATUS_OK) {
            fprintf(stderr, "QFP verifyEnrollVer status=%d\n", qfp_get_le32s(rsp));
            ret = -EACCES;
        }
    } else {
        explicit_bzero(hat, sizeof(hat));
    }
    if (ret) goto cleanup;

    uint32_t new_id = 0;
    {
        uint8_t req[QFP_ENROLL_BEGIN_REQ_SIZE], rsp[QFP_ENROLL_BEGIN_RSP_SIZE];
        ret = qfp_build_enroll_begin(req, QFP_VER_ENROLL_BEGIN,
                                     QFP_USER_ID_STR, req_timestamp_ms());
        if (!ret)
            ret = qfp_send_cmd(d->app, "enrollBeginVer", req, sizeof(req), rsp, sizeof(rsp));
        if (!ret) ret = qfp_parse_enroll_begin_rsp(rsp, sizeof(rsp), &new_id);
        if (!ret && contains_id(old_ids, old_count, new_id)) ret = -EPROTO;
        if (ret) goto cleanup;
        active = true;
    }

    if (check_only) goto cleanup;

    ret = emit(records, "UFW1 prepared\n");
    uint32_t last_remaining = 100, total = 0;

    for (unsigned attempt = 0; !ret && attempt < 100 && !worker_stopping; attempt++) {
        char cmd[16];
        ret = read_control(cmd, sizeof(cmd), 120000);
        if (ret || strcmp(cmd, "capture")) { if (!ret) ret = -ECANCELED; break; }

        uint8_t req[QFP_ENROLL_CAPTURE_REQ_SIZE], rsp[QFP_ENROLL_CAPTURE_RSP_SIZE];
        struct qfp_enroll_capture_rsp parsed = {0};
        for (unsigned take = 0; take < QFP_CAPTURE_MAX_TAKES && !worker_stopping; take++) {
            qfp_build_enroll_capture(req, QFP_VER_ENROLL_CAPTURE, req_timestamp_ms());
            ret = qfp_send_cmd(d->app, "enrollCaptureVer", req, sizeof(req), rsp, sizeof(rsp));
            if (!ret) ret = qfp_parse_enroll_capture_rsp(rsp, sizeof(rsp), &parsed);
            if (ret) break;
            if (parsed.outcome != QFP_ENROLL_RETRY || take + 1 == QFP_CAPTURE_MAX_TAKES)
                break;
            usleep(QFP_CAPTURE_RETRY_US);
        }
        if (ret || worker_stopping) { if (!ret) ret = -ECANCELED; break; }

        ret = emit(records, "UFW1 captured\n");
        if (ret) break;

        uint32_t code = 3, remaining = last_remaining, sample_id = 0;
        if (parsed.outcome == QFP_ENROLL_COMPLETE) {
            code = 0;
            remaining = 0;
            sample_id = new_id;
            if (!total) total = 1;
        } else if (parsed.outcome == QFP_ENROLL_CONTINUE) {
            if (parsed.remaining > last_remaining) { ret = -EPROTO; break; }
            code = 0;
            remaining = parsed.remaining;
            if (!total) total = remaining + 1;
        }

        fprintf(stderr, "QFP enroll res=%d info=%d prog=%u%% rem=%u code=%u\n",
                parsed.result, parsed.info, parsed.progress, remaining, code);

        ret = emit(records, "UFW1 sample %u %u %u %u\n", code, remaining, sample_id, total);
        if (!ret) ret = read_control(cmd, sizeof(cmd), 120000);
        if (ret || strcmp(cmd, "finish")) { if (!ret) ret = -ECANCELED; break; }

        if (code == 0 && remaining == 0) {
            if (worker_stopping) { ret = -ECANCELED; break; }
            uint8_t cm_req[QFP_ENROLL_COMMIT_REQ_SIZE], cm_rsp[QFP_ENROLL_COMMIT_RSP_SIZE];
            qfp_build_enroll_commit(cm_req, QFP_VER_ENROLL_COMMIT, req_timestamp_ms());
            ret = qfp_send_cmd(d->app, "enrollCommitVer", cm_req, sizeof(cm_req),
                               cm_rsp, sizeof(cm_rsp));
            if (!ret && !qfp_commit_status_ok(qfp_get_le32s(cm_rsp))) {
                fprintf(stderr, "QFP enrollCommitVer failed: status=%d\n", qfp_get_le32s(cm_rsp));
                ret = -EIO;
            }
            if (ret) break;
            committed = true;
            active = false;

            ret = list_templates(d);
            if (!ret && (d->count != old_count + 1 || !contains_id(d->ids, d->count, new_id)))
                ret = -EPROTO;
            for (uint32_t i = 0; !ret && i < old_count; i++)
                if (!contains_id(d->ids, d->count, old_ids[i])) ret = -EPROTO;
            if (!ret) *id_out = new_id;
            break;
        }

        last_remaining = remaining;
        ret = emit(records, "UFW1 idle\n");
        if (!ret && attempt == 99) ret = -ETIMEDOUT;
    }

cleanup:
    if (active && !committed) {
        uint8_t req[QFP_ENROLL_CANCEL_REQ_SIZE], rsp[QFP_ENROLL_CANCEL_RSP_SIZE];
        qfp_build_enroll_cancel(req, QFP_VER_ENROLL_CANCEL, req_timestamp_ms());
        if (qfp_send_cmd(d->app, "enrollCancelVer", req, sizeof(req), rsp, sizeof(rsp)))
            ret = -EIO;
    }
    if (challenge && !committed) {
        uint8_t req[QFP_REVOKE_CHALLENGE_REQ_SIZE], rsp[QFP_REVOKE_CHALLENGE_RSP_SIZE];
        qfp_build_revoke_challenge(req, QFP_VER_REVOKE_CHALLENGE, challenge, req_timestamp_ms());
        (void)qfp_send_cmd(d->app, "revokeChallengeVer", req, sizeof(req), rsp, sizeof(rsp));
    }
    return worker_stopping ? -ECANCELED : ret;
}

static int do_delete(struct qfp_device *d, uint32_t id)
{
    if (!id || !contains_id(d->ids, d->count, id)) return -ENOENT;
    uint32_t old_count = d->count;
    uint8_t req[QFP_DELETE_FINGER_REQ_SIZE], rsp[QFP_DELETE_FINGER_RSP_SIZE];
    int ret = qfp_build_delete_finger(req, QFP_VER_DELETE_FINGER,
                                      QFP_USER_ID_STR, id, req_timestamp_ms());
    if (!ret)
        ret = qfp_send_cmd(d->app, "deleteFingerVer", req, sizeof(req), rsp, sizeof(rsp));
    if (!ret && qfp_get_le32s(rsp) != QFP_STATUS_OK) {
        fprintf(stderr, "QFP deleteFingerVer status=%d\n", qfp_get_le32s(rsp));
        ret = -EIO;
    }
    if (!ret) ret = list_templates(d);
    if (!ret && (d->count + 1 != old_count || contains_id(d->ids, d->count, id)))
        ret = -EPROTO;
    return ret;
}

static int worker_run(const char *firmware, const char *operation,
                      uint32_t identifier, FILE *records)
{
    bool verify = !strcmp(operation, "verify");
    bool enroll = !strcmp(operation, "enroll");
    bool check_enroll = !strcmp(operation, "check-enroll");
    bool deleting = !strcmp(operation, "delete");
    bool listing = !strcmp(operation, "list");

    struct qfp_device d = {.control = -1};
    qfp_fs_init(&d.fs);

    uint32_t result_code = 0, result_id = 0;
    int status = device_open_and_init(&d, firmware);

    if (!status && verify) {
        while (!status) {
            status = emit(records, "UFW1 standby\n");
            if (!status) {
                char cmd[16];
                status = read_control(cmd, sizeof(cmd), 86400000);
                if (!status && strcmp(cmd, "activate")) status = -ECANCELED;
            }
            bool resting = false;
            if (!status)
                status = do_verify_attempt(&d, records, &result_code, &result_id, &resting);
            if (status != -ECANCELED || !resting || worker_stopping) break;
            status = worker_rest(records);
            if (status) fprintf(stderr, "QFP worker rest ended status=%d\n", status);
        }
    } else if (!status && (enroll || check_enroll)) {
        status = do_enroll(&d, records, check_enroll, &result_id);
    } else if (!status && deleting) {
        status = do_delete(&d, identifier);
    }

    uint32_t ids[QFP_MAX_FINGERS], count = d.count;
    memcpy(ids, d.ids, sizeof(ids));

    int cleaned = device_close(&d);
    fprintf(stderr, "QFP worker operation=%s status=%d cleanup=%d\n", operation, status, cleaned);
    if ((verify || enroll) && d.cleanup_ok) {
        if (emit(records, "UFW1 cleaned\n")) status = -EPIPE;
    }
    if (cleaned || worker_stopping) status = -EIO;
    if (!status) {
        if (listing) {
            for (uint32_t i = 0; i < count; i++)
                if (emit(records, "UFF1 item %u\n", ids[i])) { status = -EPIPE; break; }
        }
        if (!status && emit(records, "UFF1 result %u %u\n", result_code, result_id))
            status = -EPIPE;
    }
    return status ? 1 : 0;
}

static int worker_options(int *argc, char ***argv)
{
    while (*argc > 1 && !strncmp((*argv)[1], "--", 2)) {
        const char *opt = (*argv)[1];
        if (!strncmp(opt, "--project=", 10)) {
            /* Accepted for uniform helper invocation; QFP reads board config from calibration. */
        } else if (!strncmp(opt, "--hat-fd=", 9)) {
            char *end;
            errno = 0;
            long fd = strtol(opt + 9, &end, 10);
            if (errno || *end || fd < 3 || fd > INT_MAX || fcntl((int)fd, F_GETFD) < 0)
                return -1;
            worker_hat_fd = (int)fd;
        } else {
            return -1;
        }
        (*argv)[1] = (*argv)[0];
        (*argv)++;
        (*argc)--;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (worker_options(&argc, &argv)) return 2;
    bool deleting = (argc == 4 && !strcmp(argv[1], "delete"));
    if (geteuid() != 0 || (argc != 3 && !deleting)) return 2;
    const char *operation = argv[1];
    if (strcmp(operation, "probe") && strcmp(operation, "open") && strcmp(operation, "list") &&
        strcmp(operation, "check-enroll") && strcmp(operation, "enroll") &&
        strcmp(operation, "verify") && !deleting)
        return 2;

    uint32_t identifier = 0;
    if (deleting) {
        if (qfp_parse_finger_id(argv[3], strlen(argv[3]) + 1, &identifier))
            return 2;
    }
    if (prctl(PR_SET_DUMPABLE, 0)) return 2;

    /* Verify firmware artifact before touching anything. */
    int fw_fd = open(argv[2], O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    struct stat fw_st;
    if (fw_fd < 0) return 2;
    int fw_bad = fstat(fw_fd, &fw_st) || !S_ISREG(fw_st.st_mode) || fw_st.st_uid ||
                 (fw_st.st_mode & 022) || fw_st.st_size < 64 || fw_st.st_size > 32 * 1024 * 1024;
    close(fw_fd);
    if (fw_bad) return 2;

    int rec_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
    if (rec_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    FILE *records = fdopen(rec_fd, "w");
    if (!records) { close(rec_fd); return 2; }

    signal(SIGPIPE, SIG_IGN);
    struct sigaction stop = {.sa_handler = stop_worker};
    sigemptyset(&stop.sa_mask);
    sigaction(SIGTERM, &stop, NULL);
    sigaction(SIGINT, &stop, NULL);
    sigaction(SIGHUP, &stop, NULL);

    int status;
    if (!strcmp(operation, "probe") || !strcmp(operation, "open")) {
        status = worker_passive();
        if (!status && emit(records, "UFF1 result 0 0\n")) status = 1;
    } else {
        status = worker_run(argv[2], operation, identifier, records);
    }
    if (fclose(records)) status = 1;
    return status;
}
