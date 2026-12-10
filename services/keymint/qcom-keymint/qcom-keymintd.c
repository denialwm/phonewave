/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host-side Qualcomm OneKeyMint (keymaster64) proxy daemon over /dev/tee0.
 *
 * Exposes a generic kmr-wire CBOR Unix stream socket (/run/keymint/worker.sock)
 * with length-prefixed framing:
 *   Request:  uint32_le len (1..KM_MAX_REQUEST_SIZE) + raw kmr-wire PerformOpReq CBOR
 *   Response: uint32_le len (1..KM_MAX_RESPONSE_SIZE) + raw kmr-wire PerformOpRsp CBOR
 *
 * Keeps /dev/tee0 outside Android cells, enforces keymint-filter.c before every
 * QTEE invocation (protecting dual-boot slot B and RPMB), and survives client
 * restarts across once-per-boot QTEE state. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-filter.h"
#include "qcbor/qcbor_decode.h"
#include "qcbor/qcbor_encode.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define MAX_CLIENTS        4
#define IO_TIMEOUT_MS      10000
#define KEYMASTER_NOT_READY (-85)

static volatile sig_atomic_t g_stop = 0;

static void on_signal(int sig)
{
    (void)sig;
    g_stop = 1;
}

static void erase_mem(void *p, size_t n)
{
    volatile uint8_t *b = p;
    while (n--) *b++ = 0;
}

static int64_t now_ms(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return -1;
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static uint32_t get_le32(const uint8_t *p)
{
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static void put_le32(uint8_t *p, uint32_t v)
{
    p[0] = (uint8_t)(v & 0xff);
    p[1] = (uint8_t)((v >> 8) & 0xff);
    p[2] = (uint8_t)((v >> 16) & 0xff);
    p[3] = (uint8_t)((v >> 24) & 0xff);
}

static uint64_t get_le64(const uint8_t *p)
{
    return (uint64_t)get_le32(p) | ((uint64_t)get_le32(p + 4) << 32);
}

static struct qcomtee_param p_in(void *p, size_t n)
{ return (struct qcomtee_param){.attr = QCOMTEE_UBUF_INPUT, .ubuf = {p, n}}; }
static struct qcomtee_param p_out(void *p, size_t n)
{ return (struct qcomtee_param){.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {p, n}}; }
static struct qcomtee_param p_obj(void)
{ return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_INPUT, .object = NULL}; }
static struct qcomtee_param p_new(void)
{ return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_OUTPUT}; }

struct qtee_conn {
    struct qcomtee_object *root;
    struct qcomtee_object *env;
    struct qcomtee_object *loader;
    struct qcomtee_object *app;
};

static int invoke_obj(struct qcomtee_object *obj, uint32_t op, struct qcomtee_param *p,
                      unsigned count, qcomtee_result_t *svc_out)
{
    qcomtee_result_t svc = UINT32_MAX;
    int ret = qcomtee_object_invoke(obj, op, p, count, &svc);
    if (svc_out) *svc_out = svc;
    if (ret) return -EIO;
    if (svc) return -EACCES;
    return 0;
}

/* Exchange a raw kmr-wire CBOR request with OneKeyMint (adds 0x0000dead prefix
 * and strips the 8-byte little-endian response length header). */
static int qtee_exchange_cbor(struct qtee_conn *q,
                              const uint8_t *req_cbor, size_t req_len,
                              uint8_t *rsp_cbor, size_t rsp_cap, size_t *rsp_len)
{
    if (!req_cbor || !req_len || req_len > KM_MAX_REQUEST_SIZE || rsp_cap < KM_MAX_RESPONSE_SIZE) {
        return -EINVAL;
    }

    size_t wire_req_len = req_len + 4;
    uint8_t *wire_req = malloc(wire_req_len);
    uint8_t *wire_req_out = calloc(1, wire_req_len);
    uint8_t *wire_rsp = calloc(1, KM_MAX_RESPONSE_SIZE);
    if (!wire_req || !wire_req_out || !wire_rsp) {
        free(wire_req); free(wire_req_out); free(wire_rsp);
        return -ENOMEM;
    }

    wire_req[0] = 0xad; wire_req[1] = 0xde; wire_req[2] = 0x00; wire_req[3] = 0x00;
    memcpy(wire_req + 4, req_cbor, req_len);

    uint32_t offsets[4] = {0}, is64 = 1;
    struct qcomtee_param p[] = {
        p_in(wire_req, wire_req_len),
        p_in(wire_rsp, KM_MAX_RESPONSE_SIZE),
        p_in(offsets, sizeof(offsets)),
        p_in(&is64, 4),
        p_out(wire_req_out, wire_req_len),
        p_out(wire_rsp, KM_MAX_RESPONSE_SIZE),
        p_obj(), p_obj(), p_obj(), p_obj()
    };

    qcomtee_result_t svc = 0;
    int ret = invoke_obj(q->app, 0, p, 10, &svc);
    size_t raw_size = p[5].ubuf.size;
    if (ret != 0) {
        fprintf(stderr, "qcom-keymintd: qcomtee invoke failed ret=%d svc=%u\n", ret, (unsigned)svc);
    } else if (raw_size < 8 || raw_size > KM_MAX_RESPONSE_SIZE) {
        ret = -EPROTO;
    } else {
        uint64_t cbor_len = get_le64(wire_rsp);
        if (cbor_len == 0 || cbor_len > raw_size - 8 || cbor_len > rsp_cap) {
            ret = -EPROTO;
        } else {
            memcpy(rsp_cbor, wire_rsp + 8, (size_t)cbor_len);
            *rsp_len = (size_t)cbor_len;
        }
    }

    erase_mem(wire_req, wire_req_len);
    erase_mem(wire_req_out, wire_req_len);
    erase_mem(wire_rsp, KM_MAX_RESPONSE_SIZE);
    free(wire_req);
    free(wire_req_out);
    free(wire_rsp);
    return ret;
}

/* Parse the top-level error_code from a kmr-wire PerformOpResponse. */
static int parse_rsp_error_code(const uint8_t *cbor, size_t len, int32_t *err_out)
{
    QCBORDecodeContext ctx;
    QCBORDecode_Init(&ctx, (UsefulBufC){cbor, len}, QCBOR_DECODE_MODE_NORMAL);
    QCBORItem top, err;
    if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
        top.uDataType != QCBOR_TYPE_ARRAY || top.val.uCount != 2) {
        return -EPROTO;
    }
    if (QCBORDecode_GetNext(&ctx, &err) != QCBOR_SUCCESS) {
        return -EPROTO;
    }
    if (err.uDataType == QCBOR_TYPE_INT64 && err.val.int64 >= INT32_MIN && err.val.int64 <= INT32_MAX) {
        *err_out = (int32_t)err.val.int64;
        return 0;
    }
    if (err.uDataType == QCBOR_TYPE_UINT64 && err.val.uint64 <= INT32_MAX) {
        *err_out = (int32_t)err.val.uint64;
        return 0;
    }
    return -EPROTO;
}

/* Ensure single-TEE ISharedSecret is agreed without disturbing an already-agreed key. */
static int ensure_shared_secret_ready(struct qtee_conn *q)
{
    /* SecureClockGenerateTimeStamp (0x61): [0x61, [0]] */
    static const uint8_t req_clock[] = {0x82, 0x18, 0x61, 0x81, 0x00};
    uint8_t *rsp = malloc(KM_MAX_RESPONSE_SIZE);
    if (!rsp) return -ENOMEM;

    size_t rlen = 0;
    int ret = qtee_exchange_cbor(q, req_clock, sizeof(req_clock), rsp, KM_MAX_RESPONSE_SIZE, &rlen);
    int32_t km_err = 0;
    if (ret == 0) ret = parse_rsp_error_code(rsp, rlen, &km_err);
    if (ret == 0 && km_err == 0) {
        fprintf(stderr, "qcom-keymintd: shared secret already ready\n");
        erase_mem(rsp, KM_MAX_RESPONSE_SIZE);
        free(rsp);
        return 0;
    }
    if (ret != 0 || km_err != KEYMASTER_NOT_READY) {
        fprintf(stderr, "qcom-keymintd: readiness check failed ret=%d km_err=%d\n", ret, km_err);
        erase_mem(rsp, KM_MAX_RESPONSE_SIZE);
        free(rsp);
        return ret ? ret : -EIO;
    }

    /* SharedSecretGetSharedSecretParameters (0x51): [0x51, []] */
    static const uint8_t req_params[] = {0x82, 0x18, 0x51, 0x80};
    ret = qtee_exchange_cbor(q, req_params, sizeof(req_params), rsp, KM_MAX_RESPONSE_SIZE, &rlen);
    if (ret != 0 || parse_rsp_error_code(rsp, rlen, &km_err) != 0 || km_err != 0) {
        fprintf(stderr, "qcom-keymintd: get shared secret params failed ret=%d km_err=%d\n", ret, km_err);
        erase_mem(rsp, KM_MAX_RESPONSE_SIZE);
        free(rsp);
        return -EIO;
    }

    /* Decode [0, [[0x51, [[seed_bstr, nonce_bstr]]]]] */
    QCBORDecodeContext dctx;
    QCBORDecode_Init(&dctx, (UsefulBufC){rsp, rlen}, QCBOR_DECODE_MODE_NORMAL);
    QCBORItem it;
    uint8_t seed[32], nonce[32];
    size_t seed_len = 0, nonce_len = 0;
    bool ok = true;
    /* top[2], err=0, opt[1], rsp_pair[2], op=0x51, fields[1], params[2], seed, nonce */
    for (int step = 0; step < 7 && ok; step++) {
        ok = (QCBORDecode_GetNext(&dctx, &it) == QCBOR_SUCCESS);
    }
    if (ok && QCBORDecode_GetNext(&dctx, &it) == QCBOR_SUCCESS &&
        it.uDataType == QCBOR_TYPE_BYTE_STRING && it.val.string.len <= sizeof(seed)) {
        seed_len = it.val.string.len;
        if (seed_len) memcpy(seed, it.val.string.ptr, seed_len);
    } else {
        ok = false;
    }
    if (ok && QCBORDecode_GetNext(&dctx, &it) == QCBOR_SUCCESS &&
        it.uDataType == QCBOR_TYPE_BYTE_STRING && it.val.string.len == sizeof(nonce)) {
        nonce_len = it.val.string.len;
        memcpy(nonce, it.val.string.ptr, nonce_len);
    } else {
        ok = false;
    }
    if (!ok || QCBORDecode_Finish(&dctx) != QCBOR_SUCCESS) {
        fprintf(stderr, "qcom-keymintd: failed to parse 0x51 params\n");
        erase_mem(seed, sizeof(seed)); erase_mem(nonce, sizeof(nonce));
        erase_mem(rsp, KM_MAX_RESPONSE_SIZE); free(rsp);
        return -EPROTO;
    }

    /* SharedSecretComputeSharedSecret (0x52): [0x52, [[[seed, nonce]]]] */
    uint8_t req_compute[128];
    QCBOREncodeContext ectx;
    QCBOREncode_Init(&ectx, (UsefulBuf){req_compute, sizeof(req_compute)});
    QCBOREncode_OpenArray(&ectx);
    QCBOREncode_AddUInt64(&ectx, 0x52);
    QCBOREncode_OpenArray(&ectx);
    QCBOREncode_OpenArray(&ectx);
    QCBOREncode_OpenArray(&ectx);
    QCBOREncode_AddBytes(&ectx, (UsefulBufC){seed, seed_len});
    QCBOREncode_AddBytes(&ectx, (UsefulBufC){nonce, nonce_len});
    QCBOREncode_CloseArray(&ectx);
    QCBOREncode_CloseArray(&ectx);
    QCBOREncode_CloseArray(&ectx);
    QCBOREncode_CloseArray(&ectx);
    UsefulBufC encoded;
    if (QCBOREncode_Finish(&ectx, &encoded) != QCBOR_SUCCESS) {
        erase_mem(seed, sizeof(seed)); erase_mem(nonce, sizeof(nonce));
        erase_mem(rsp, KM_MAX_RESPONSE_SIZE); free(rsp);
        return -EPROTO;
    }

    ret = qtee_exchange_cbor(q, encoded.ptr, encoded.len, rsp, KM_MAX_RESPONSE_SIZE, &rlen);
    if (ret == 0) ret = parse_rsp_error_code(rsp, rlen, &km_err);
    fprintf(stderr, "qcom-keymintd: agreed single-TEE shared secret ret=%d km_err=%d\n", ret, km_err);

    erase_mem(seed, sizeof(seed));
    erase_mem(nonce, sizeof(nonce));
    erase_mem(req_compute, sizeof(req_compute));
    erase_mem(rsp, KM_MAX_RESPONSE_SIZE);
    free(rsp);
    return (ret == 0 && km_err == 0) ? 0 : -EIO;
}

static void qtee_disconnect(struct qtee_conn *q)
{
    /* Borrowed handles only; never unload keymaster64. */
    if (q->app) qcomtee_object_refs_dec(q->app);
    if (q->loader) qcomtee_object_refs_dec(q->loader);
    if (q->env) qcomtee_object_refs_dec(q->env);
    if (q->root) qcomtee_object_refs_dec(q->root);
    memset(q, 0, sizeof(*q));
}

static int qtee_connect(struct qtee_conn *q)
{
    memset(q, 0, sizeof(*q));
    q->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
    if (!q->root) {
        fprintf(stderr, "qcom-keymintd: failed to open /dev/tee0: %s\n", strerror(errno));
        return -ENODEV;
    }

    uint32_t uid = geteuid();
    uint8_t identity[] = {
        0xa2, 1, 0x1a, uid >> 24, uid >> 16, uid >> 8, uid,
        3, 0x6d, 'q','c','o','m','-','k','e','y','m','i','n','t','d'
    };
    struct qcomtee_param reg[] = {p_in(identity, sizeof(identity)), p_new()};
    qcomtee_result_t svc = 0;
    int ret = invoke_obj(q->root, 1, reg, 2, &svc);
    if (ret) {
        fprintf(stderr, "qcom-keymintd: register identity failed ret=%d svc=%u\n", ret, (unsigned)svc);
        qtee_disconnect(q);
        return ret;
    }
    q->env = reg[1].object;

    uint32_t loader_id = 122;
    struct qcomtee_param open[] = {p_in(&loader_id, 4), p_new()};
    if ((ret = invoke_obj(q->env, 0, open, 2, &svc))) {
        fprintf(stderr, "qcom-keymintd: open loader failed ret=%d svc=%u\n", ret, (unsigned)svc);
        qtee_disconnect(q);
        return ret;
    }
    q->loader = open[1].object;

    char name[] = "keymaster64";
    uint32_t arch = 0;
    struct qcomtee_param find[] = {p_in(name, sizeof(name) - 1), p_out(&arch, 4), p_new()};
    if ((ret = invoke_obj(q->loader, 2, find, 3, &svc))) {
        fprintf(stderr, "qcom-keymintd: find keymaster64 failed ret=%d svc=%u\n", ret, (unsigned)svc);
        qtee_disconnect(q);
        return ret;
    }
    q->app = find[2].object;
    if (arch != 2) {
        fprintf(stderr, "qcom-keymintd: unexpected keymaster64 arch=%u\n", (unsigned)arch);
        qtee_disconnect(q);
        return -EPROTO;
    }

    ret = ensure_shared_secret_ready(q);
    if (ret) {
        qtee_disconnect(q);
        return ret;
    }
    fprintf(stderr, "qcom-keymintd: connected to keymaster64 (arch=%u)\n", (unsigned)arch);
    return 0;
}

static int read_exact_timeout(int fd, uint8_t *buf, size_t n, int timeout_ms)
{
    int64_t deadline = now_ms() + timeout_ms;
    size_t got = 0;
    while (got < n) {
        int64_t rem = deadline - now_ms();
        if (rem <= 0) return -ETIMEDOUT;
        struct pollfd pfd = {.fd = fd, .events = POLLIN};
        int r = poll(&pfd, 1, (int)(rem > 1000 ? 1000 : rem));
        if (r < 0 && errno == EINTR) {
            if (g_stop) return -EINTR;
            continue;
        }
        if (r < 0) return -errno;
        if (r == 0) continue;
        ssize_t z = read(fd, buf + got, n - got);
        if (z < 0 && (errno == EINTR || errno == EAGAIN)) continue;
        if (z < 0) return -errno;
        if (z == 0) return (got == 0) ? 0 : -ECONNRESET;
        got += (size_t)z;
    }
    return 1;
}

static int write_exact_timeout(int fd, const uint8_t *buf, size_t n, int timeout_ms)
{
    int64_t deadline = now_ms() + timeout_ms;
    size_t sent = 0;
    while (sent < n) {
        int64_t rem = deadline - now_ms();
        if (rem <= 0) return -ETIMEDOUT;
        struct pollfd pfd = {.fd = fd, .events = POLLOUT};
        int r = poll(&pfd, 1, (int)(rem > 1000 ? 1000 : rem));
        if (r < 0 && errno == EINTR) {
            if (g_stop) return -EINTR;
            continue;
        }
        if (r < 0) return -errno;
        if (r == 0) continue;
        ssize_t z = write(fd, buf + sent, n - sent);
        if (z < 0 && (errno == EINTR || errno == EAGAIN)) continue;
        if (z <= 0) return z < 0 ? -errno : -EPIPE;
        sent += (size_t)z;
    }
    return 0;
}

/* Handle one complete request-response frame from client fd.
 * Returns 1 to keep connection open, 0 on clean EOF, <0 on fatal protocol/IO error. */
static int serve_one_frame(int cfd, struct qtee_conn *q, struct km_filter_state *fst,
                           uint8_t *req_buf, uint8_t *rsp_buf)
{
    uint8_t hdr[4];
    int r = read_exact_timeout(cfd, hdr, 4, IO_TIMEOUT_MS);
    if (r <= 0) return r;

    uint32_t req_len = get_le32(hdr);
    if (req_len == 0 || req_len > KM_MAX_REQUEST_SIZE) {
        fprintf(stderr, "qcom-keymintd: closing client with invalid frame length=%u\n", req_len);
        return -EMSGSIZE;
    }

    r = read_exact_timeout(cfd, req_buf, req_len, IO_TIMEOUT_MS);
    if (r <= 0) return r < 0 ? r : -ECONNRESET;

    struct km_filter_decision d = km_filter_request(fst, req_buf, req_len);
    size_t rsp_len = 0;

    if (d.action == KM_FILTER_REJECT) {
        fprintf(stderr, "qcom-keymintd: blocked op=0x%02x err=%d (%s)\n",
                (unsigned)d.opcode, d.error_code, d.reason);
        if (km_encode_error_rsp(d.error_code, rsp_buf, KM_MAX_RESPONSE_SIZE, &rsp_len) != 0) {
            erase_mem(req_buf, req_len);
            return -EPROTO;
        }
    } else if (d.action == KM_FILTER_SYNTHETIC_OK) {
        if (km_encode_empty_ok_rsp(d.opcode, rsp_buf, KM_MAX_RESPONSE_SIZE, &rsp_len) != 0) {
            erase_mem(req_buf, req_len);
            return -EPROTO;
        }
    } else {
        int ex = qtee_exchange_cbor(q, req_buf, req_len, rsp_buf, KM_MAX_RESPONSE_SIZE, &rsp_len);
        if (ex != 0) {
            erase_mem(req_buf, req_len);
            erase_mem(rsp_buf, KM_MAX_RESPONSE_SIZE);
            return ex;
        }
        if (km_response_is_ok(rsp_buf, rsp_len)) {
            km_filter_note_forwarded(fst, d.opcode);
        }
    }

    erase_mem(req_buf, req_len);

    uint8_t out_hdr[4];
    put_le32(out_hdr, (uint32_t)rsp_len);
    int w = write_exact_timeout(cfd, out_hdr, 4, IO_TIMEOUT_MS);
    if (w == 0) w = write_exact_timeout(cfd, rsp_buf, rsp_len, IO_TIMEOUT_MS);
    erase_mem(rsp_buf, rsp_len);
    return (w == 0) ? 1 : w;
}

static int get_systemd_listen_fd(void)
{
    const char *pid_s = getenv("LISTEN_PID");
    const char *fds_s = getenv("LISTEN_FDS");
    if (!pid_s || !fds_s) return -1;
    if ((pid_t)strtol(pid_s, NULL, 10) != getpid()) return -1;
    if (strtol(fds_s, NULL, 10) < 1) return -1;
    int fd = 3;
    int flags = fcntl(fd, F_GETFD);
    if (flags >= 0) fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
    return fd;
}

static int bind_standalone_socket(const char *path)
{
    struct sockaddr_un addr;
    if (strlen(path) >= sizeof(addr.sun_path)) return -ENAMETOOLONG;
    unlink(path);
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -errno;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, path);
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        int e = -errno; close(fd); return e;
    }
    if (chmod(path, 0600) != 0 || listen(fd, 8) != 0) {
        int e = -errno; close(fd); unlink(path); return e;
    }
    return fd;
}

int main(int argc, char **argv)
{
    const char *standalone_path = NULL;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--socket") && i + 1 < argc) {
            standalone_path = argv[++i];
        } else {
            fprintf(stderr, "usage: %s [--socket PATH]\n", argv[0]);
            return 2;
        }
    }

    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa = {0};
    sa.sa_handler = on_signal;
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);

    int listen_fd = standalone_path ? bind_standalone_socket(standalone_path) : get_systemd_listen_fd();
    if (listen_fd < 0) {
        fprintf(stderr, "qcom-keymintd: no listening socket (pass --socket PATH or use systemd socket activation)\n");
        return 1;
    }

    struct qtee_conn q;
    if (qtee_connect(&q) != 0) {
        close(listen_fd);
        if (standalone_path) unlink(standalone_path);
        return 1;
    }

    uint8_t *req_buf = malloc(KM_MAX_REQUEST_SIZE);
    uint8_t *rsp_buf = malloc(KM_MAX_RESPONSE_SIZE);
    if (!req_buf || !rsp_buf) {
        free(req_buf); free(rsp_buf);
        qtee_disconnect(&q);
        close(listen_fd);
        if (standalone_path) unlink(standalone_path);
        return 1;
    }

    struct km_filter_state filter_state = {0};
    int clients[MAX_CLIENTS];
    for (int i = 0; i < MAX_CLIENTS; i++) clients[i] = -1;

    while (!g_stop) {
        struct pollfd pfds[1 + MAX_CLIENTS];
        int map[MAX_CLIENTS];
        nfds_t nfds = 0;
        pfds[nfds++] = (struct pollfd){.fd = listen_fd, .events = POLLIN};
        for (int i = 0; i < MAX_CLIENTS; i++) {
            if (clients[i] >= 0) {
                map[nfds - 1] = i;
                pfds[nfds++] = (struct pollfd){.fd = clients[i], .events = POLLIN};
            }
        }

        int r = poll(pfds, nfds, 1000);
        if (r < 0) {
            if (errno == EINTR) continue;
            fprintf(stderr, "qcom-keymintd: poll failed: %s\n", strerror(errno));
            break;
        }
        if (r == 0) continue;

        if (pfds[0].revents & POLLIN) {
            int cfd = accept4(listen_fd, NULL, NULL, SOCK_CLOEXEC);
            if (cfd >= 0) {
                int slot = -1;
                for (int i = 0; i < MAX_CLIENTS; i++) {
                    if (clients[i] < 0) { slot = i; break; }
                }
                if (slot < 0) {
                    fprintf(stderr, "qcom-keymintd: too many clients, rejecting connection\n");
                    close(cfd);
                } else {
                    clients[slot] = cfd;
                }
            }
        }

        for (nfds_t j = 1; j < nfds; j++) {
            if (!(pfds[j].revents & (POLLIN | POLLHUP | POLLERR))) continue;
            int slot = map[j - 1];
            int cfd = clients[slot];
            int sr = serve_one_frame(cfd, &q, &filter_state, req_buf, rsp_buf);
            if (sr <= 0) {
                close(cfd);
                clients[slot] = -1;
            }
        }
    }

    for (int i = 0; i < MAX_CLIENTS; i++) {
        if (clients[i] >= 0) close(clients[i]);
    }
    erase_mem(req_buf, KM_MAX_REQUEST_SIZE);
    erase_mem(rsp_buf, KM_MAX_RESPONSE_SIZE);
    free(req_buf);
    free(rsp_buf);
    qtee_disconnect(&q);
    close(listen_fd);
    if (standalone_path) unlink(standalone_path);
    return 0;
}
