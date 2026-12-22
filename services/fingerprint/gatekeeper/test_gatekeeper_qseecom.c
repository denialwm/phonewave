/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host unit tests for the QSEECOM Keymaster 4.1 Gatekeeper backend; no device. */
#include "gatekeeper-qseecom.c"
#include <assert.h>
#include <stdio.h>

static uint8_t sent[QSEECOM_GK_MAX];
static uint8_t answer[QSEECOM_GK_REPLY_CAP];
static size_t sent_size;
static size_t answer_size;

static int fake_exchange(struct gatekeeper_backend *b,
			 const uint8_t *request, size_t size,
			 uint8_t *reply, size_t *reply_size)
{
	(void)b;
	assert(size <= sizeof(sent));
	memcpy(sent, request, size);
	sent_size = size;
	assert(answer_size <= *reply_size);
	memcpy(reply, answer, answer_size);
	*reply_size = answer_size;
	return 0;
}

static void make_handle(uint8_t h[QSEECOM_HANDLE_SIZE], uint64_t sid)
{
	memset(h, 0x5a, QSEECOM_HANDLE_SIZE);
	h[0] = 0;
	le64_put(h + 1, sid);
	h[57] = 1;
}

static void build_enroll_reply(int32_t status, const uint8_t *h, size_t hlen)
{
	memset(answer, 0, sizeof(answer));
	le32_put(answer, (uint32_t)status);
	if (status != 0) {
		le32_put(answer + 4, 4088);
		answer_size = QSEECOM_GK_REPLY_CAP;
		return;
	}
	struct cbor_enc e = { .data = answer + 8, .cap = sizeof(answer) - 8 };
	enc_head(&e, 5, 1);
	enc_bytes(&e, GK_KEY_ENROLLED_HANDLE, h, hlen);
	assert(!e.error);
	le32_put(answer + 4, (uint32_t)e.size);
	answer_size = 8 + e.size;
}

static void build_verify_reply(int32_t status, uint8_t version, uint64_t challenge,
			       uint64_t sid, uint64_t auth_id, uint32_t auth_type_le,
			       uint64_t ts_le, const uint8_t hmac[32])
{
	memset(answer, 0, sizeof(answer));
	le32_put(answer, (uint32_t)status);
	if (status != 0) {
		le32_put(answer + 4, 4088);
		answer_size = QSEECOM_GK_REPLY_CAP;
		return;
	}
	struct cbor_enc e = { .data = answer + 8, .cap = sizeof(answer) - 8 };
	enc_head(&e, 5, 7);
	enc_uint(&e, GK_KEY_HAT_VERSION, version);
	enc_uint(&e, GK_KEY_CHALLENGE, challenge);
	enc_uint(&e, GK_KEY_HAT_USER_ID, sid);
	enc_uint(&e, GK_KEY_HAT_AUTH_ID, auth_id);
	enc_uint(&e, GK_KEY_HAT_AUTH_TYPE, auth_type_le);
	enc_uint(&e, GK_KEY_HAT_TIMESTAMP, ts_le);
	enc_bytes(&e, GK_KEY_HAT_HMAC, hmac, 32);
	assert(!e.error);
	le32_put(answer + 4, (uint32_t)e.size);
	answer_size = 8 + e.size;
}

/* An offset/length reply: {status, offset 12, length} and the payload. */
static void offsets_reply(int32_t status, const uint8_t *payload, size_t size)
{
	memset(answer, 0, sizeof(answer));
	le32_put(answer, (uint32_t)status);
	le32_put(answer + 4, 12);
	le32_put(answer + 8, status ? 0 : (uint32_t)size);
	if (!status && size)
		memcpy(answer + 12, payload, size);
	answer_size = 12 + (status ? 0 : size);
}

int main(void)
{
	struct gatekeeper_backend b = { .fd = -1, .app_id = 1, .exchange = fake_exchange };
	struct gatekeeper_credential cur = { 0 }, out = { 0 };
	struct gatekeeper_result r;
	uint8_t h[QSEECOM_HANDLE_SIZE], token[GATEKEEPER_HAT_SIZE], hmac[32];
	const uint8_t pin[] = "1357", next[] = "2468";

	memset(hmac, 0xa5, sizeof(hmac));

	/* First enrollment: command ID, CBOR map, handle and secure user ID.
	 * Pass a non-NULL zero-length password pointer as gatekeeper-worker does. */
	make_handle(h, 0x1122334455667788ULL);
	build_enroll_reply(0, h, sizeof(h));
	assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, pin, 0,
					  pin, 4, &out, &r));
	assert(le32_get(sent) == QSEECOM_GK_ENROLL);
	assert(sent[4] == 0xa2); /* map(2) */
	assert(out.uid == GATEKEEPER_NATIVE_UID);
	assert(out.secure_user_id == 0x1122334455667788ULL);
	assert(out.handle_size == QSEECOM_HANDLE_SIZE && !memcmp(out.handle, h, sizeof(h)));

	/* PIN change sends map(4) and preserves secure_user_id. */
	cur = out;
	assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					  next, 4, &out, &r));
	assert(le32_get(sent) == QSEECOM_GK_ENROLL);
	assert(sent[4] == 0xa4); /* map(4) */
	assert(out.secure_user_id == cur.secure_user_id);

	/* PIN change that alters secure_user_id must be rejected and output cleared. */
	make_handle(h, 0x99ULL);
	build_enroll_reply(0, h, sizeof(h));
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &out, &r) == -EPROTO);
	assert(!out.secure_user_id && !out.handle_size);

	/* Wrong current PIN on PIN change (-38 and -30) maps to -EACCES. */
	build_enroll_reply(QSEECOM_KM_INVALID_ARGUMENT, NULL, 0);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &out, &r) == -EACCES);
	build_enroll_reply(QSEECOM_KM_VERIFICATION_FAILED, NULL, 0);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &out, &r) == -EACCES);
	/* Initial enroll returning -38 is -EINVAL, not -EACCES. */
	build_enroll_reply(QSEECOM_KM_INVALID_ARGUMENT, NULL, 0);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 4, &out, &r) == -EINVAL);

	/* Invalid inputs never reach exchange. */
	sent_size = 0;
	assert(gatekeeper_backend_enroll(&b, 0, NULL, NULL, 0, pin, 4, &out, &r) == -EINVAL);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, pin, 4,
					 next, 4, &out, &r) == -EINVAL);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &cur, &r) == -EINVAL);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 0, &out, &r) == -EINVAL);
	assert(!sent_size);

	/* Verify: exact wire HAT assembly and field binding checks. */
	build_verify_reply(0, 0, 0x765a1204973bed7bULL, cur.secure_user_id, 0,
			   0x01000000u, 0x2da8120000000000ULL, hmac);
	assert(!gatekeeper_backend_verify(&b, &cur, 0x765a1204973bed7bULL,
					  pin, 4, token, &r));
	assert(le32_get(sent) == QSEECOM_GK_VERIFY);
	assert(token[0] == 0);
	assert(le64_get(token + 1) == 0x765a1204973bed7bULL);
	assert(le64_get(token + 9) == cur.secure_user_id);
	assert(le64_get(token + 17) == 0);
	assert(!memcmp(token + 25, "\0\0\0\1", 4));
	assert(le64_get(token + 29) == 0x2da8120000000000ULL);
	assert(!memcmp(token + 37, hmac, 32));

	/* Challenge mismatch clears token and fails with -EPROTO. */
	assert(gatekeeper_backend_verify(&b, &cur, 42, pin, 4, token, &r) == -EPROTO);
	for (unsigned i = 0; i < sizeof(token); i++)
		assert(!token[i]);

	/* Wrong secure user ID, wrong authenticator type, zero HMAC all fail. */
	struct gatekeeper_credential other = cur;
	other.secure_user_id++;
	assert(gatekeeper_backend_verify(&b, &other, 0x765a1204973bed7bULL,
					 pin, 4, token, &r) == -EPROTO);
	build_verify_reply(0, 0, 0, cur.secure_user_id, 0, 0x02000000u, 1, hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EPROTO);
	uint8_t zero_hmac[32] = { 0 };
	build_verify_reply(0, 0, 0, cur.secure_user_id, 0, 0x01000000u, 1, zero_hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EPROTO);

	/* Challenge = 0 works (used by gatekeeper-worker after initial enroll). */
	build_verify_reply(0, 0, 0, cur.secure_user_id, 0, 0x01000000u, 1, hmac);
	assert(!gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r));

	/* Wrong PIN (-38, -30), throttling (>0), and unknown errors (<0). */
	build_verify_reply(QSEECOM_KM_INVALID_ARGUMENT, 0, 0, 0, 0, 0, 0, hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EACCES &&
	       r.service_status == -1);
	build_verify_reply(QSEECOM_KM_VERIFICATION_FAILED, 0, 0, 0, 0, 0, 0, hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EACCES &&
	       r.service_status == -1);
	build_verify_reply(30000, 0, 0, 0, 0, 0, 0, hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EAGAIN &&
	       r.service_status == -2 && r.retry_ms == 30000);
	build_verify_reply(-49, 0, 0, 0, 0, 0, 0, hmac);
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EREMOTEIO);

	/* Truncated / malformed handle and replies. */
	make_handle(h, cur.secure_user_id);
	h[57] = 0; /* not hardware-backed */
	build_enroll_reply(0, h, sizeof(h));
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 4, &out, &r) == -EPROTO);
	build_enroll_reply(0, h, 20);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 4, &out, &r) == -EPROTO);
	answer_size = 4;
	assert(gatekeeper_backend_verify(&b, &cur, 0, pin, 4, token, &r) == -EPROTO);

	/* The offset/length layout (QSEECOM_GATEKEEPER_LAYOUT=offsets). */
	b.offsets = true;
	make_handle(h, 0x0102030405060708ULL);
	offsets_reply(0, h, sizeof(h));
	assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, pin, 0,
					  pin, 4, &out, &r));
	assert(le32_get(sent) == QSEECOM_GK_ENROLL_OFFSETS);
	assert(le32_get(sent + 4) == GATEKEEPER_NATIVE_UID);
	assert(!le32_get(sent + 8) && !le32_get(sent + 12));	/* no handle */
	assert(!le32_get(sent + 16) && !le32_get(sent + 20));	/* no current PIN */
	assert(le32_get(sent + 24) == 32 && le32_get(sent + 28) == 4);
	assert(!memcmp(sent + 32, pin, 4) && sent_size == 36);
	assert(out.secure_user_id == 0x0102030405060708ULL &&
	       !memcmp(out.handle, h, sizeof(h)));

	cur = out;
	assert(!gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					  next, 4, &out, &r));
	assert(le32_get(sent + 8) == 32 && le32_get(sent + 12) == QSEECOM_HANDLE_SIZE);
	assert(le32_get(sent + 16) == 32 + QSEECOM_HANDLE_SIZE && le32_get(sent + 20) == 4);
	assert(le32_get(sent + 24) == 36 + QSEECOM_HANDLE_SIZE && le32_get(sent + 28) == 4);
	assert(!memcmp(sent + 32, cur.handle, QSEECOM_HANDLE_SIZE));
	assert(!memcmp(sent + 32 + QSEECOM_HANDLE_SIZE, pin, 4));
	assert(!memcmp(sent + 36 + QSEECOM_HANDLE_SIZE, next, 4));

	/* A wrong current PIN, and a handle that changes the secure user ID. */
	offsets_reply(QSEECOM_KM_VERIFICATION_FAILED, NULL, 0);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &out, &r) == -EACCES);
	make_handle(h, 0x99ULL);
	offsets_reply(0, h, sizeof(h));
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, &cur, pin, 4,
					 next, 4, &out, &r) == -EPROTO);
	/* A short handle, and a payload pointing outside the reply. */
	offsets_reply(0, h, 20);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 4, &out, &r) == -EPROTO);
	make_handle(h, 0x0102030405060708ULL);
	offsets_reply(0, h, sizeof(h));
	le32_put(answer + 4, (uint32_t)answer_size);
	assert(gatekeeper_backend_enroll(&b, GATEKEEPER_NATIVE_UID, NULL, NULL, 0,
					 pin, 4, &out, &r) == -EPROTO);

	{
		uint8_t hat[GATEKEEPER_HAT_SIZE] = { 0 };

		le64_put(hat + 1, 0x1234ULL);
		le64_put(hat + 9, cur.secure_user_id);
		memcpy(hat + 25, "\0\0\0\1", 4);
		memset(hat + 37, 0x77, 32);
		offsets_reply(0, hat, sizeof(hat));
		assert(!gatekeeper_backend_verify(&b, &cur, 0x1234ULL, pin, 4, token, &r));
		assert(le32_get(sent) == QSEECOM_GK_VERIFY_OFFSETS);
		assert(le64_get(sent + 8) == 0x1234ULL);
		assert(le32_get(sent + 16) == 32 && le32_get(sent + 20) == QSEECOM_HANDLE_SIZE);
		assert(le32_get(sent + 24) == 32 + QSEECOM_HANDLE_SIZE && le32_get(sent + 28) == 4);
		assert(!memcmp(token, hat, sizeof(hat)));
		/* A token for another challenge does not bind. */
		assert(gatekeeper_backend_verify(&b, &cur, 0x4321ULL, pin, 4, token, &r) == -EPROTO);
		offsets_reply(QSEECOM_KM_VERIFICATION_FAILED, NULL, 0);
		assert(gatekeeper_backend_verify(&b, &cur, 0x1234ULL, pin, 4, token, &r) == -EACCES);
	}

	puts("Gatekeeper QSEECOM backend: exact requests, PIN changes, token binding, throttling and malformed replies passed");
	return 0;
}
