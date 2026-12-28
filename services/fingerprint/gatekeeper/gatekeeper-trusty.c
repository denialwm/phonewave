/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Gatekeeper worker's backend for Trusty: its Gatekeeper trusted app on
 * com.android.trusty.gatekeeper, in the protocol of the Android Open Source
 * Project's trusty Gatekeeper HAL (system/core/trusty/gatekeeper) and its
 * messages (system/gatekeeper gatekeeper_messages.cpp):
 *
 * a request is a 32-bit command (enroll 0, verify 2; the reply sets bit 0)
 * and the message: its error, its user ID, then its fields, little-endian, a
 * buffer as its 32-bit length and its bytes; a reply's user ID is 0. A reply
 * with error RETRY carries
 * only the wait; any other error nothing more. Trusty takes 1024 bytes at
 * most per message.
 *
 * Tokens are signed with the HMAC key Trusty's Keymaster shares, so
 * trusty-keymaster.service must have run. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "gatekeeper-backend.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define TIPC_IOC_CONNECT _IOW('r', 0x80, char *)
#define GATEKEEPER_PORT "com.android.trusty.gatekeeper"
#define TRUSTY_DEVICE "/dev/trusty-ipc-dev0"

#define TRUSTY_GK_MAX 1024u
#define TRUSTY_GK_ENROLL 0u
#define TRUSTY_GK_VERIFY 2u
#define TRUSTY_GK_RESP 1u

/* gatekeeper_error_t */
#define TRUSTY_GK_NONE 0
#define TRUSTY_GK_INVALID 1
#define TRUSTY_GK_RETRY 2
#define TRUSTY_GK_NOT_IMPLEMENTED 5

/* password_handle_t: version, secure user ID, flags, salt, 32-byte
 * signature, hardware backed. */
#define TRUSTY_HANDLE_SIZE 58u
#define TRUSTY_HANDLE_SID 1u

typedef int (*trusty_exchange_fn)(struct gatekeeper_backend *backend,
    const uint8_t *request, size_t size, uint8_t *reply, size_t *reply_size);

struct gatekeeper_backend {
    int fd;
    trusty_exchange_fn exchange;
};

struct writer { uint8_t *data; size_t size; int error; };

static void put32(struct writer *w, uint32_t v)
{
    if (w->size + 4 > TRUSTY_GK_MAX) { w->error = -EMSGSIZE; return; }
    for (unsigned i = 0; i < 4; i++) w->data[w->size++] = v >> (8 * i);
}

static void put64(struct writer *w, uint64_t v)
{
    put32(w, (uint32_t)v);
    put32(w, (uint32_t)(v >> 32));
}

static void put_buffer(struct writer *w, const uint8_t *data, size_t size)
{
    put32(w, (uint32_t)size);
    if (w->error || size > TRUSTY_GK_MAX - w->size) { w->error = -EMSGSIZE; return; }
    if (size) memcpy(w->data + w->size, data, size);
    w->size += size;
}

static uint32_t get32(const uint8_t *p)
{ return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t get64(const uint8_t *p)
{ return get32(p) | (uint64_t)get32(p + 4) << 32; }

static void begin(struct writer *w, uint32_t cmd, uint32_t uid)
{
    put32(w, cmd);
    put32(w, TRUSTY_GK_NONE);
    put32(w, uid);
}

/* Sends the request; on success *body is the reply's first field. */
static int transact(struct gatekeeper_backend *b, struct writer *w, uint32_t cmd,
    uint8_t *reply, const uint8_t **body, size_t *body_size,
    struct gatekeeper_result *result)
{
    size_t size = TRUSTY_GK_MAX;

    result->stage = "request";
    if (w->error) return w->error;
    result->stage = "exchange";
    int ret = b->exchange(b, w->data, w->size, reply, &size);
    result->exchange_status = ret;
    result->reply_size = size;
    if (ret) return ret;

    result->stage = "reply header";
    if (size < 8 || get32(reply) != (cmd | TRUSTY_GK_RESP)) return -EPROTO;
    int32_t error = (int32_t)get32(reply + 4);
    result->service_status = error;
    result->stage = "response semantics";
    if (error == TRUSTY_GK_RETRY) {
        if (size != 12 + 4 && size != 12) return -EPROTO;
        result->retry_ms = size == 16 ? get32(reply + 12) : 0;
        return result->retry_ms ? -EAGAIN : -EPROTO;
    }
    if (error) {
        if (size != 8 && size != 12) return -EPROTO;
        return error == TRUSTY_GK_INVALID ? -EACCES :
               error == TRUSTY_GK_NOT_IMPLEMENTED ? -ENOTSUP : -EREMOTEIO;
    }
    /* Trusty's replies leave the user ID 0. */
    if (size < 12) return -EPROTO;
    *body = reply + 12;
    *body_size = size - 12;
    return 0;
}

/* One buffer field: its length, then its bytes. */
static int take_buffer(const uint8_t **p, size_t *left, const uint8_t **data, size_t *size)
{
    if (*left < 4) return -EPROTO;
    uint32_t n = get32(*p);
    if (n > *left - 4) return -EPROTO;
    *data = *p + 4; *size = n;
    *p += 4 + n; *left -= 4 + n;
    return 0;
}

static int credential_valid(const struct gatekeeper_credential *c)
{
    return c && c->uid == GATEKEEPER_NATIVE_UID && c->secure_user_id &&
           c->handle_size == TRUSTY_HANDLE_SIZE;
}

static int password_valid(const uint8_t *p, size_t size)
{
    return p && size && size <= GATEKEEPER_PASSWORD_MAX;
}

int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
    const struct gatekeeper_credential *current,
    const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result)
{
    if (output && output != current) gatekeeper_clear(output, sizeof(*output));
    if (!result) return -EINVAL;
    *result = (struct gatekeeper_result){.stage = "input"};
    if (!backend || !output || output == current) return -EINVAL;
    if (uid != GATEKEEPER_NATIVE_UID || !password_valid(desired, desired_size) ||
        (current ? (!credential_valid(current) || !password_valid(password, password_size)) :
                   password_size != 0))
        return -EINVAL;

    uint8_t request[TRUSTY_GK_MAX], reply[TRUSTY_GK_MAX];
    struct writer w = {request, 0, 0};
    const uint8_t *body, *handle;
    size_t body_size, handle_size;

    /* The desired PIN, the current PIN, the current handle. */
    begin(&w, TRUSTY_GK_ENROLL, uid);
    put_buffer(&w, desired, desired_size);
    put_buffer(&w, current ? password : NULL, current ? password_size : 0);
    put_buffer(&w, current ? current->handle : NULL, current ? current->handle_size : 0);
    int ret = transact(backend, &w, TRUSTY_GK_ENROLL, reply, &body, &body_size, result);
    if (!ret) {
        result->stage = "enroll response";
        ret = take_buffer(&body, &body_size, &handle, &handle_size);
        result->parse_offset = (size_t)(body - reply);
        if (!ret && (body_size || handle_size != TRUSTY_HANDLE_SIZE)) ret = -EPROTO;
    }
    if (!ret) {
        uint64_t sid = get64(handle + TRUSTY_HANDLE_SID);
        result->stage = "credential binding";
        if (!sid || (current && sid != current->secure_user_id)) ret = -EPROTO;
        else {
            output->uid = uid; output->secure_user_id = sid; output->handle_size = handle_size;
            memcpy(output->handle, handle, handle_size);
        }
    }
    gatekeeper_clear(request, sizeof(request));
    gatekeeper_clear(reply, sizeof(reply));
    return ret;
}

int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result)
{
    if (token) gatekeeper_clear(token, GATEKEEPER_HAT_SIZE);
    if (!result || !token) return -EINVAL;
    *result = (struct gatekeeper_result){.stage = "input"};
    if (!backend || !credential_valid(credential) || !password_valid(password, password_size))
        return -EINVAL;

    uint8_t request[TRUSTY_GK_MAX], reply[TRUSTY_GK_MAX];
    struct writer w = {request, 0, 0};
    const uint8_t *body, *hat;
    size_t body_size, hat_size;

    begin(&w, TRUSTY_GK_VERIFY, credential->uid);
    put64(&w, challenge);
    put_buffer(&w, credential->handle, credential->handle_size);
    put_buffer(&w, password, password_size);
    int ret = transact(backend, &w, TRUSTY_GK_VERIFY, reply, &body, &body_size, result);
    if (!ret) {
        /* The token, then whether to re-enroll. */
        result->stage = "verify response";
        ret = take_buffer(&body, &body_size, &hat, &hat_size);
        result->parse_offset = (size_t)(body - reply);
        if (!ret && (body_size != 1 || hat_size != GATEKEEPER_HAT_SIZE)) ret = -EPROTO;
    }
    if (!ret) {
        unsigned mac_nonzero = 0;
        for (unsigned i = 37; i < GATEKEEPER_HAT_SIZE; i++) mac_nonzero |= hat[i];
        result->stage = "token binding";
        /* hw_auth_token_t; the authenticator type and timestamp are in
         * network order, as signed. */
        if (hat[0] || get64(hat + 1) != challenge || get64(hat + 9) != credential->secure_user_id ||
            memcmp(hat + 25, "\0\0\0\1", 4) || !mac_nonzero) ret = -EPROTO;
        else memcpy(token, hat, GATEKEEPER_HAT_SIZE);
    }
    gatekeeper_clear(request, sizeof(request));
    gatekeeper_clear(reply, sizeof(reply));
    return ret;
}

static int tipc_exchange(struct gatekeeper_backend *b, const uint8_t *request, size_t size,
    uint8_t *reply, size_t *reply_size)
{
    ssize_t n;

    do n = write(b->fd, request, size); while (n < 0 && errno == EINTR);
    if (n != (ssize_t)size) return n < 0 ? -errno : -EIO;
    for (;;) {
        struct pollfd p = {.fd = b->fd, .events = POLLIN};
        int ready = poll(&p, 1, 30000);
        if (ready < 0 && errno == EINTR) continue;
        if (ready <= 0) return ready ? -errno : -ETIMEDOUT;
        n = read(b->fd, reply, *reply_size);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return -errno;
        *reply_size = (size_t)n;
        return 0;
    }
}

int gatekeeper_backend_open(struct gatekeeper_backend **backend, const char *layout)
{
    (void)layout;
    *backend = NULL;
    struct gatekeeper_backend *b = calloc(1, sizeof(*b));
    if (!b) return -ENOMEM;
    b->exchange = tipc_exchange;
    b->fd = open(TRUSTY_DEVICE, O_RDWR | O_CLOEXEC);
    if (b->fd < 0 || ioctl(b->fd, TIPC_IOC_CONNECT, GATEKEEPER_PORT) < 0) {
        int error = -errno;
        if (b->fd >= 0) close(b->fd);
        free(b);
        return error;
    }
    *backend = b;
    return 0;
}

void gatekeeper_backend_close(struct gatekeeper_backend *backend)
{
    if (!backend) return;
    if (backend->fd >= 0) close(backend->fd);
    free(backend);
}
