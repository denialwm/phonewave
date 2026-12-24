/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host ASan/UBSan tests for km-qti-messages.c (QTI SM8550 numbered-CBOR codec
 * and strict command/tag allowlist). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "km-qti-messages.h"
#include "qcbor/qcbor_decode.h"
#include "qcbor/qcbor_encode.h"

#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

static void test_command_allowlist(void)
{
	const uint32_t allowed[] = {
		QTI_KM_CMD_GET_DATE_SUPPORT,
		QTI_KM_CMD_DELETE_KEY,
		QTI_KM_CMD_ABORT,
		QTI_KM_CMD_UPGRADE_KEY,
		QTI_KM_CMD_CONFIGURE,
		QTI_KM_CMD_GET_HMAC_SHARING_PARAMETERS,
		QTI_KM_CMD_COMPUTE_SHARED_HMAC,
		QTI_KM_CMD_GENERATE_KEY,
		QTI_KM_CMD_BEGIN,
		QTI_KM_CMD_UPDATE,
		QTI_KM_CMD_FINISH,
		QTI_KM_CMD_UPDATE_AAD,
		QTI_KM_CMD_GENERATE_TIMESTAMP,
#ifndef KEYMINT_QTI_KM41
		QTI_KM_CMD_SET_VERSION,
#endif
	};
	for (size_t i = 0; i < sizeof(allowed) / sizeof(allowed[0]); i++)
		assert(km_qti_command_allowed(allowed[i]));

	/* Destructive, provisioning, attestation, RKP, early-boot, and
	 * unknown commands MUST be rejected. */
	const uint32_t forbidden[] = {
		0x0000u,
		0x210eu, /* DELETE_ALL_KEYS */
		0x2109u, /* IMPORT_KEY */
		0x210bu, /* EXPORT_KEY */
		0x2115u, /* DESTROY_ATTESTATION_IDS */
		0x2119u, /* IMPORT_WRAPPED_KEY */
		0x211au, /* EARLY_BOOT_ENDED */
		0x220bu, /* DEVICE_LOCKED */
		0x2117u, /* Keymaster 4.1 IMPORT_WRAPPED_KEY */
		0x211du, /* Keymaster 4.1 DEVICE_LOCKED */
#ifdef KEYMINT_QTI_KM41
		0x3108u, /* KeyMint GENERATE_KEY */
		0x3121u, /* KeyMint SET_VERSION */
#endif
		0x310bu, /* KEYMINT_IMPORT_KEY */
		0x3117u, /* KEYMINT_IMPORT_WRAPPED_KEY */
		0x311du, /* GENERATE_RKP_KEY / CSR */
		0x3120u, /* SET_BOOT_PARAMS */
		0x21001u, /* Gatekeeper enroll (separate client) */
		0x21002u, /* Gatekeeper verify (separate client) */
		0xffffffffu,
	};
	for (size_t i = 0; i < sizeof(forbidden) / sizeof(forbidden[0]); i++)
		assert(!km_qti_command_allowed(forbidden[i]));
}

static void test_generate_key_signed_encoding(void)
{
	/* Bit 63 set on secure_user_id must encode as CBOR negative int64
	 * under the negative int32 tag key (int64_t)(int32_t)KM_TAG_USER_SECURE_ID. */
	uint8_t buf[1024];
	size_t len = 0;
	const uint64_t sid = 0xf123456789abcdefULL;
	const uint64_t now_ms = 1770000000000ULL;

	assert(km_qti_encode_generate_disk_key(buf, sizeof(buf), sid, now_ms, &len) == 0);
	assert(len > 0 && len < sizeof(buf));

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	assert(QCBORDecode_GetNext(&ctx, &top) == QCBOR_SUCCESS);
	assert(top.uDataType == QCBOR_TYPE_MAP);

	bool saw_sid = false, saw_auth_type = false, saw_min_mac = false;
	bool saw_attest = false, saw_before = false, saw_after = false;
	int purposes = 0;
	const int64_t sid_key = (int64_t)(int32_t)KM_TAG_USER_SECURE_ID;
	assert(sid_key < 0);

	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		assert(QCBORDecode_GetNext(&ctx, &it) == QCBOR_SUCCESS);
		assert(it.uLabelType == QCBOR_TYPE_INT64 || it.uLabelType == QCBOR_TYPE_UINT64);
		int64_t k = (it.uLabelType == QCBOR_TYPE_INT64) ?
			    it.label.int64 : (int64_t)it.label.uint64;

		/* Never emit forbidden tags. */
		assert(!km_tag_forbidden((uint32_t)(int32_t)k));

		if (k == sid_key) {
			assert(it.uDataType == QCBOR_TYPE_INT64);
			assert(it.val.int64 == (int64_t)sid);
			saw_sid = true;
		} else if (k == (int64_t)(int32_t)KM_TAG_USER_AUTH_TYPE) {
			assert(it.val.int64 == KM_HW_AUTH_PASSWORD);
			saw_auth_type = true;
		} else if (k == (int64_t)(int32_t)KM_TAG_MIN_MAC_LENGTH) {
			assert(it.val.int64 == KEYMINT_GCM_TAG_BITS);
			saw_min_mac = true;
		} else if (k == (int64_t)(int32_t)KM_TAG_PURPOSE) {
			purposes++;
		} else if (k == 51) {
			assert(it.uDataType == QCBOR_TYPE_MAP);
			for (uint16_t j = 0; j < it.val.uCount; j++) {
				QCBORItem sub;
				assert(QCBORDecode_GetNext(&ctx, &sub) == QCBOR_SUCCESS);
			}
			saw_attest = true;
		} else if (k == 52) {
			assert(it.uDataType == QCBOR_TYPE_ARRAY && it.val.uCount == 9);
			for (uint16_t j = 0; j < 9; j++) {
				QCBORItem sub;
				assert(QCBORDecode_GetNext(&ctx, &sub) == QCBOR_SUCCESS);
			}
			saw_before = true;
		} else if (k == 53) {
			assert(it.uDataType == QCBOR_TYPE_ARRAY && it.val.uCount == 9);
			for (uint16_t j = 0; j < 9; j++) {
				QCBORItem sub;
				assert(QCBORDecode_GetNext(&ctx, &sub) == QCBOR_SUCCESS);
			}
			saw_after = true;
		}
	}
	assert(QCBORDecode_Finish(&ctx) == QCBOR_SUCCESS);
	assert(saw_sid && saw_auth_type && saw_min_mac && purposes == 2);
#ifdef KEYMINT_QTI_KM41
	assert(!saw_attest && !saw_before && !saw_after);
#else
	assert(saw_attest && saw_before && saw_after);
#endif

	/* Reject zero SID. */
	assert(km_qti_encode_generate_disk_key(buf, sizeof(buf), 0, now_ms, &len) == -EINVAL);
}

static void test_hmac_and_timestamp_roundtrip(void)
{
	uint8_t cbor[256];
	QCBOREncodeContext enc;
	QCBOREncode_Init(&enc, (UsefulBuf){ cbor, sizeof(cbor) });
	uint8_t seed[32], nonce[32], mac[32];
	memset(seed, 0x11, sizeof(seed));
	memset(nonce, 0x22, sizeof(nonce));
	memset(mac, 0x33, sizeof(mac));

	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddBytesToMapN(&enc, 41, (UsefulBufC){ seed, sizeof(seed) });
	QCBOREncode_AddBytesToMapN(&enc, 42, (UsefulBufC){ nonce, sizeof(nonce) });
	QCBOREncode_CloseMap(&enc);
	UsefulBufC out;
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);

	struct km_hmac_params hp;
	assert(km_qti_decode_hmac_params(out.ptr, out.len, &hp) == 0);
	assert(hp.seed_size == 32);
	assert(memcmp(hp.seed, seed, 32) == 0);
	assert(memcmp(hp.nonce, nonce, 32) == 0);

	uint8_t req[256];
	size_t req_len = 0;
	assert(km_qti_encode_compute_hmac(req, sizeof(req), &hp, &req_len) == 0);
	assert(req_len > 64);

	/* Compute check decode. */
	QCBOREncode_Init(&enc, (UsefulBuf){ cbor, sizeof(cbor) });
	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddBytesToMapN(&enc, 44, (UsefulBufC){ mac, sizeof(mac) });
	QCBOREncode_CloseMap(&enc);
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);
	assert(km_qti_decode_compute_hmac(out.ptr, out.len) == 0);

	/* Timestamp decode. */
	QCBOREncode_Init(&enc, (UsefulBuf){ cbor, sizeof(cbor) });
	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddUInt64ToMapN(&enc, 47, 0xabcdef1234567890ULL);
	QCBOREncode_AddUInt64ToMapN(&enc, 48, 987654321ULL);
	QCBOREncode_AddBytesToMapN(&enc, 50, (UsefulBufC){ mac, sizeof(mac) });
	QCBOREncode_CloseMap(&enc);
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);

	struct km_timestamp_token tok;
	assert(km_qti_decode_timestamp(out.ptr, out.len, &tok) == 0);
	assert(tok.challenge == 0xabcdef1234567890ULL);
	assert(tok.timestamp == 987654321ULL);
	assert(memcmp(tok.mac, mac, 32) == 0);
}

static void test_begin_update_finish_upgrade_roundtrip(void)
{
	uint8_t buf[1024];
	size_t len = 0;
	struct keymint_key_blob kb = { .size = 32 };
	memset(kb.data, 0xaa, kb.size);
	uint8_t nonce[KEYMINT_GCM_NONCE_SIZE] = { 1,2,3,4,5,6,7,8,9,10,11,12 };
	uint8_t hat[KEYMINT_HAT_SIZE];
	memset(hat, 0x55, sizeof(hat));

	/* Begin encrypt rejects caller nonce; begin decrypt requires caller nonce. */
	assert(km_qti_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_ENCRYPT, &kb, nonce, &len) == -EINVAL);
	assert(km_qti_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_ENCRYPT, &kb, NULL, &len) == 0);
	assert(km_qti_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT, &kb, NULL, &len) == -EINVAL);
	assert(km_qti_encode_begin_gcm(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT, &kb, nonce, &len) == 0);

	/* Decode begin reply with unsigned KM_TAG_NONCE key (as keymaster64 emits)
	 * and a high-bit op_handle serialized as signed int64. */
	QCBOREncodeContext enc;
	QCBOREncode_Init(&enc, (UsefulBuf){ buf, sizeof(buf) });
	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddUInt64ToMapN(&enc, 22, 1);
	QCBOREncode_AddBytesToMapN(&enc, (int64_t)(uint64_t)KM_TAG_NONCE,
				   (UsefulBufC){ nonce, sizeof(nonce) });
	QCBOREncode_AddInt64ToMapN(&enc, 34, (int64_t)0x9122334455667788ULL);
	QCBOREncode_CloseMap(&enc);
	UsefulBufC out;
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);

	uint64_t handle = 0;
	uint8_t got_nonce[KEYMINT_GCM_NONCE_SIZE] = { 0 };
	assert(km_qti_decode_begin_gcm(out.ptr, out.len, KEYMINT_PURPOSE_ENCRYPT,
				       &handle, got_nonce) == 0);
	assert(handle == 0x9122334455667788ULL);
	assert(memcmp(got_nonce, nonce, sizeof(nonce)) == 0);

	/* Update AAD + Update + Finish encode. */
	const uint8_t aad[] = "aad-bytes";
	const uint8_t msg[] = "secret-plaintext";
	assert(km_qti_encode_update_aad(buf, sizeof(buf), handle, aad, sizeof(aad), hat, &len) == 0);
	assert(km_qti_encode_update(buf, sizeof(buf), handle, msg, sizeof(msg), hat, &len) == 0);
	assert(km_qti_encode_finish(buf, sizeof(buf), handle, msg, sizeof(msg), hat, &len) == 0);
	assert(km_qti_encode_abort(buf, sizeof(buf), handle, &len) == 0);
	assert(km_qti_encode_upgrade_key(buf, sizeof(buf), &kb, &len) == 0);
	assert(km_qti_encode_delete_key(buf, sizeof(buf), &kb, &len) == 0);

#ifdef KEYMINT_QTI_KM41
	/* Without a token or input only the operation handle is left. */
	const uint8_t bare[] = { 0xa1, 0x18, 0x22, 0x07 };
	assert(km_qti_encode_finish(buf, sizeof(buf), 7, NULL, 0, NULL, &len) == 0);
	assert(len == sizeof(bare) && memcmp(buf, bare, len) == 0);
	assert(km_qti_encode_update(buf, sizeof(buf), 7, NULL, 0, NULL, &len) == 0);
	assert(len == sizeof(bare) && memcmp(buf, bare, len) == 0);

	/* GENERATE_KEY answers with the bare blob, even one that reads as CBOR. */
	struct keymint_key_blob bare_blob;
	assert(km_qti_decode_generate_key(bare, sizeof(bare), &bare_blob) == 0);
	assert(bare_blob.size == sizeof(bare) &&
	       memcmp(bare_blob.data, bare, sizeof(bare)) == 0);
#endif

	/* Decode finish reply. */
	QCBOREncode_Init(&enc, (UsefulBuf){ buf, sizeof(buf) });
	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddBytesToMapN(&enc, 36, (UsefulBufC){ msg, sizeof(msg) });
	QCBOREncode_CloseMap(&enc);
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);
	uint8_t got[64] = { 0 };
	size_t got_len = 0;
	assert(km_qti_decode_finish(out.ptr, out.len, got, sizeof(got), &got_len) == 0);
	assert(got_len == sizeof(msg) && memcmp(got, msg, sizeof(msg)) == 0);

	/* Decode upgrade reply: raw bytes, CBOR map with key 23, and empty. */
	struct keymint_key_blob up = { 0 };
	assert(km_qti_decode_upgrade_key(buf, 0, &up) == 0 && up.size == 0);
	const uint8_t raw_blob[20] = { 0x01, 0x02, 0x03, 0x04 };
	assert(km_qti_decode_upgrade_key(raw_blob, sizeof(raw_blob), &up) == 0);
	assert(up.size == sizeof(raw_blob) && memcmp(up.data, raw_blob, sizeof(raw_blob)) == 0);

#ifndef KEYMINT_QTI_KM41
	QCBOREncode_Init(&enc, (UsefulBuf){ buf, sizeof(buf) });
	QCBOREncode_OpenMap(&enc);
	QCBOREncode_AddBytesToMapN(&enc, 23, (UsefulBufC){ kb.data, kb.size });
	QCBOREncode_CloseMap(&enc);
	assert(QCBOREncode_Finish(&enc, &out) == QCBOR_SUCCESS);
	assert(km_qti_decode_upgrade_key(out.ptr, out.len, &up) == 0);
	assert(up.size == kb.size && memcmp(up.data, kb.data, kb.size) == 0);
#endif
}

int main(void)
{
	test_command_allowlist();
	test_generate_key_signed_encoding();
	test_hmac_and_timestamp_roundtrip();
	test_begin_update_finish_upgrade_roundtrip();
	printf("test_km_qti: all tests passed\n");
	return 0;
}
