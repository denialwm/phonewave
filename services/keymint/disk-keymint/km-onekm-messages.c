/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm OneKeyMint kmr-wire codec for the disk-key subset
 * (km-onekm-messages.h). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "km-onekm-messages.h"
#include "km-messages.h"

#include "qcbor/qcbor_encode.h"
#include "qcbor/qcbor_spiffy_decode.h"

#include <errno.h>
#include <string.h>

bool km_onekm_op_allowed(uint32_t op)
{
	switch (op) {
	case ONEKM_OP_GET_HARDWARE_INFO:
	case ONEKM_OP_GENERATE_KEY:
	case ONEKM_OP_UPGRADE_KEY:
	case ONEKM_OP_DELETE_KEY:
	case ONEKM_OP_BEGIN:
	case ONEKM_OP_UPDATE_AAD:
	case ONEKM_OP_UPDATE:
	case ONEKM_OP_FINISH:
	case ONEKM_OP_ABORT:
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

static void open_request(QCBOREncodeContext *ctx, uint8_t *buf, size_t cap,
	uint32_t op)
{
	QCBOREncode_Init(ctx, (UsefulBuf){ buf, cap });
	QCBOREncode_OpenArray(ctx);
	QCBOREncode_AddUInt64(ctx, op);
	QCBOREncode_OpenArray(ctx);
}

static int close_request(QCBOREncodeContext *ctx, size_t *out_len)
{
	QCBOREncode_CloseArray(ctx);
	QCBOREncode_CloseArray(ctx);
	return finish_encode(ctx, out_len);
}

/* KeyParam: [tag as i32, value]. Integers for enum and uint tags, an
 * unsigned integer for ULONG tags, a byte string for BYTES tags. */
static int add_param_int(QCBOREncodeContext *ctx, uint32_t tag, uint64_t value)
{
	if (km_tag_forbidden(tag))
		return -EPERM;
	QCBOREncode_OpenArray(ctx);
	QCBOREncode_AddInt64(ctx, (int64_t)(int32_t)tag);
	QCBOREncode_AddUInt64(ctx, value);
	QCBOREncode_CloseArray(ctx);
	return 0;
}

static int add_param_bytes(QCBOREncodeContext *ctx, uint32_t tag,
	const uint8_t *data, size_t size)
{
	if (km_tag_forbidden(tag))
		return -EPERM;
	QCBOREncode_OpenArray(ctx);
	QCBOREncode_AddInt64(ctx, (int64_t)(int32_t)tag);
	QCBOREncode_AddBytes(ctx, (UsefulBufC){ data, size });
	QCBOREncode_CloseArray(ctx);
	return 0;
}

static uint64_t le64(const uint8_t *p)
{
	uint64_t v = 0;
	for (unsigned i = 0; i < 8; i++)
		v |= (uint64_t)p[i] << (8u * i);
	return v;
}

static uint64_t be64(const uint8_t *p)
{
	uint64_t v = 0;
	for (unsigned i = 0; i < 8; i++)
		v = (v << 8) | p[i];
	return v;
}

static uint32_t be32(const uint8_t *p)
{
	return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
	       ((uint32_t)p[2] << 8) | p[3];
}

/* Option<HardwareAuthToken> from Gatekeeper's 69-byte hw_auth_token_t:
 * version 0, challenge, user_id, authenticator_id (host order), type and
 * timestamp (network order), 32-byte HMAC. kmr-wire's HardwareAuthToken is
 * [challenge, user_id, authenticator_id, type, [milliseconds], mac]; the TA
 * rebuilds the same MAC input from these fields. */
static int add_auth_token(QCBOREncodeContext *ctx,
	const uint8_t token[KEYMINT_HAT_SIZE])
{
	QCBOREncode_OpenArray(ctx);
	if (token) {
		if (token[0] != 0)
			return -EINVAL;
		QCBOREncode_OpenArray(ctx);
		QCBOREncode_AddInt64(ctx, (int64_t)le64(token + 1));
		QCBOREncode_AddInt64(ctx, (int64_t)le64(token + 9));
		QCBOREncode_AddInt64(ctx, (int64_t)le64(token + 17));
		QCBOREncode_AddInt64(ctx, (int64_t)(int32_t)be32(token + 25));
		QCBOREncode_OpenArray(ctx);
		QCBOREncode_AddInt64(ctx, (int64_t)be64(token + 29));
		QCBOREncode_CloseArray(ctx);
		QCBOREncode_AddBytes(ctx, (UsefulBufC){ token + 37, 32 });
		QCBOREncode_CloseArray(ctx);
	}
	QCBOREncode_CloseArray(ctx);
	return 0;
}

static void add_none(QCBOREncodeContext *ctx)
{
	QCBOREncode_OpenArray(ctx);
	QCBOREncode_CloseArray(ctx);
}

static bool key_valid(const struct keymint_key_blob *key)
{
	return key && key->size && key->size <= KEYMINT_KEY_BLOB_MAX;
}

int km_onekm_encode_get_hardware_info(uint8_t *buf, size_t cap, size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_GET_HARDWARE_INFO);
	return close_request(&ctx, out_len);
}

int km_onekm_encode_generate_disk_key(uint8_t *buf, size_t cap,
	uint64_t secure_user_id, size_t *out_len)
{
	if (!buf || !secure_user_id || !out_len)
		return -EINVAL;

	/* AES-256-GCM bound to secure_user_id + HW_AUTH_PASSWORD, no auth
	 * timeout (a fresh Gatekeeper token per operation). Never asks for
	 * RollbackResistance, NoAuthRequired or an attestation key. */
	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_GENERATE_KEY);
	QCBOREncode_OpenArray(&ctx);
	int ret = add_param_int(&ctx, KM_TAG_ALGORITHM, KM_ALGORITHM_AES);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_KEY_SIZE, 256u);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_PURPOSE, KEYMINT_PURPOSE_ENCRYPT);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_PURPOSE, KEYMINT_PURPOSE_DECRYPT);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_BLOCK_MODE, KM_MODE_GCM);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_PADDING, KM_PAD_NONE);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_MIN_MAC_LENGTH, KEYMINT_GCM_TAG_BITS);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_USER_SECURE_ID, secure_user_id);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_USER_AUTH_TYPE, KM_HW_AUTH_PASSWORD);
	if (ret)
		return ret;
	QCBOREncode_CloseArray(&ctx);
	add_none(&ctx); /* attestation_key */
	return close_request(&ctx, out_len);
}

int km_onekm_encode_begin_gcm(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len)
{
	if (!buf || !key_valid(key) || !out_len)
		return -EINVAL;
	if (purpose == KEYMINT_PURPOSE_ENCRYPT ? nonce_in != NULL :
	    purpose == KEYMINT_PURPOSE_DECRYPT ? nonce_in == NULL : true)
		return -EINVAL;

	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_BEGIN);
	QCBOREncode_AddInt64(&ctx, purpose);
	QCBOREncode_AddBytes(&ctx, (UsefulBufC){ key->data, key->size });
	QCBOREncode_OpenArray(&ctx);
	int ret = add_param_int(&ctx, KM_TAG_BLOCK_MODE, KM_MODE_GCM);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_PADDING, KM_PAD_NONE);
	if (!ret) ret = add_param_int(&ctx, KM_TAG_MAC_LENGTH, KEYMINT_GCM_TAG_BITS);
	if (!ret && nonce_in)
		ret = add_param_bytes(&ctx, KM_TAG_NONCE, nonce_in,
				      KEYMINT_GCM_NONCE_SIZE);
	if (ret)
		return ret;
	QCBOREncode_CloseArray(&ctx);
	add_none(&ctx); /* auth_token: given per operation in Update/Finish */
	return close_request(&ctx, out_len);
}

int km_onekm_encode_update(uint8_t *buf, size_t cap, uint32_t op,
	uint64_t op_handle, const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	size_t max = op == ONEKM_OP_UPDATE_AAD ? KEYMINT_AAD_MAX :
		     op == ONEKM_OP_UPDATE ? KEYMINT_DATA_MAX : 0;
	if (!buf || !op_handle || !out_len || !max || input_size > max ||
	    (input_size && !input))
		return -EINVAL;

	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, op);
	QCBOREncode_AddInt64(&ctx, (int64_t)op_handle);
	QCBOREncode_AddBytes(&ctx, (UsefulBufC){ input, input_size });
	int ret = add_auth_token(&ctx, auth_token);
	if (ret)
		return ret;
	add_none(&ctx); /* timestamp_token */
	return close_request(&ctx, out_len);
}

int km_onekm_encode_finish(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !op_handle || !out_len || input_size > KEYMINT_DATA_MAX ||
	    (input_size && !input))
		return -EINVAL;

	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_FINISH);
	QCBOREncode_AddInt64(&ctx, (int64_t)op_handle);
	QCBOREncode_OpenArray(&ctx); /* Option<input> */
	if (input_size)
		QCBOREncode_AddBytes(&ctx, (UsefulBufC){ input, input_size });
	QCBOREncode_CloseArray(&ctx);
	add_none(&ctx); /* signature */
	int ret = add_auth_token(&ctx, auth_token);
	if (ret)
		return ret;
	add_none(&ctx); /* timestamp_token */
	add_none(&ctx); /* confirmation_token */
	return close_request(&ctx, out_len);
}

int km_onekm_encode_abort(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len)
{
	if (!buf || !op_handle || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_ABORT);
	QCBOREncode_AddInt64(&ctx, (int64_t)op_handle);
	return close_request(&ctx, out_len);
}

int km_onekm_encode_upgrade_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key_valid(key) || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_UPGRADE_KEY);
	QCBOREncode_AddBytes(&ctx, (UsefulBufC){ key->data, key->size });
	add_none(&ctx); /* upgrade_params: an empty Vec */
	return close_request(&ctx, out_len);
}

int km_onekm_encode_delete_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key_valid(key) || !out_len)
		return -EINVAL;
	QCBOREncodeContext ctx;
	open_request(&ctx, buf, cap, ONEKM_OP_DELETE_KEY);
	QCBOREncode_AddBytes(&ctx, (UsefulBufC){ key->data, key->size });
	return close_request(&ctx, out_len);
}

/* Enter [error_code, [[op, <response struct>]]] up to the response struct,
 * itself entered as an array. A nonzero error_code returns its errno and
 * sets *km_error. */
static int enter_reply(QCBORDecodeContext *ctx, const uint8_t *buf, size_t len,
	uint32_t op, int32_t *km_error, QCBORItem *fields)
{
	*km_error = 0;
	if (!buf || !len)
		return -EPROTO;
	QCBORDecode_Init(ctx, (UsefulBufC){ buf, len }, QCBOR_DECODE_MODE_NORMAL);
	QCBORItem item;
	int64_t err = 0;
	QCBORDecode_EnterArray(ctx, &item);
	if (QCBORDecode_GetError(ctx) || item.val.uCount != 2)
		return -EPROTO;
	QCBORDecode_GetInt64(ctx, &err);
	if (QCBORDecode_GetError(ctx) || err < INT32_MIN || err > 0)
		return -EPROTO;
	if (err) {
		*km_error = (int32_t)err;
		return km_error_to_errno((int32_t)err);
	}
	QCBORDecode_EnterArray(ctx, &item);
	if (QCBORDecode_GetError(ctx) || item.val.uCount != 1)
		return -EPROTO;
	QCBORDecode_EnterArray(ctx, &item);
	if (QCBORDecode_GetError(ctx) || item.val.uCount != 2)
		return -EPROTO;
	uint64_t got = 0;
	QCBORDecode_GetUInt64(ctx, &got);
	if (QCBORDecode_GetError(ctx) || got != op)
		return -EPROTO;
	QCBORDecode_EnterArray(ctx, fields);
	if (QCBORDecode_GetError(ctx))
		return -EPROTO;
	return 0;
}

static int leave_reply(QCBORDecodeContext *ctx)
{
	/* fields, rsp pair, option, top. */
	for (int i = 0; i < 4; i++)
		QCBORDecode_ExitArray(ctx);
	return QCBORDecode_Finish(ctx) == QCBOR_SUCCESS ? 0 : -EPROTO;
}

static int copy_text(QCBORDecodeContext *ctx, char *out, size_t cap)
{
	UsefulBufC s = { NULL, 0 };
	QCBORDecode_GetTextString(ctx, &s);
	if (QCBORDecode_GetError(ctx))
		return -EPROTO;
	size_t n = s.len < cap - 1 ? s.len : cap - 1;
	if (n)
		memcpy(out, s.ptr, n);
	out[n] = 0;
	return 0;
}

int km_onekm_decode_get_hardware_info(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_hw_info *info)
{
	if (!km_error || !info)
		return -EINVAL;
	memset(info, 0, sizeof(*info));
	QCBORDecodeContext ctx;
	QCBORItem fields, item;
	int ret = enter_reply(&ctx, buf, len, ONEKM_OP_GET_HARDWARE_INFO,
			      km_error, &fields);
	if (ret)
		return ret;
	if (fields.val.uCount != 1)
		return -EPROTO;
	QCBORDecode_EnterArray(&ctx, &item);
	if (QCBORDecode_GetError(&ctx) || item.val.uCount != 5)
		return -EPROTO;
	int64_t version = 0, level = 0;
	bool timestamp = false;
	QCBORDecode_GetInt64(&ctx, &version);
	QCBORDecode_GetInt64(&ctx, &level);
	if (copy_text(&ctx, info->name, sizeof(info->name)) ||
	    copy_text(&ctx, info->author, sizeof(info->author)))
		return -EPROTO;
	QCBORDecode_GetBool(&ctx, &timestamp);
	QCBORDecode_ExitArray(&ctx);
	if (QCBORDecode_GetError(&ctx) || version < 0 || version > UINT32_MAX ||
	    level < 0 || level > UINT32_MAX)
		return -EPROTO;
	info->version = (uint32_t)version;
	info->security_level = (uint32_t)level;
	info->timestamp_token_required = timestamp;
	return leave_reply(&ctx);
}

int km_onekm_decode_generate_key(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_key_blob *key_out)
{
	if (!km_error || !key_out)
		return -EINVAL;
	keymint_clear(key_out, sizeof(*key_out));
	QCBORDecodeContext ctx;
	QCBORItem fields, item;
	int ret = enter_reply(&ctx, buf, len, ONEKM_OP_GENERATE_KEY, km_error,
			      &fields);
	if (ret)
		return ret;
	if (fields.val.uCount != 1)
		return -EPROTO;
	/* KeyCreationResult: [key_blob, key_characteristics, certificate_chain] */
	QCBORDecode_EnterArray(&ctx, &item);
	if (QCBORDecode_GetError(&ctx) || item.val.uCount != 3)
		return -EPROTO;
	UsefulBufC blob = { NULL, 0 };
	QCBORDecode_GetByteString(&ctx, &blob);
	if (QCBORDecode_GetError(&ctx) || !blob.len ||
	    blob.len > KEYMINT_KEY_BLOB_MAX)
		return -EPROTO;
	memcpy(key_out->data, blob.ptr, blob.len);
	key_out->size = blob.len;
	QCBORDecode_VGetNextConsume(&ctx, &item);
	QCBORDecode_VGetNextConsume(&ctx, &item);
	QCBORDecode_ExitArray(&ctx);
	ret = leave_reply(&ctx);
	if (ret)
		keymint_clear(key_out, sizeof(*key_out));
	return ret;
}

int km_onekm_decode_begin_gcm(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, int32_t *km_error, uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE])
{
	if (!km_error || !op_handle)
		return -EINVAL;
	*op_handle = 0;
	if (nonce_out)
		memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
	if (purpose == KEYMINT_PURPOSE_ENCRYPT && !nonce_out)
		return -EINVAL;

	QCBORDecodeContext ctx;
	QCBORItem fields, item, params;
	int ret = enter_reply(&ctx, buf, len, ONEKM_OP_BEGIN, km_error, &fields);
	if (ret)
		return ret;
	if (fields.val.uCount != 1)
		return -EPROTO;
	/* InternalBeginResult: [challenge, params, op_handle] */
	QCBORDecode_EnterArray(&ctx, &item);
	if (QCBORDecode_GetError(&ctx) || item.val.uCount != 3)
		return -EPROTO;
	int64_t challenge = 0, handle = 0;
	QCBORDecode_GetInt64(&ctx, &challenge);
	QCBORDecode_EnterArray(&ctx, &params);
	if (QCBORDecode_GetError(&ctx))
		return -EPROTO;
	bool have_nonce = false;
	for (uint16_t i = 0; i < params.val.uCount; i++) {
		QCBORDecode_EnterArray(&ctx, &item);
		if (QCBORDecode_GetError(&ctx) || item.val.uCount != 2)
			return -EPROTO;
		int64_t tag = 0;
		QCBORDecode_GetInt64(&ctx, &tag);
		if (tag == (int64_t)(int32_t)KM_TAG_NONCE) {
			UsefulBufC nonce = { NULL, 0 };
			QCBORDecode_GetByteString(&ctx, &nonce);
			if (QCBORDecode_GetError(&ctx) ||
			    nonce.len != KEYMINT_GCM_NONCE_SIZE || have_nonce)
				return -EPROTO;
			if (nonce_out)
				memcpy(nonce_out, nonce.ptr, KEYMINT_GCM_NONCE_SIZE);
			have_nonce = true;
		} else {
			QCBORDecode_VGetNextConsume(&ctx, &item);
		}
		QCBORDecode_ExitArray(&ctx);
	}
	QCBORDecode_ExitArray(&ctx);
	QCBORDecode_GetInt64(&ctx, &handle);
	QCBORDecode_ExitArray(&ctx);
	if (QCBORDecode_GetError(&ctx))
		return -EPROTO;
	/* The handle is also the challenge Gatekeeper signs. */
	if (!handle || challenge != handle ||
	    (purpose == KEYMINT_PURPOSE_ENCRYPT && !have_nonce)) {
		if (nonce_out)
			memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
		return -EPROTO;
	}
	ret = leave_reply(&ctx);
	if (ret) {
		if (nonce_out)
			memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
		return ret;
	}
	*op_handle = (uint64_t)handle;
	return 0;
}

int km_onekm_decode_bytes(const uint8_t *buf, size_t len, uint32_t op,
	int32_t *km_error, uint8_t *output, size_t output_cap,
	size_t *output_size)
{
	if (!km_error || !output_size)
		return -EINVAL;
	*output_size = 0;
	QCBORDecodeContext ctx;
	QCBORItem fields;
	int ret = enter_reply(&ctx, buf, len, op, km_error, &fields);
	if (ret)
		return ret;
	if (fields.val.uCount != 1)
		return -EPROTO;
	UsefulBufC data = { NULL, 0 };
	QCBORDecode_GetByteString(&ctx, &data);
	if (QCBORDecode_GetError(&ctx))
		return -EPROTO;
	if (data.len > output_cap || (data.len && !output))
		return -EMSGSIZE;
	ret = leave_reply(&ctx);
	if (ret)
		return ret;
	if (data.len)
		memcpy(output, data.ptr, data.len);
	*output_size = data.len;
	return 0;
}

int km_onekm_decode_empty(const uint8_t *buf, size_t len, uint32_t op,
	int32_t *km_error)
{
	if (!km_error)
		return -EINVAL;
	QCBORDecodeContext ctx;
	QCBORItem fields;
	int ret = enter_reply(&ctx, buf, len, op, km_error, &fields);
	if (ret)
		return ret;
	if (fields.val.uCount != 0)
		return -EPROTO;
	return leave_reply(&ctx);
}
