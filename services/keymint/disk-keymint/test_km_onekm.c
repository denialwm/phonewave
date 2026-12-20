/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host tests for the Qualcomm OneKeyMint kmr-wire codec (km-onekm-messages.c). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "km-onekm-messages.h"
#include "km-messages.h"

#include "qcbor/qcbor_encode.h"
#include "qcbor/qcbor_spiffy_decode.h"

#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

static uint8_t buf[ONEKM_MAX_MSG_SIZE];

/* [0, [[op, fields]]] with fields written by the callback. */
static size_t reply(uint32_t op, void (*fields)(QCBOREncodeContext *))
{
	QCBOREncodeContext e;
	QCBOREncode_Init(&e, (UsefulBuf){ buf, sizeof(buf) });
	QCBOREncode_OpenArray(&e);
	QCBOREncode_AddInt64(&e, 0);
	QCBOREncode_OpenArray(&e);
	QCBOREncode_OpenArray(&e);
	QCBOREncode_AddUInt64(&e, op);
	QCBOREncode_OpenArray(&e);
	fields(&e);
	QCBOREncode_CloseArray(&e);
	QCBOREncode_CloseArray(&e);
	QCBOREncode_CloseArray(&e);
	QCBOREncode_CloseArray(&e);
	UsefulBufC out;
	assert(QCBOREncode_Finish(&e, &out) == QCBOR_SUCCESS);
	return out.len;
}

static const uint8_t nonce[12] = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12 };
static int64_t begin_handle = -0x1234567890abcdefLL;

static void begin_fields(QCBOREncodeContext *e)
{
	QCBOREncode_OpenArray(e);
	QCBOREncode_AddInt64(e, begin_handle);
	QCBOREncode_OpenArray(e);
	QCBOREncode_OpenArray(e); /* a param the decoder skips */
	QCBOREncode_AddInt64(e, (int32_t)KM_TAG_MAC_LENGTH);
	QCBOREncode_AddUInt64(e, 128);
	QCBOREncode_CloseArray(e);
	QCBOREncode_OpenArray(e);
	QCBOREncode_AddInt64(e, (int32_t)KM_TAG_NONCE);
	QCBOREncode_AddBytes(e, (UsefulBufC){ nonce, sizeof(nonce) });
	QCBOREncode_CloseArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_AddInt64(e, begin_handle);
	QCBOREncode_CloseArray(e);
}

static void begin_mismatch_fields(QCBOREncodeContext *e)
{
	QCBOREncode_OpenArray(e);
	QCBOREncode_AddInt64(e, 5);
	QCBOREncode_OpenArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_AddInt64(e, 6);
	QCBOREncode_CloseArray(e);
}

static void generate_fields(QCBOREncodeContext *e)
{
	static const uint8_t blob[] = { 0xb1, 0xb2, 0xb3 };
	QCBOREncode_OpenArray(e);
	QCBOREncode_AddBytes(e, (UsefulBufC){ blob, sizeof(blob) });
	QCBOREncode_OpenArray(e);
	QCBOREncode_OpenArray(e);
	QCBOREncode_AddInt64(e, 1);
	QCBOREncode_OpenArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_OpenArray(e);
	QCBOREncode_CloseArray(e);
	QCBOREncode_CloseArray(e);
}

static void bytes_fields(QCBOREncodeContext *e)
{
	static const uint8_t out[] = { 9, 8, 7 };
	QCBOREncode_AddBytes(e, (UsefulBufC){ out, sizeof(out) });
}

static void no_fields(QCBOREncodeContext *e)
{
	(void)e;
}

/* The TA's own GetHardwareInfo reply, captured on the RedMagic 11 Pro. */
static const uint8_t hw_info_reply[] = {
	0x82, 0x00, 0x81, 0x82, 0x11, 0x81, 0x85, 0x01, 0x01, 0x6a,
	'O', 'n', 'e', 'K', 'e', 'y', 'm', 'i', 'n', 't',
	0x68, 'Q', 'u', 'a', 'l', 'c', 'o', 'm', 'm', 0xf4,
};

static void test_requests(void)
{
	size_t n = 0;
	assert(km_onekm_encode_get_hardware_info(buf, sizeof(buf), &n) == 0);
	static const uint8_t hw[] = { 0x82, 0x11, 0x80 };
	assert(n == sizeof(hw) && !memcmp(buf, hw, n));

	/* GenerateKey: [0x13, [[params...], []]] with UserSecureId as a
	 * negative i32 tag and the SID as an unsigned value. */
	assert(km_onekm_encode_generate_disk_key(buf, sizeof(buf), 0, &n) == -EINVAL);
	uint64_t sid = 0xfedcba9876543210ull;
	assert(km_onekm_encode_generate_disk_key(buf, sizeof(buf), sid, &n) == 0);
	QCBORDecodeContext d;
	QCBORItem it;
	QCBORDecode_Init(&d, (UsefulBufC){ buf, n }, QCBOR_DECODE_MODE_NORMAL);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 2);
	uint64_t op = 0;
	QCBORDecode_GetUInt64(&d, &op);
	assert(op == ONEKM_OP_GENERATE_KEY);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 2);
	QCBORItem params;
	QCBORDecode_EnterArray(&d, &params);
	assert(params.val.uCount == 9);
	bool saw_sid = false;
	for (unsigned i = 0; i < params.val.uCount; i++) {
		int64_t tag = 0;
		QCBORDecode_EnterArray(&d, &it);
		QCBORDecode_GetInt64(&d, &tag);
		assert(tag >= INT32_MIN && tag <= INT32_MAX);
		assert(!km_tag_forbidden((uint32_t)tag));
		if (tag == -1610612234) {
			uint64_t v = 0;
			QCBORDecode_GetUInt64(&d, &v);
			assert(v == sid);
			saw_sid = true;
		} else {
			QCBORDecode_VGetNextConsume(&d, &it);
		}
		QCBORDecode_ExitArray(&d);
	}
	assert(saw_sid);
	QCBORDecode_ExitArray(&d);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 0); /* no attestation key */
	QCBORDecode_ExitArray(&d);
	QCBORDecode_ExitArray(&d);
	QCBORDecode_ExitArray(&d);
	assert(QCBORDecode_Finish(&d) == QCBOR_SUCCESS);

	/* Begin: encrypt takes no nonce, decrypt must. */
	struct keymint_key_blob key = { .size = 3, .data = { 1, 2, 3 } };
	assert(km_onekm_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_ENCRYPT,
					 &key, nonce, &n) == -EINVAL);
	assert(km_onekm_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT,
					 &key, NULL, &n) == -EINVAL);
	assert(km_onekm_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT,
					 &key, nonce, &n) == 0);
	QCBORDecode_Init(&d, (UsefulBufC){ buf, n }, QCBOR_DECODE_MODE_NORMAL);
	QCBORDecode_EnterArray(&d, &it);
	QCBORDecode_GetUInt64(&d, &op);
	assert(op == ONEKM_OP_BEGIN);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 4);
	QCBORDecode_ExitArray(&d);
	QCBORDecode_ExitArray(&d);
	assert(QCBORDecode_Finish(&d) == QCBOR_SUCCESS);

	/* Finish with a Gatekeeper token: [handle, [input], [], [token], [], []];
	 * token fields come out host order for the IDs, network order for the
	 * type and timestamp. */
	uint8_t hat[KEYMINT_HAT_SIZE] = { 0 };
	for (unsigned i = 0; i < 8; i++) {
		hat[1 + i] = (uint8_t)(0x11 * (i + 1)); /* challenge LE */
		hat[9 + i] = (uint8_t)(0x10 + i);      /* user_id LE */
		hat[17 + i] = 0;                        /* authenticator_id */
		hat[29 + i] = (uint8_t)(i == 7 ? 0x2a : 0); /* timestamp BE = 42 */
	}
	hat[28] = 1; /* type PASSWORD, BE */
	memset(hat + 37, 0xaa, 32);
	static const uint8_t in[] = { 0xc1, 0xc2 };
	assert(km_onekm_encode_finish(buf, sizeof(buf), 77, in, sizeof(in), hat, &n) == 0);
	QCBORDecode_Init(&d, (UsefulBufC){ buf, n }, QCBOR_DECODE_MODE_NORMAL);
	QCBORDecode_EnterArray(&d, &it);
	QCBORDecode_GetUInt64(&d, &op);
	assert(op == ONEKM_OP_FINISH);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 6);
	int64_t handle = 0;
	QCBORDecode_GetInt64(&d, &handle);
	assert(handle == 77);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 1);
	QCBORDecode_ExitArray(&d);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 0);
	QCBORDecode_ExitArray(&d);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 1);
	QCBORDecode_EnterArray(&d, &it);
	assert(it.val.uCount == 6);
	int64_t challenge = 0, user = 0, auth_id = 0, type = 0, ms = 0;
	QCBORDecode_GetInt64(&d, &challenge);
	QCBORDecode_GetInt64(&d, &user);
	QCBORDecode_GetInt64(&d, &auth_id);
	QCBORDecode_GetInt64(&d, &type);
	QCBORDecode_EnterArray(&d, &it);
	QCBORDecode_GetInt64(&d, &ms);
	QCBORDecode_ExitArray(&d);
	UsefulBufC mac;
	QCBORDecode_GetByteString(&d, &mac);
	assert(QCBORDecode_GetError(&d) == QCBOR_SUCCESS);
	assert((uint64_t)challenge == 0x8877665544332211ull);
	assert(user == 0x1716151413121110LL);
	assert(auth_id == 0 && type == 1 && ms == 42);
	assert(mac.len == 32 && ((const uint8_t *)mac.ptr)[0] == 0xaa);

	hat[0] = 1; /* unknown token version */
	assert(km_onekm_encode_finish(buf, sizeof(buf), 77, in, sizeof(in), hat, &n) == -EINVAL);

	/* Update without a token: [handle, input, [], []]. */
	assert(km_onekm_encode_update(buf, sizeof(buf), ONEKM_OP_UPDATE, 9, in,
				      sizeof(in), NULL, &n) == 0);
	static const uint8_t upd[] = { 0x82, 0x18, 0x32, 0x84, 0x09, 0x42, 0xc1, 0xc2, 0x80, 0x80 };
	assert(n == sizeof(upd) && !memcmp(buf, upd, n));
	assert(km_onekm_encode_update(buf, sizeof(buf), ONEKM_OP_FINISH, 9, in,
				      sizeof(in), NULL, &n) == -EINVAL);

	assert(km_onekm_encode_abort(buf, sizeof(buf), 9, &n) == 0);
	static const uint8_t ab[] = { 0x82, 0x18, 0x34, 0x81, 0x09 };
	assert(n == sizeof(ab) && !memcmp(buf, ab, n));

	assert(km_onekm_encode_delete_key(buf, sizeof(buf), &key, &n) == 0);
	static const uint8_t del[] = { 0x82, 0x17, 0x81, 0x43, 1, 2, 3 };
	assert(n == sizeof(del) && !memcmp(buf, del, n));

	assert(km_onekm_encode_upgrade_key(buf, sizeof(buf), &key, &n) == 0);
	static const uint8_t up[] = { 0x82, 0x16, 0x82, 0x43, 1, 2, 3, 0x80 };
	assert(n == sizeof(up) && !memcmp(buf, up, n));

	assert(km_onekm_op_allowed(ONEKM_OP_FINISH));
	assert(!km_onekm_op_allowed(0x18)); /* DeleteAllKeys */
	assert(!km_onekm_op_allowed(0x81)); /* SetHalInfo */
	assert(!km_onekm_op_allowed(0x82)); /* SetBootInfo */
	assert(!km_onekm_op_allowed(0x52)); /* ComputeSharedSecret */
}

static void test_replies(void)
{
	int32_t km = 0;
	struct keymint_hw_info info;
	assert(km_onekm_decode_get_hardware_info(hw_info_reply, sizeof(hw_info_reply),
						 &km, &info) == 0);
	assert(info.version == 1 && info.security_level == 1);
	assert(!strcmp(info.name, "OneKeymint") && !strcmp(info.author, "Qualcomm"));
	assert(!info.timestamp_token_required);

	size_t n = reply(ONEKM_OP_GENERATE_KEY, generate_fields);
	struct keymint_key_blob key;
	assert(km_onekm_decode_generate_key(buf, n, &km, &key) == 0);
	assert(key.size == 3 && key.data[0] == 0xb1);
	/* Wrong op in the reply. */
	n = reply(ONEKM_OP_BEGIN, generate_fields);
	assert(km_onekm_decode_generate_key(buf, n, &km, &key) == -EPROTO);
	assert(key.size == 0);

	n = reply(ONEKM_OP_BEGIN, begin_fields);
	uint64_t handle = 0;
	uint8_t got[12];
	assert(km_onekm_decode_begin_gcm(buf, n, KEYMINT_PURPOSE_ENCRYPT, &km,
					 &handle, got) == 0);
	assert(handle == (uint64_t)begin_handle && !memcmp(got, nonce, 12));
	n = reply(ONEKM_OP_BEGIN, begin_mismatch_fields);
	assert(km_onekm_decode_begin_gcm(buf, n, KEYMINT_PURPOSE_DECRYPT, &km,
					 &handle, NULL) == -EPROTO);
	assert(handle == 0);

	n = reply(ONEKM_OP_FINISH, bytes_fields);
	uint8_t out[8];
	size_t out_size = 0;
	assert(km_onekm_decode_bytes(buf, n, ONEKM_OP_FINISH, &km, out, sizeof(out),
				     &out_size) == 0);
	assert(out_size == 3 && out[0] == 9);
	assert(km_onekm_decode_bytes(buf, n, ONEKM_OP_FINISH, &km, out, 2,
				     &out_size) == -EMSGSIZE);
	assert(out_size == 0);

	n = reply(ONEKM_OP_ABORT, no_fields);
	assert(km_onekm_decode_empty(buf, n, ONEKM_OP_ABORT, &km) == 0);
	n = reply(ONEKM_OP_ABORT, bytes_fields);
	assert(km_onekm_decode_empty(buf, n, ONEKM_OP_ABORT, &km) == -EPROTO);

	/* Error replies: [code, []]. */
	static const uint8_t not_auth[] = { 0x82, 0x38, 0x19, 0x80 }; /* -26 */
	assert(km_onekm_decode_bytes(not_auth, sizeof(not_auth), ONEKM_OP_FINISH,
				     &km, out, sizeof(out), &out_size) == -EACCES);
	assert(km == KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED);
	static const uint8_t bad_tag[] = { 0x82, 0x38, 0x1d, 0x80 }; /* -30 */
	assert(km_onekm_decode_bytes(bad_tag, sizeof(bad_tag), ONEKM_OP_FINISH,
				     &km, out, sizeof(out), &out_size) == -EBADMSG);
	static const uint8_t upgrade[] = { 0x82, 0x38, 0x3d, 0x80 }; /* -62 */
	assert(km_onekm_decode_begin_gcm(upgrade, sizeof(upgrade),
					 KEYMINT_PURPOSE_DECRYPT, &km, &handle,
					 NULL) == -ESTALE);
	static const uint8_t positive[] = { 0x82, 0x01, 0x80 };
	assert(km_onekm_decode_empty(positive, sizeof(positive), ONEKM_OP_ABORT,
				     &km) == -EPROTO);
	assert(km_onekm_decode_empty(positive, 1, ONEKM_OP_ABORT, &km) == -EPROTO);
}

int main(void)
{
	test_requests();
	test_replies();
	printf("test_km_onekm: ok\n");
	return 0;
}
