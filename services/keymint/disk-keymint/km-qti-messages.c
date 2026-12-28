/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm numbered-CBOR dialect codec for keymaster64. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "km-qti-messages.h"

#include "qcbor/qcbor_decode.h"
#include "qcbor/qcbor_encode.h"

#include <errno.h>
#include <string.h>

/* Integer map keys from libqtikeymint's KeymasterSerialize. */
enum {
	QTI_K_VERSION		= 11,	/* 0x0b */
	QTI_K_PARAM_COUNT	= 22,	/* 0x16 */
	QTI_K_KEY_BLOB		= 23,	/* 0x17 */
	QTI_K_OP_HANDLE		= 34,	/* 0x22 */
	QTI_K_INPUT		= 35,	/* 0x23 */
	QTI_K_OUTPUT		= 36,	/* 0x24 */
	QTI_K_CONSUMED		= 37,	/* 0x25 */
	QTI_K_SIGNATURE		= 38,	/* 0x26 */
	QTI_K_HMAC_SEED		= 41,	/* 0x29 */
	QTI_K_HMAC_NONCE	= 42,	/* 0x2a */
	QTI_K_HMAC_PARAMS	= 43,	/* 0x2b */
	QTI_K_HMAC_CHECK	= 44,	/* 0x2c */
	QTI_K_CHALLENGE		= 47,	/* 0x2f */
	QTI_K_TIMESTAMP		= 48,	/* 0x30 */
	QTI_K_MAC		= 50,	/* 0x32 */
	QTI_K_ATTEST_KEY	= 51,	/* 0x33 */
	QTI_K_NOT_BEFORE	= 52,	/* 0x34 */
	QTI_K_NOT_AFTER		= 53,	/* 0x35 */
	QTI_K_ISSUER_SUBJECT	= 54,	/* 0x36 */
};

bool km_qti_command_allowed(uint32_t cmd)
{
	switch (cmd) {
	case QTI_KM_CMD_GET_DATE_SUPPORT:
	case QTI_KM_CMD_DELETE_KEY:
	case QTI_KM_CMD_ABORT:
	case QTI_KM_CMD_UPGRADE_KEY:
	case QTI_KM_CMD_CONFIGURE:
	case QTI_KM_CMD_GET_HMAC_SHARING_PARAMETERS:
	case QTI_KM_CMD_COMPUTE_SHARED_HMAC:
	case QTI_KM_CMD_GENERATE_KEY:
	case QTI_KM_CMD_BEGIN:
	case QTI_KM_CMD_UPDATE:
	case QTI_KM_CMD_FINISH:
	case QTI_KM_CMD_UPDATE_AAD:
	case QTI_KM_CMD_GENERATE_TIMESTAMP:
	case QTI_KM_CMD_SET_VERSION:
	case QTI_KM4_CMD_GENERATE_KEY:
	case QTI_KM4_CMD_BEGIN:
	case QTI_KM4_CMD_UPDATE:
	case QTI_KM4_CMD_FINISH:
		return true;
	default:
		return false;
	}
}

static int finish_encode(QCBOREncodeContext *ctx, size_t *out_len)
{
	UsefulBufC out = { NULL, 0 };
	QCBORError err = QCBOREncode_Finish(ctx, &out);
	if (err == QCBOR_ERR_BUFFER_TOO_SMALL)
		return -EMSGSIZE;
	if (err != QCBOR_SUCCESS)
		return -EINVAL;
	*out_len = out.len;
	return 0;
}

static int add_param(QCBOREncodeContext *ctx, const struct km_param *p)
{
	if (!p || km_tag_forbidden(p->tag))
		return -EPERM;

	int64_t key = (int64_t)(int32_t)p->tag;
	uint32_t type = p->tag & KM_TYPE_MASK;
	switch (type) {
	case KM_ENUM:
	case KM_ENUM_REP:
	case KM_UINT:
	case KM_UINT_REP:
		QCBOREncode_AddInt64ToMapN(ctx, key, (int64_t)(uint64_t)(uint32_t)p->u64);
		return 0;
	case KM_ULONG:
	case KM_DATE:
	case KM_ULONG_REP:
		QCBOREncode_AddInt64ToMapN(ctx, key, (int64_t)p->u64);
		return 0;
	case KM_BOOL:
		QCBOREncode_AddBoolToMapN(ctx, key, true);
		return 0;
	case KM_BIGNUM:
	case KM_BYTES:
		if (p->bytes_len && !p->bytes)
			return -EINVAL;
		QCBOREncode_AddBytesToMapN(ctx, key,
					   (UsefulBufC){ p->bytes, p->bytes_len });
		return 0;
	default:
		return -EINVAL;
	}
}

static int add_param_list(QCBOREncodeContext *ctx, const struct km_param *params,
	size_t count)
{
	QCBOREncode_AddUInt64ToMapN(ctx, QTI_K_PARAM_COUNT, count);
	for (size_t i = 0; i < count; i++) {
		int ret = add_param(ctx, &params[i]);
		if (ret)
			return ret;
	}
	return 0;
}

static bool label_is_int(const QCBORItem *item, int64_t *val_out)
{
	if (item->uLabelType == QCBOR_TYPE_INT64) {
		*val_out = item->label.int64;
		return true;
	}
	if (item->uLabelType == QCBOR_TYPE_UINT64 &&
	    item->label.uint64 <= (uint64_t)INT64_MAX) {
		*val_out = (int64_t)item->label.uint64;
		return true;
	}
	return false;
}

static bool item_is_uint(const QCBORItem *item, uint64_t *val_out)
{
	if (item->uDataType == QCBOR_TYPE_UINT64) {
		*val_out = item->val.uint64;
		return true;
	}
	if (item->uDataType == QCBOR_TYPE_INT64 && item->val.int64 >= 0) {
		*val_out = (uint64_t)item->val.int64;
		return true;
	}
	return false;
}

/* Raw 64-bit integer value (e.g. random op_handle or challenge) whether the
 * TA serialized it with AddUInt64 or AddInt64. */
static bool item_as_u64(const QCBORItem *item, uint64_t *val_out)
{
	if (item->uDataType == QCBOR_TYPE_UINT64) {
		*val_out = item->val.uint64;
		return true;
	}
	if (item->uDataType == QCBOR_TYPE_INT64) {
		*val_out = (uint64_t)item->val.int64;
		return true;
	}
	return false;
}

/* Skip any nested array/map children beneath an item at nesting level `level`. */
static int skip_nested(QCBORDecodeContext *ctx, const QCBORItem *item)
{
	if (item->uDataType != QCBOR_TYPE_ARRAY &&
	    item->uDataType != QCBOR_TYPE_MAP)
		return 0;

	uint8_t parent_level = item->uNestingLevel;
	QCBORItem sub;
	while (item->uNextNestLevel > parent_level) {
		if (QCBORDecode_GetNext(ctx, &sub) != QCBOR_SUCCESS)
			return -EPROTO;
		if (sub.uNextNestLevel <= parent_level)
			break;
	}
	return 0;
}

int km_qti_encode_set_version(uint8_t *buf, size_t cap, uint64_t version,
	size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_VERSION, version);
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_encode_configure(uint8_t *buf, size_t cap, uint32_t os_version,
	uint32_t os_patchlevel, uint32_t vendor_patchlevel, size_t *out_len)
{
	if (!buf || !out_len || !os_version || !os_patchlevel || !vendor_patchlevel)
		return -EINVAL;

	struct km_param params[3] = {
		{ .tag = KM_TAG_OS_VERSION, .u64 = os_version },
		{ .tag = KM_TAG_OS_PATCHLEVEL, .u64 = os_patchlevel },
		{ .tag = KM_TAG_VENDOR_PATCHLEVEL, .u64 = vendor_patchlevel },
	};

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	int ret = add_param_list(&ctx, params, 3);
	if (ret)
		return ret;
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_encode_empty_map(uint8_t *buf, size_t cap, size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_hmac_params(const uint8_t *buf, size_t len,
	struct km_hmac_params *out)
{
	if (!buf || !len || !out)
		return -EINVAL;
	memset(out, 0, sizeof(*out));

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	bool have_nonce = false;
	bool have_seed = false;
	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_HMAC_SEED) {
			if (have_seed || it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len > KM_HMAC_SEED_MAX)
				return -EPROTO;
			if (it.val.string.len)
				memcpy(out->seed, it.val.string.ptr, it.val.string.len);
			out->seed_size = (uint32_t)it.val.string.len;
			have_seed = true;
		} else if (key == QTI_K_HMAC_NONCE) {
			if (have_nonce || it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len != KM_HMAC_NONCE_SIZE)
				return -EPROTO;
			memcpy(out->nonce, it.val.string.ptr, KM_HMAC_NONCE_SIZE);
			have_nonce = true;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS || !have_nonce) {
		keymint_clear(out, sizeof(*out));
		return -EPROTO;
	}
	return 0;
}

int km_qti_encode_compute_hmac(uint8_t *buf, size_t cap,
	const struct km_hmac_params *params, size_t *out_len)
{
	if (!buf || !params || !out_len ||
	    (params->seed_size != 0 && params->seed_size != 32u))
		return -EINVAL;

	uint8_t element[64] = { 0 };
	if (params->seed_size == 32u)
		memcpy(element, params->seed, 32u);
	memcpy(element + 32u, params->nonce, 32u);

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_HMAC_PARAMS,
				   (UsefulBufC){ element, sizeof(element) });
	QCBOREncode_CloseMap(&ctx);
	keymint_clear(element, sizeof(element));
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_compute_hmac(const uint8_t *buf, size_t len)
{
	if (!buf || !len)
		return -EINVAL;

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	bool have_check = false;
	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_HMAC_CHECK) {
			if (have_check || it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len != KM_HMAC_MAC_SIZE)
				return -EPROTO;
			have_check = true;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS || !have_check)
		return -EPROTO;
	return 0;
}

int km_qti_encode_timestamp(uint8_t *buf, size_t cap, uint64_t challenge,
	size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_CHALLENGE, challenge);
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_timestamp(const uint8_t *buf, size_t len,
	struct km_timestamp_token *out)
{
	if (!buf || !len || !out)
		return -EINVAL;
	memset(out, 0, sizeof(*out));

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	bool have_ch = false, have_ts = false, have_mac = false;
	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_CHALLENGE) {
			if (have_ch || !item_is_uint(&it, &out->challenge))
				return -EPROTO;
			have_ch = true;
		} else if (key == QTI_K_TIMESTAMP) {
			if (have_ts || !item_is_uint(&it, &out->timestamp))
				return -EPROTO;
			have_ts = true;
		} else if (key == QTI_K_MAC) {
			if (have_mac || it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len != KM_HMAC_MAC_SIZE)
				return -EPROTO;
			memcpy(out->mac, it.val.string.ptr, KM_HMAC_MAC_SIZE);
			have_mac = true;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS ||
	    !have_ch || !have_ts || !have_mac) {
		keymint_clear(out, sizeof(*out));
		return -EPROTO;
	}
	out->security_level = 1u;
	return 0;
}

int km_qti_encode_generate_disk_key(uint8_t *buf, size_t cap, bool keymaster4,
	uint64_t secure_user_id, uint64_t creation_time_ms, size_t *out_len)
{
	if (!buf || !secure_user_id || !out_len)
		return -EINVAL;

	/* AES-256-GCM bound to secure_user_id + HW_AUTH_PASSWORD, no auth
	 * timeout (fresh Gatekeeper HAT required per use). Never requests
	 * RollbackResistance or NoAuthRequired. */
	struct km_param params[10];
	size_t n = 0;
	params[n++] = (struct km_param){ .tag = KM_TAG_ALGORITHM, .u64 = KM_ALGORITHM_AES };
	params[n++] = (struct km_param){ .tag = KM_TAG_KEY_SIZE, .u64 = 256u };
	params[n++] = (struct km_param){ .tag = KM_TAG_PURPOSE, .u64 = KEYMINT_PURPOSE_ENCRYPT };
	params[n++] = (struct km_param){ .tag = KM_TAG_PURPOSE, .u64 = KEYMINT_PURPOSE_DECRYPT };
	params[n++] = (struct km_param){ .tag = KM_TAG_BLOCK_MODE, .u64 = KM_MODE_GCM };
	params[n++] = (struct km_param){ .tag = KM_TAG_PADDING, .u64 = KM_PAD_NONE };
	params[n++] = (struct km_param){ .tag = KM_TAG_MIN_MAC_LENGTH, .u64 = KEYMINT_GCM_TAG_BITS };
	params[n++] = (struct km_param){ .tag = KM_TAG_USER_SECURE_ID, .u64 = secure_user_id };
	params[n++] = (struct km_param){ .tag = KM_TAG_USER_AUTH_TYPE, .u64 = KM_HW_AUTH_PASSWORD };
	if (creation_time_ms)
		params[n++] = (struct km_param){ .tag = KM_TAG_CREATION_DATETIME, .u64 = creation_time_ms };

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	int ret = add_param_list(&ctx, params, n);
	if (ret)
		return ret;

	if (keymaster4) {
		QCBOREncode_CloseMap(&ctx);
		return finish_encode(&ctx, out_len);
	}

	/* Empty attestation key map (key 51) and zeroed tztm arrays (keys 52, 53),
	 * matching KeymasterSerialize::serializeKeymintGenerateKey(). */
	QCBOREncode_OpenMapInMapN(&ctx, QTI_K_ATTEST_KEY);
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_KEY_BLOB, (UsefulBufC){ NULL, 0 });
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_PARAM_COUNT, 0);
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_ISSUER_SUBJECT, (UsefulBufC){ NULL, 0 });
	QCBOREncode_CloseMap(&ctx);

	QCBOREncode_OpenArrayInMapN(&ctx, QTI_K_NOT_BEFORE);
	for (int i = 0; i < 9; i++)
		QCBOREncode_AddInt64(&ctx, 0);
	QCBOREncode_CloseArray(&ctx);

	QCBOREncode_OpenArrayInMapN(&ctx, QTI_K_NOT_AFTER);
	for (int i = 0; i < 9; i++)
		QCBOREncode_AddInt64(&ctx, 0);
	QCBOREncode_CloseArray(&ctx);

	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_generate_key(const uint8_t *buf, size_t len, bool keymaster4,
	struct keymint_key_blob *key_out)
{
	if (!buf || !len || !key_out)
		return -EINVAL;
	keymint_clear(key_out, sizeof(*key_out));

	if (keymaster4) {
		if (len > KEYMINT_KEY_BLOB_MAX)
			return -EPROTO;
		memcpy(key_out->data, buf, len);
		key_out->size = len;
		return 0;
	}

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	bool have_blob = false;
	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_KEY_BLOB) {
			if (have_blob || it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len == 0 ||
			    it.val.string.len > KEYMINT_KEY_BLOB_MAX)
				return -EPROTO;
			memcpy(key_out->data, it.val.string.ptr, it.val.string.len);
			key_out->size = it.val.string.len;
			have_blob = true;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret) {
				keymint_clear(key_out, sizeof(*key_out));
				return ret;
			}
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS || !have_blob) {
		keymint_clear(key_out, sizeof(*key_out));
		return -EPROTO;
	}
	return 0;
}

int km_qti_encode_begin_gcm(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len)
{
	if (!buf || !key || !key->size || key->size > KEYMINT_KEY_BLOB_MAX || !out_len)
		return -EINVAL;
	if (purpose == KEYMINT_PURPOSE_ENCRYPT) {
		if (nonce_in)
			return -EINVAL;
	} else if (purpose == KEYMINT_PURPOSE_DECRYPT) {
		if (!nonce_in)
			return -EINVAL;
	} else {
		return -EINVAL;
	}

	/* KeymasterSerialize::serializeClientBegin appends KM_TAG_PURPOSE
	 * into the parameter list and puts the key blob at key 23. */
	struct km_param params[5];
	size_t n = 0;
	params[n++] = (struct km_param){ .tag = KM_TAG_BLOCK_MODE, .u64 = KM_MODE_GCM };
	params[n++] = (struct km_param){ .tag = KM_TAG_PADDING, .u64 = KM_PAD_NONE };
	params[n++] = (struct km_param){ .tag = KM_TAG_MAC_LENGTH, .u64 = KEYMINT_GCM_TAG_BITS };
	if (nonce_in) {
		params[n++] = (struct km_param){
			.tag = KM_TAG_NONCE,
			.bytes = nonce_in,
			.bytes_len = KEYMINT_GCM_NONCE_SIZE,
		};
	}
	params[n++] = (struct km_param){ .tag = KM_TAG_PURPOSE, .u64 = (uint64_t)purpose };

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	int ret = add_param_list(&ctx, params, n);
	if (ret)
		return ret;
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_KEY_BLOB,
				   (UsefulBufC){ key->data, key->size });
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_begin_gcm(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE])
{
	if (!buf || !len || !op_handle)
		return -EINVAL;
	if (purpose == KEYMINT_PURPOSE_ENCRYPT && !nonce_out)
		return -EINVAL;
	*op_handle = 0;
	if (nonce_out)
		memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	bool have_handle = false;
	bool have_nonce = false;
	const int64_t nonce_key_u = (int64_t)(uint64_t)KM_TAG_NONCE;
	const int64_t nonce_key_s = (int64_t)(int32_t)KM_TAG_NONCE;

	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_OP_HANDLE) {
			if (have_handle || !item_as_u64(&it, op_handle))
				return -EPROTO;
			have_handle = true;
		} else if (key == nonce_key_u || key == nonce_key_s) {
			if (it.uDataType != QCBOR_TYPE_BYTE_STRING ||
			    it.val.string.len != KEYMINT_GCM_NONCE_SIZE)
				return -EPROTO;
			if (nonce_out)
				memcpy(nonce_out, it.val.string.ptr, KEYMINT_GCM_NONCE_SIZE);
			have_nonce = true;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS || !have_handle || !*op_handle) {
		*op_handle = 0;
		if (nonce_out)
			memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
		return -EPROTO;
	}
	if (purpose == KEYMINT_PURPOSE_ENCRYPT && !have_nonce) {
		*op_handle = 0;
		if (nonce_out)
			memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
		return -EPROTO;
	}
	return 0;
}

int km_qti_encode_update_aad(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !op_handle || !aad || !aad_size || aad_size > KEYMINT_AAD_MAX ||
	    !out_len)
		return -EINVAL;

	struct km_param params[2];
	size_t n = 0;
	params[n++] = (struct km_param){
		.tag = KM_TAG_ASSOCIATED_DATA,
		.bytes = aad,
		.bytes_len = aad_size,
	};
	if (auth_token) {
		params[n++] = (struct km_param){
			.tag = KM_TAG_AUTH_TOKEN,
			.bytes = auth_token,
			.bytes_len = KEYMINT_HAT_SIZE,
		};
	}

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_OP_HANDLE, op_handle);
	int ret = add_param_list(&ctx, params, n);
	if (ret)
		return ret;
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

/* The parameter list of UPDATE and FINISH: associated data, auth token. */
static int add_operation_params(QCBOREncodeContext *ctx,
	const uint8_t *aad, size_t aad_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE])
{
	struct km_param params[2];
	size_t n = 0;

	if (aad_size)
		params[n++] = (struct km_param){
			.tag = KM_TAG_ASSOCIATED_DATA,
			.bytes = aad,
			.bytes_len = aad_size,
		};
	if (auth_token)
		params[n++] = (struct km_param){
			.tag = KM_TAG_AUTH_TOKEN,
			.bytes = auth_token,
			.bytes_len = KEYMINT_HAT_SIZE,
		};
	if (n)
		return add_param_list(ctx, params, n);
	QCBOREncode_AddUInt64ToMapN(ctx, QTI_K_PARAM_COUNT, 0);
	return 0;
}

int km_qti_encode_update(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !op_handle || !out_len || input_size > KEYMINT_DATA_MAX ||
	    (input_size && !input) || aad_size > KEYMINT_AAD_MAX ||
	    (aad_size && !aad))
		return -EINVAL;

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_OP_HANDLE, op_handle);
	int ret = add_operation_params(&ctx, aad, aad_size, auth_token);
	if (ret)
		return ret;
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_INPUT,
				   (UsefulBufC){ input_size ? input : NULL, input_size });
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_update(const uint8_t *buf, size_t len, size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size)
{
	if (!buf || !consumed || !output_size)
		return -EINVAL;
	*consumed = 0;
	*output_size = 0;
	if (!len)
		return 0;

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_CONSUMED) {
			uint64_t c = 0;
			if (!item_is_uint(&it, &c) || c > KEYMINT_DATA_MAX)
				return -EPROTO;
			*consumed = (size_t)c;
		} else if (key == QTI_K_OUTPUT) {
			if (it.uDataType != QCBOR_TYPE_BYTE_STRING)
				return -EPROTO;
			if (it.val.string.len > output_cap)
				return -EMSGSIZE;
			if (it.val.string.len) {
				if (!output)
					return -EINVAL;
				memcpy(output, it.val.string.ptr, it.val.string.len);
			}
			*output_size = it.val.string.len;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS)
		return -EPROTO;
	return 0;
}

int km_qti_encode_finish(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !op_handle || !out_len || input_size > KEYMINT_DATA_MAX ||
	    (input_size && !input) || aad_size > KEYMINT_AAD_MAX ||
	    (aad_size && !aad))
		return -EINVAL;

	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_OP_HANDLE, op_handle);
	int ret = add_operation_params(&ctx, aad, aad_size, auth_token);
	if (ret)
		return ret;
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_INPUT,
				   (UsefulBufC){ input_size ? input : NULL, input_size });
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_SIGNATURE, (UsefulBufC){ NULL, 0 });
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_finish(const uint8_t *buf, size_t len,
	uint8_t *output, size_t output_cap, size_t *output_size)
{
	if (!buf || !output_size)
		return -EINVAL;
	*output_size = 0;
	if (!len)
		return 0;

	QCBORDecodeContext ctx;
	QCBORDecode_Init(&ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem top;
	if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
	    top.uDataType != QCBOR_TYPE_MAP)
		return -EPROTO;

	for (uint16_t i = 0; i < top.val.uCount; i++) {
		QCBORItem it;
		int64_t key = 0;
		if (QCBORDecode_GetNext(&ctx, &it) != QCBOR_SUCCESS ||
		    !label_is_int(&it, &key))
			return -EPROTO;
		if (key == QTI_K_OUTPUT) {
			if (it.uDataType != QCBOR_TYPE_BYTE_STRING)
				return -EPROTO;
			if (it.val.string.len > output_cap)
				return -EMSGSIZE;
			if (it.val.string.len) {
				if (!output)
					return -EINVAL;
				memcpy(output, it.val.string.ptr, it.val.string.len);
			}
			*output_size = it.val.string.len;
		} else {
			int ret = skip_nested(&ctx, &it);
			if (ret)
				return ret;
		}
	}
	if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS)
		return -EPROTO;
	return 0;
}

int km_qti_encode_abort(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len)
{
	if (!buf || !op_handle || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_OP_HANDLE, op_handle);
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_encode_upgrade_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key || !key->size || key->size > KEYMINT_KEY_BLOB_MAX || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddUInt64ToMapN(&ctx, QTI_K_PARAM_COUNT, 0);
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_KEY_BLOB,
				   (UsefulBufC){ key->data, key->size });
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}

int km_qti_decode_upgrade_key(const uint8_t *buf, size_t len,
	struct keymint_key_blob *upgraded_out)
{
	if (!buf || !upgraded_out)
		return -EINVAL;
	keymint_clear(upgraded_out, sizeof(*upgraded_out));
	if (!len)
		return 0;

	/* On KeyMint 2 (isOldKeyblob() == false), keymaster64 returns the
	 * upgraded keyblob directly in the response payload, or a CBOR map
	 * containing key 23 on older TAs. If the response decodes cleanly as
	 * a CBOR map with key 23, extract key 23; otherwise copy raw bytes. */
	if (km_qti_decode_generate_key(buf, len, false, upgraded_out) == 0)
		return 0;
	if (len > KEYMINT_KEY_BLOB_MAX)
		return -EMSGSIZE;
	memcpy(upgraded_out->data, buf, len);
	upgraded_out->size = len;
	return 0;
}

int km_qti_encode_delete_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key || !key->size || key->size > KEYMINT_KEY_BLOB_MAX || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	QCBOREncode_Init(&ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenMap(&ctx);
	QCBOREncode_AddBytesToMapN(&ctx, QTI_K_KEY_BLOB,
				   (UsefulBufC){ key->data, key->size });
	QCBOREncode_CloseMap(&ctx);
	return finish_encode(&ctx, out_len);
}
