/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Trusty backend's messages against a scripted Trusty; no device. */
#include "gatekeeper-trusty.c"
#include <assert.h>
#include <stdio.h>

static uint8_t sent[TRUSTY_GK_MAX], answer[TRUSTY_GK_MAX];
static size_t sent_size, answer_size;

static int fake(struct gatekeeper_backend *b, const uint8_t *request, size_t size,
    uint8_t *reply, size_t *reply_size)
{
    (void)b;
    memcpy(sent, request, size); sent_size = size;
    assert(answer_size <= *reply_size);
    memcpy(reply, answer, answer_size); *reply_size = answer_size;
    return 0;
}

static struct writer w;
static void reply_begin(uint32_t cmd, uint32_t error)
{ w = (struct writer){answer, 0, 0}; put32(&w, cmd | TRUSTY_GK_RESP); put32(&w, error); }

static void handle_bytes(uint8_t h[TRUSTY_HANDLE_SIZE], uint64_t sid)
{
    struct writer hw = {h, 0, 0};
    memset(h, 0x5a, TRUSTY_HANDLE_SIZE); h[0] = 2;
    hw.size = 1; put64(&hw, sid);
}

static void token_bytes(uint8_t t[GATEKEEPER_HAT_SIZE], uint64_t challenge, uint64_t sid)
{
    struct writer tw = {t, 0, 0};
    memset(t, 0, GATEKEEPER_HAT_SIZE);
    tw.size = 1; put64(&tw, challenge); put64(&tw, sid); put64(&tw, 77);
    memcpy(t + 25, "\0\0\0\1", 4);
    memset(t + 37, 0xc3, 32);
}

int main(void)
{
    struct gatekeeper_backend b = {.fd = -1, .exchange = fake};
    struct gatekeeper_credential cur = {0}, out = {0};
    struct gatekeeper_result r;
    uint8_t h[TRUSTY_HANDLE_SIZE], t[GATEKEEPER_HAT_SIZE], token[GATEKEEPER_HAT_SIZE];
    const uint8_t pin[] = "1357", next[] = "2468";

    /* First enrollment: the request's exact bytes, then the handle and SID. */
    handle_bytes(h, 0x1122334455667788);
    reply_begin(TRUSTY_GK_ENROLL, 0); put32(&w, GATEKEEPER_NATIVE_UID); put_buffer(&w, h, sizeof(h));
    answer_size = w.size;
    assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0, pin, 4, &out, &r));
    assert(sent_size == 12 + 4 + 4 + 4 + 4);
    assert(get32(sent) == 0 && get32(sent + 4) == 0 && get32(sent + 8) == GATEKEEPER_NATIVE_UID);
    assert(get32(sent + 12) == 4 && !memcmp(sent + 16, "1357", 4));
    assert(get32(sent + 20) == 0 && get32(sent + 24) == 0);
    assert(out.uid == GATEKEEPER_NATIVE_UID && out.secure_user_id == 0x1122334455667788);
    assert(out.handle_size == sizeof(h) && !memcmp(out.handle, h, sizeof(h)));

    /* A PIN change sends the new PIN, the current one, the current handle. */
    cur = out;
    assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4, next, 4, &out, &r));
    assert(get32(sent + 12) == 4 && !memcmp(sent + 16, "2468", 4));
    assert(get32(sent + 20) == 4 && !memcmp(sent + 24, "1357", 4));
    assert(get32(sent + 28) == sizeof(h) && !memcmp(sent + 32, h, sizeof(h)));
    /* ... and must keep the secure ID. */
    handle_bytes(h, 0x99);
    reply_begin(TRUSTY_GK_ENROLL, 0); put32(&w, GATEKEEPER_NATIVE_UID); put_buffer(&w, h, sizeof(h));
    answer_size = w.size;
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4, next, 4, &out, &r) == -EPROTO);
    assert(!out.secure_user_id && !out.handle_size);

    /* Refused inputs never reach Trusty. */
    sent_size = 0;
    assert(gatekeeper_backend_enroll(&b, 0, NULL, NULL, 0, pin, 4, &out, &r) == -EINVAL);
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, pin, 4, next, 4, &out, &r) == -EINVAL);
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4, next, 4, &cur, &r) == -EINVAL);
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0, pin, 0, &out, &r) == -EINVAL);
    static uint8_t big[GATEKEEPER_PASSWORD_MAX];
    memset(big, '7', sizeof(big));
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, big, sizeof(big), big, sizeof(big), &out, &r) == -EMSGSIZE);
    assert(!sent_size);

    /* Verify: exact request, token checks. */
    token_bytes(t, 42, cur.secure_user_id);
    reply_begin(TRUSTY_GK_VERIFY, 0); put32(&w, GATEKEEPER_NATIVE_UID); put_buffer(&w, t, sizeof(t));
    w.data[w.size++] = 0;
    answer_size = w.size;
    assert(!gatekeeper_backend_verify(&b, &cur, 42, pin, 4, token, &r));
    assert(!memcmp(token, t, sizeof(t)));
    assert(get32(sent) == 2 && get32(sent + 8) == GATEKEEPER_NATIVE_UID && get64(sent + 12) == 42);
    assert(get32(sent + 20) == sizeof(h) && !memcmp(sent + 24, cur.handle, sizeof(h)));
    assert(get32(sent + 24 + sizeof(h)) == 4 && !memcmp(sent + 28 + sizeof(h), "1357", 4));
    assert(gatekeeper_backend_verify(&b, &cur, 43, pin, 4, token, &r) == -EPROTO);
    for (unsigned i = 0; i < sizeof(token); i++) assert(!token[i]);
    struct gatekeeper_credential other = cur; other.secure_user_id++;
    assert(gatekeeper_backend_verify(&b, &other, 42, pin, 4, token, &r) == -EPROTO);
    answer[12 + 4 + 28] = 2; /* authenticator type fingerprint */
    assert(gatekeeper_backend_verify(&b, &cur, 42, pin, 4, token, &r) == -EPROTO);

    /* Wrong PIN, throttling, other errors, malformed replies. */
    reply_begin(TRUSTY_GK_VERIFY, TRUSTY_GK_INVALID); put32(&w, GATEKEEPER_NATIVE_UID); answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EACCES && r.service_status == 1);
    reply_begin(TRUSTY_GK_VERIFY, TRUSTY_GK_RETRY); put32(&w, GATEKEEPER_NATIVE_UID); put32(&w, 30000);
    answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EAGAIN && r.retry_ms == 30000);
    reply_begin(TRUSTY_GK_VERIFY, TRUSTY_GK_NOT_IMPLEMENTED); put32(&w, 0); answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -ENOTSUP);
    reply_begin(TRUSTY_GK_VERIFY, 3); answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EREMOTEIO);
    reply_begin(TRUSTY_GK_ENROLL, 0); put32(&w, GATEKEEPER_NATIVE_UID); answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EPROTO);
    reply_begin(TRUSTY_GK_VERIFY, 0); put32(&w, GATEKEEPER_NATIVE_UID); put32(&w, 500); answer_size = w.size;
    assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EPROTO);
    /* Trusty leaves the reply's user ID 0. */
    token_bytes(t, 9, cur.secure_user_id);
    reply_begin(TRUSTY_GK_VERIFY, 0); put32(&w, 0); put_buffer(&w, t, sizeof(t)); w.data[w.size++] = 0;
    answer_size = w.size;
    assert(!gatekeeper_backend_verify(&b, &cur, 9, pin, 4, token, &r));
    reply_begin(TRUSTY_GK_VERIFY, 0); put32(&w, 0); answer_size = w.size - 1;
    assert(gatekeeper_backend_verify(&b, &cur, 9, pin, 4, token, &r) == -EPROTO);
    reply_begin(TRUSTY_GK_ENROLL, 0); put32(&w, GATEKEEPER_NATIVE_UID); put_buffer(&w, h, 20); answer_size = w.size;
    assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0, pin, 4, &out, &r) == -EPROTO);

    puts("Gatekeeper Trusty backend: exact requests, PIN changes, token binding, throttling and malformed replies passed");
    return 0;
}
