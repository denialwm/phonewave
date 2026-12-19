/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The older Qualcomm keymaster64 dialect (Snapdragon 8 Gen 2, the Edge 40
 * Pro): a little-endian command number, then a CBOR map with integer keys;
 * the reply is a little-endian status and length, then a CBOR map. Taken
 * from what the stock HALs send (libqtikeymint, the gatekeeper 1.0 impl).
 * No Android runtime dependencies; nothing here logs buffer contents. */
#include "keymaster-qti.h"
#include <errno.h>
#include <stdlib.h>
#include <string.h>

#define QTI_GET_HMAC_SHARING_PARAMETERS 0x220eu
#define QTI_COMPUTE_SHARED_HMAC 0x220fu
#define QTI_GATEKEEPER_ENROLL 0x21001u
#define QTI_GATEKEEPER_VERIFY 0x21002u
/* Map keys of the requests and replies. */
enum {
    K_UID = 3, K_CHALLENGE = 4, K_CURRENT_HANDLE = 5, K_HANDLE = 6,
    K_CURRENT_PASSWORD = 7, K_DESIRED = 8, K_PASSWORD = 9,
    K_VERSION = 11, K_USER_ID = 12, K_AUTHENTICATOR_ID = 13, K_TYPE = 14,
    K_TIMESTAMP = 15, K_MAC = 16,
    K_SEED = 41, K_NONCE = 42, K_PARAMETERS = 43, K_SHARING_CHECK = 44,
};
#define QTI_REQUEST_MAX 4096u
#define QTI_ITEMS 16

struct item { uint64_t key, value; const uint8_t *bytes; size_t size; };

static size_t head(uint8_t *o, unsigned major, uint64_t v)
{
    if (v < 24) { o[0] = (uint8_t)(major << 5 | v); return 1; }
    unsigned n = v <= 0xff ? 1 : v <= 0xffff ? 2 : v <= 0xffffffffu ? 4 : 8;
    o[0] = (uint8_t)(major << 5 | (n == 1 ? 24 : n == 2 ? 25 : n == 4 ? 26 : 27));
    for (unsigned i = 0; i < n; i++) o[1 + i] = (uint8_t)(v >> (8 * (n - 1 - i)));
    return 1 + n;
}

struct encoder { uint8_t *data; size_t size; };
static void put_uint(struct encoder *e, uint64_t key, uint64_t value)
{ e->size += head(e->data + e->size, 0, key); e->size += head(e->data + e->size, 0, value); }
static void put_bytes(struct encoder *e, uint64_t key, const void *p, size_t n)
{
    e->size += head(e->data + e->size, 0, key); e->size += head(e->data + e->size, 2, n);
    memcpy(e->data + e->size, p, n); e->size += n;
}

/* A flat map of unsigned keys to unsigned integers or byte strings; anything
 * else, a duplicate key or trailing bytes is a protocol error. */
static int decode(const uint8_t *p, size_t n, struct item *items, unsigned *count)
{
    const uint8_t *e = p + n;
    if (!n || *p >> 5 != 5 || (*p & 31) >= 24 || (*p & 31) > QTI_ITEMS) return -EPROTO;
    *count = *p++ & 31;
    for (unsigned i = 0; i < *count; i++) {
        uint64_t v[2]; unsigned m[2];
        items[i].bytes = NULL; items[i].size = 0;
        for (int k = 0; k < 2; k++) {
            if (p >= e) return -EPROTO;
            unsigned ai = *p & 31; m[k] = *p++ >> 5; v[k] = ai;
            if (ai >= 28) return -EPROTO;
            if (ai >= 24) {
                unsigned b = 1u << (ai - 24);
                if ((size_t)(e - p) < b) return -EPROTO;
                v[k] = 0; for (unsigned j = 0; j < b; j++) v[k] = v[k] << 8 | *p++;
            }
        }
        if (m[0] != 0 || (m[1] != 0 && m[1] != 2)) return -EPROTO;
        if (m[1] == 2) {
            if ((uint64_t)(e - p) < v[1]) return -EPROTO;
            items[i].bytes = p; items[i].size = (size_t)v[1]; p += v[1];
        }
        items[i].key = v[0]; items[i].value = v[1];
        for (unsigned j = 0; j < i; j++) if (items[j].key == v[0]) return -EPROTO;
    }
    return p == e ? 0 : -EPROTO;
}
static const struct item *find(const struct item *items, unsigned count, uint64_t key, int bytes)
{
    for (unsigned i = 0; i < count; i++)
        if (items[i].key == key && !!items[i].bytes == !!bytes) return &items[i];
    return NULL;
}

/* One command. On success the CBOR reply is in reply[0..*size). A nonzero
 * service status is returned as a positive value in *status. */
static int call(keymaster_exchange_fn exchange, void *context, uint32_t command,
    const struct encoder *body, uint8_t *reply, size_t *size, int32_t *status)
{
    uint8_t *request = calloc(1, QTI_REQUEST_MAX + 4);
    if (!request) return -ENOMEM;
    for (unsigned i = 0; i < 4; i++) request[i] = (uint8_t)(command >> (8 * i));
    memcpy(request + 4, body->data, body->size);
    size_t capacity = *size;
    int ret = exchange(context, request, body->size + 4, reply, size);
    keymaster_qti_clear(request, QTI_REQUEST_MAX + 4); free(request);
    if (ret) return ret > 0 ? -EIO : ret;
    if (*size < 8 || *size > capacity) return -EPROTO;
    uint32_t s = 0, n = 0;
    for (unsigned i = 0; i < 4; i++) { s |= (uint32_t)reply[i] << (8 * i); n |= (uint32_t)reply[4 + i] << (8 * i); }
    *status = (int32_t)s;
    if (s) { *size = 0; return 0; }
    if (n > *size - 8) return -EPROTO;
    memmove(reply, reply + 8, n); *size = n;
    return 0;
}

int keymaster_qti_shared_secret(keymaster_exchange_fn exchange, void *context)
{
    uint8_t *reply = calloc(1, KEYMASTER_REPLY_CAPACITY), body[96], element[64] = {0};
    if (!reply) return -ENOMEM;
    struct encoder e = {body, 1}; body[0] = 0xa0;
    size_t size = KEYMASTER_REPLY_CAPACITY; int32_t status = 0;
    struct item items[QTI_ITEMS]; unsigned count = 0;
    int ret = call(exchange, context, QTI_GET_HMAC_SHARING_PARAMETERS, &e, reply, &size, &status);
    if (!ret && status) ret = -EREMOTEIO;
    if (!ret) ret = decode(reply, size, items, &count);
    const struct item *seed = ret ? NULL : find(items, count, K_SEED, 1);
    const struct item *nonce = ret ? NULL : find(items, count, K_NONCE, 1);
    if (!ret && (!nonce || nonce->size != 32 || (seed && seed->size != 32))) ret = -EPROTO;
    if (!ret) {
        /* This TEE is the only participant: its own seed and nonce. */
        if (seed) memcpy(element, seed->bytes, 32);
        memcpy(element + 32, nonce->bytes, 32);
        e = (struct encoder){body, 1}; body[0] = 0xa1;
        put_bytes(&e, K_PARAMETERS, element, sizeof(element));
        size = KEYMASTER_REPLY_CAPACITY;
        ret = call(exchange, context, QTI_COMPUTE_SHARED_HMAC, &e, reply, &size, &status);
        if (!ret && status) ret = -EREMOTEIO;
        if (!ret) ret = decode(reply, size, items, &count);
        const struct item *check = ret ? NULL : find(items, count, K_SHARING_CHECK, 1);
        if (!ret && (!check || check->size != 32)) ret = -EPROTO;
    }
    keymaster_qti_clear(element, sizeof(element)); keymaster_qti_clear(body, sizeof(body));
    keymaster_qti_clear(reply, KEYMASTER_REPLY_CAPACITY); free(reply);
    return ret;
}

/* Gatekeeper's statuses: -30 (rtwo) or -38 (aston, when the wrapped secret
 * fails to unwrap on a wrong password) for a wrong password; from the fifth
 * failure on, a positive status, the milliseconds left before it takes
 * another attempt (30000 at first), for any password. */
static int gatekeeper_status(int32_t status)
{
    return (status == -30 || status == -38) ? -EACCES : status > 0 ? -EAGAIN : -EREMOTEIO;
}

int keymaster_qti_gatekeeper_enroll(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const uint8_t *current, size_t current_size, const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    uint8_t *handle, size_t *handle_size, int32_t *service_status)
{
    *service_status = 0;
    size_t capacity = *handle_size; *handle_size = 0;
    if (!desired || !desired_size || desired_size > 1024 || password_size > 1024 || current_size > 1024 ||
        !!current != !!password || (current && (!current_size || !password_size)))
        return -EINVAL;
    uint8_t *body = calloc(1, QTI_REQUEST_MAX), *reply = calloc(1, KEYMASTER_REPLY_CAPACITY);
    int ret = body && reply ? 0 : -ENOMEM;
    if (!ret) {
        struct encoder e = {body, 1}; body[0] = current ? 0xa4 : 0xa2;
        put_uint(&e, K_UID, uid);
        if (current) {
            put_bytes(&e, K_CURRENT_HANDLE, current, current_size);
            put_bytes(&e, K_CURRENT_PASSWORD, password, password_size);
        }
        put_bytes(&e, K_DESIRED, desired, desired_size);
        size_t size = KEYMASTER_REPLY_CAPACITY;
        ret = call(exchange, context, QTI_GATEKEEPER_ENROLL, &e, reply, &size, service_status);
        if (!ret && *service_status) ret = gatekeeper_status(*service_status);
        struct item items[QTI_ITEMS]; unsigned count = 0;
        if (!ret) ret = decode(reply, size, items, &count);
        const struct item *h = ret ? NULL : find(items, count, K_HANDLE, 1);
        if (!ret && (!h || h->size < 9 || h->size > capacity)) ret = -EPROTO;
        if (!ret) { memcpy(handle, h->bytes, h->size); *handle_size = h->size; }
    }
    if (body) { keymaster_qti_clear(body, QTI_REQUEST_MAX); free(body); }
    if (reply) { keymaster_qti_clear(reply, KEYMASTER_REPLY_CAPACITY); free(reply); }
    return ret;
}

int keymaster_qti_gatekeeper_verify(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const uint8_t *handle, size_t handle_size, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[KEYMASTER_QTI_HAT_SIZE], int32_t *service_status)
{
    *service_status = 0;
    keymaster_qti_clear(token, KEYMASTER_QTI_HAT_SIZE);
    if (!handle || !handle_size || handle_size > 1024 || !password || !password_size || password_size > 1024)
        return -EINVAL;
    uint8_t *body = calloc(1, QTI_REQUEST_MAX), *reply = calloc(1, KEYMASTER_REPLY_CAPACITY);
    int ret = body && reply ? 0 : -ENOMEM;
    if (!ret) {
        struct encoder e = {body, 1}; body[0] = 0xa4;
        put_uint(&e, K_UID, uid);
        put_uint(&e, K_CHALLENGE, challenge);
        put_bytes(&e, K_HANDLE, handle, handle_size);
        put_bytes(&e, K_PASSWORD, password, password_size);
        size_t size = KEYMASTER_REPLY_CAPACITY;
        ret = call(exchange, context, QTI_GATEKEEPER_VERIFY, &e, reply, &size, service_status);
        if (!ret && *service_status) ret = gatekeeper_status(*service_status);
        struct item items[QTI_ITEMS]; unsigned count = 0;
        if (!ret) ret = decode(reply, size, items, &count);
        if (!ret) {
            const struct item *version = find(items, count, K_VERSION, 0),
                *ch = find(items, count, K_CHALLENGE, 0), *user = find(items, count, K_USER_ID, 0),
                *auth = find(items, count, K_AUTHENTICATOR_ID, 0), *type = find(items, count, K_TYPE, 0),
                *time = find(items, count, K_TIMESTAMP, 0), *mac = find(items, count, K_MAC, 1);
            if (!version || !ch || !user || !auth || !type || !time || !mac || mac->size != 32 ||
                version->value || type->value > UINT32_MAX)
                ret = -EPROTO;
            else {
                /* The token in its signed wire form. Challenge, user and
                 * authenticator IDs are host order; type and timestamp
                 * come back already in network order, as stored. */
                token[0] = 0;
                for (unsigned i = 0; i < 8; i++) {
                    token[1 + i] = (uint8_t)(ch->value >> (8 * i));
                    token[9 + i] = (uint8_t)(user->value >> (8 * i));
                    token[17 + i] = (uint8_t)(auth->value >> (8 * i));
                    token[29 + i] = (uint8_t)(time->value >> (8 * i));
                }
                for (unsigned i = 0; i < 4; i++) token[25 + i] = (uint8_t)(type->value >> (8 * i));
                memcpy(token + 37, mac->bytes, 32);
            }
        }
    }
    if (ret) keymaster_qti_clear(token, KEYMASTER_QTI_HAT_SIZE);
    if (body) { keymaster_qti_clear(body, QTI_REQUEST_MAX); free(body); }
    if (reply) { keymaster_qti_clear(reply, KEYMASTER_REPLY_CAPACITY); free(reply); }
    return ret;
}
