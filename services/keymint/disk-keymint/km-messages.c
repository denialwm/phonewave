/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* AOSP system/keymaster (android_keymaster_messages) wire codec and strict
 * allowlist for the disk-key subset of KeyMint/Keymaster. */
#include "km-messages.h"

#include <errno.h>
#include <string.h>

struct writer {
	uint8_t *buf;
	size_t cap;
	size_t pos;
};

struct reader {
	const uint8_t *buf;
	size_t len;
	size_t pos;
};

static int w_bytes(struct writer *w, const void *src, size_t n)
{
	if (n > w->cap - w->pos)
		return -EMSGSIZE;
	if (n)
		memcpy(w->buf + w->pos, src, n);
	w->pos += n;
	return 0;
}

static int w_u8(struct writer *w, uint8_t v)
{
	return w_bytes(w, &v, 1);
}

static int w_u32(struct writer *w, uint32_t v)
{
	uint8_t b[4] = {
		(uint8_t)v, (uint8_t)(v >> 8),
		(uint8_t)(v >> 16), (uint8_t)(v >> 24),
	};
	return w_bytes(w, b, 4);
}

static int w_u64(struct writer *w, uint64_t v)
{
	int ret = w_u32(w, (uint32_t)v);
	return ret ? ret : w_u32(w, (uint32_t)(v >> 32));
}

static int w_blob(struct writer *w, const void *data, size_t n)
{
	if (n > UINT32_MAX)
		return -EMSGSIZE;
	int ret = w_u32(w, (uint32_t)n);
	return ret ? ret : w_bytes(w, data, n);
}

static int w_padded_str(struct writer *w, const char *s, size_t fixed_len)
{
	if (fixed_len > w->cap - w->pos)
		return -EMSGSIZE;
	memset(w->buf + w->pos, 0, fixed_len);
	if (s && *s) {
		size_t n = strnlen(s, fixed_len - 1);
		memcpy(w->buf + w->pos, s, n);
	}
	w->pos += fixed_len;
	return 0;
}

static int r_u8(struct reader *r, uint8_t *out)
{
	if (r->len - r->pos < 1)
		return -EPROTO;
	*out = r->buf[r->pos++];
	return 0;
}

static int r_u32(struct reader *r, uint32_t *out)
{
	if (r->len - r->pos < 4)
		return -EPROTO;
	const uint8_t *p = r->buf + r->pos;
	*out = (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
	r->pos += 4;
	return 0;
}

static int r_u64(struct reader *r, uint64_t *out)
{
	uint32_t lo = 0, hi = 0;
	if (r_u32(r, &lo) || r_u32(r, &hi))
		return -EPROTO;
	*out = (uint64_t)lo | ((uint64_t)hi << 32);
	return 0;
}

static int r_slice(struct reader *r, size_t n, const uint8_t **ptr)
{
	if (n > r->len - r->pos)
		return -EPROTO;
	*ptr = r->buf + r->pos;
	r->pos += n;
	return 0;
}

static int r_blob(struct reader *r, const uint8_t **ptr, size_t *out_len)
{
	uint32_t n = 0;
	if (r_u32(r, &n) || r_slice(r, n, ptr))
		return -EPROTO;
	*out_len = n;
	return 0;
}

bool km_command_allowed(uint32_t cmd)
{
	switch (cmd) {
	case KM_CMD_GENERATE_KEY:
	case KM_CMD_BEGIN_OPERATION:
	case KM_CMD_UPDATE_OPERATION:
	case KM_CMD_FINISH_OPERATION:
	case KM_CMD_ABORT_OPERATION:
	case KM_CMD_UPGRADE_KEY:
	case KM_CMD_CONFIGURE:
	case KM_CMD_GET_HMAC_SHARING_PARAMETERS:
	case KM_CMD_COMPUTE_SHARED_HMAC:
	case KM_CMD_DELETE_KEY:
	case KM_CMD_GET_VERSION_2:
	case KM_CMD_GENERATE_TIMESTAMP_TOKEN:
	case KM_CMD_CONFIGURE_VENDOR_PATCHLEVEL:
	case KM_CMD_GET_HW_INFO:
	case KM_CMD_BEANPOD_CONFIGURE_BOOT_PATCHLEVEL:
		return true;
	default:
		return false;
	}
}

bool km_tag_forbidden(uint32_t tag)
{
	switch (tag) {
	case KM_TAG_BOOTLOADER_ONLY:
	case KM_TAG_ROLLBACK_RESISTANCE:
	case KM_TAG_EARLY_BOOT_ONLY:
	case KM_TAG_NO_AUTH_REQUIRED:
	case KM_TAG_AUTH_TIMEOUT:
	case KM_TAG_ROLLBACK_RESISTANT:
	case KM_TAG_STORAGE_KEY:
		return true;
	default:
		return false;
	}
}

int km_error_to_errno(int32_t km_error)
{
	switch (km_error) {
	case KEYMINT_ERR_OK:
		return 0;
	case KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED:
		return -EACCES;
	case KEYMINT_ERR_VERIFICATION_FAILED:
		return -EBADMSG;
	case KEYMINT_ERR_KEY_REQUIRES_UPGRADE:
		return -ESTALE;
	case KEYMINT_ERR_INVALID_ARGUMENT:
	case KEYMINT_ERR_INVALID_OPERATION_HANDLE:
		return -EINVAL;
	case KEYMINT_ERR_UNSUPPORTED_TAG:
	case KEYMINT_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE:
		return -EOPNOTSUPP;
	case KEYMINT_ERR_KEYMASTER_NOT_CONFIGURED:
	case KEYMINT_ERR_HARDWARE_NOT_YET_AVAILABLE:
		return -EAGAIN;
	default:
		return -EREMOTEIO;
	}
}

int km_decode_error_prefix(const uint8_t *buf, size_t len, int32_t *km_error)
{
	if (!buf || !km_error || len < 4)
		return -EPROTO;
	struct reader r = { .buf = buf, .len = len };
	uint32_t raw = 0;
	if (r_u32(&r, &raw))
		return -EPROTO;
	*km_error = (int32_t)raw;
	return 0;
}

static size_t tag_value_wire_size(uint32_t tag)
{
	switch (tag & KM_TYPE_MASK) {
	case KM_ENUM:
	case KM_ENUM_REP:
	case KM_UINT:
	case KM_UINT_REP:
		return 4;
	case KM_ULONG:
	case KM_DATE:
	case KM_ULONG_REP:
		return 8;
	case KM_BOOL:
		return 1;
	case KM_BIGNUM:
	case KM_BYTES:
		return 8; /* uint32 len + uint32 offset */
	default:
		return 0;
	}
}

static int w_authset(struct writer *w, const struct km_param *params, size_t count)
{
	size_t indirect_size = 0;
	size_t elems_size = 0;

	if (count > 256)
		return -EINVAL;
	if (count && !params)
		return -EINVAL;

	for (size_t i = 0; i < count; i++) {
		if (km_tag_forbidden(params[i].tag))
			return -EPERM;
		size_t vsz = tag_value_wire_size(params[i].tag);
		if (!vsz)
			return -EINVAL;
		if (elems_size > SIZE_MAX - (4 + vsz))
			return -EMSGSIZE;
		elems_size += 4 + vsz;

		uint32_t type = params[i].tag & KM_TYPE_MASK;
		if (type == KM_BYTES || type == KM_BIGNUM) {
			if (params[i].bytes_len && !params[i].bytes)
				return -EINVAL;
			if (params[i].bytes_len > UINT32_MAX - indirect_size)
				return -EMSGSIZE;
			indirect_size += params[i].bytes_len;
		}
	}

	if (indirect_size > UINT32_MAX || elems_size > UINT32_MAX)
		return -EMSGSIZE;

	if (w_u32(w, (uint32_t)indirect_size))
		return -EMSGSIZE;
	for (size_t i = 0; i < count; i++) {
		uint32_t type = params[i].tag & KM_TYPE_MASK;
		if ((type == KM_BYTES || type == KM_BIGNUM) && params[i].bytes_len) {
			if (w_bytes(w, params[i].bytes, params[i].bytes_len))
				return -EMSGSIZE;
		}
	}

	if (w_u32(w, (uint32_t)count) || w_u32(w, (uint32_t)elems_size))
		return -EMSGSIZE;

	uint32_t ind_off = 0;
	for (size_t i = 0; i < count; i++) {
		uint32_t tag = params[i].tag;
		uint32_t type = tag & KM_TYPE_MASK;
		if (w_u32(w, tag))
			return -EMSGSIZE;
		switch (type) {
		case KM_ENUM:
		case KM_ENUM_REP:
		case KM_UINT:
		case KM_UINT_REP:
			if (w_u32(w, (uint32_t)params[i].u64))
				return -EMSGSIZE;
			break;
		case KM_ULONG:
		case KM_DATE:
		case KM_ULONG_REP:
			if (w_u64(w, params[i].u64))
				return -EMSGSIZE;
			break;
		case KM_BOOL:
			if (w_u8(w, params[i].u64 ? 1u : 0u))
				return -EMSGSIZE;
			break;
		case KM_BIGNUM:
		case KM_BYTES:
			if (w_u32(w, (uint32_t)params[i].bytes_len) || w_u32(w, ind_off))
				return -EMSGSIZE;
			ind_off += (uint32_t)params[i].bytes_len;
			break;
		default:
			return -EINVAL;
		}
	}
	return 0;
}

int km_encode_authset(uint8_t *buf, size_t cap, const struct km_param *params,
	size_t count, size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	int ret = w_authset(&w, params, count);
	if (ret)
		return ret;
	*out_len = w.pos;
	return 0;
}

typedef int (*authset_cb)(uint32_t tag, uint64_t u64,
			  const uint8_t *bytes, size_t bytes_len, void *ctx);

static int r_authset(struct reader *r, authset_cb cb, void *ctx)
{
	uint32_t ind_size = 0, count = 0, elems_size = 0;
	const uint8_t *ind = NULL;

	if (r_u32(r, &ind_size) || r_slice(r, ind_size, &ind))
		return -EPROTO;
	if (r_u32(r, &count) || r_u32(r, &elems_size))
		return -EPROTO;
	if (elems_size > r->len - r->pos)
		return -EPROTO;

	size_t elems_end = r->pos + elems_size;
	for (uint32_t i = 0; i < count; i++) {
		uint32_t tag = 0;
		if (elems_end - r->pos < 4 || r_u32(r, &tag))
			return -EPROTO;

		uint32_t type = tag & KM_TYPE_MASK;
		size_t vsz = tag_value_wire_size(tag);
		if (!vsz || elems_end - r->pos < vsz)
			return -EPROTO;

		uint64_t u64 = 0;
		const uint8_t *bytes = NULL;
		size_t bytes_len = 0;

		switch (type) {
		case KM_ENUM:
		case KM_ENUM_REP:
		case KM_UINT:
		case KM_UINT_REP: {
			uint32_t v = 0;
			if (r_u32(r, &v))
				return -EPROTO;
			u64 = v;
			break;
		}
		case KM_ULONG:
		case KM_DATE:
		case KM_ULONG_REP:
			if (r_u64(r, &u64))
				return -EPROTO;
			break;
		case KM_BOOL: {
			uint8_t v = 0;
			if (r_u8(r, &v))
				return -EPROTO;
			u64 = v;
			break;
		}
		case KM_BIGNUM:
		case KM_BYTES: {
			uint32_t len = 0, off = 0;
			if (r_u32(r, &len) || r_u32(r, &off))
				return -EPROTO;
			if (off > ind_size || len > ind_size - off)
				return -EPROTO;
			bytes = ind + off;
			bytes_len = len;
			break;
		}
		default:
			return -EPROTO;
		}

		if (cb) {
			int ret = cb(tag, u64, bytes, bytes_len, ctx);
			if (ret)
				return ret;
		}
	}
	if (r->pos != elems_end)
		return -EPROTO;
	return 0;
}

int km_encode_configure_beanpod(uint8_t *buf, size_t cap,
	const struct keymint_boot_config *cfg, size_t *out_len)
{
	if (!buf || !cfg || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	/* Beanpod KeyMint 3 ConfigureRequest: os_version, os_patchlevel, and five
	 * 92-byte NUL-padded strings (brand, manufacturer, name, model, device). */
	if (w_u32(&w, cfg->os_version) ||
	    w_u32(&w, cfg->os_patchlevel) ||
	    w_padded_str(&w, cfg->brand, 92) ||
	    w_padded_str(&w, cfg->manufacturer, 92) ||
	    w_padded_str(&w, cfg->brand, 92) ||
	    w_padded_str(&w, cfg->model, 92) ||
	    w_padded_str(&w, cfg->device, 92))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_encode_configure_std(uint8_t *buf, size_t cap,
	uint32_t os_version, uint32_t os_patchlevel, size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_u32(&w, os_version) || w_u32(&w, os_patchlevel))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_encode_u32_req(uint8_t *buf, size_t cap, uint32_t value, size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_u32(&w, value))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_decode_empty_rsp(const uint8_t *buf, size_t len, int32_t *km_error)
{
	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	return km_error_to_errno(*km_error);
}

int km_decode_version2_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_version2 *out)
{
	if (!out || km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	memset(out, 0, sizeof(*out));
	if (*km_error)
		return km_error_to_errno(*km_error);
	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	if (r_u32(&r, &out->max_message_version) ||
	    r_u32(&r, &out->km_version) ||
	    r_u32(&r, &out->km_date))
		return -EPROTO;
	return 0;
}

static void copy_string_field(char *dst, size_t dst_cap,
	const uint8_t *src, size_t src_len)
{
	size_t n = src_len < dst_cap - 1 ? src_len : dst_cap - 1;
	if (n)
		memcpy(dst, src, n);
	dst[n] = '\0';
}

int km_decode_hw_info_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_hw_info *out)
{
	if (!out || km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	memset(out, 0, sizeof(*out));
	if (*km_error)
		return km_error_to_errno(*km_error);

	/* AOSP GetHwInfoResponse (KM_GET_HW_INFO):
	 *   int32 error, uint32 version, string author_name,
	 *   uint32 supported_eek_curve, string unique_id [, uint32 num_keys] */
	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *author = NULL, *name = NULL;
	size_t author_len = 0, name_len = 0;
	uint32_t curve = 0;

	if (r_u32(&r, &out->version) ||
	    r_blob(&r, &author, &author_len) ||
	    r_u32(&r, &curve) ||
	    r_blob(&r, &name, &name_len))
		return -EPROTO;

	out->security_level = 1u; /* TRUSTED_ENVIRONMENT */
	copy_string_field(out->author, sizeof(out->author), author, author_len);
	copy_string_field(out->name, sizeof(out->name), name, name_len);
	return 0;
}

int km_decode_hmac_params_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_hmac_params *out)
{
	if (!out || km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	memset(out, 0, sizeof(*out));
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *seed = NULL, *nonce = NULL;
	size_t seed_len = 0;
	if (r_blob(&r, &seed, &seed_len) || seed_len > KM_HMAC_SEED_MAX ||
	    r_slice(&r, KM_HMAC_NONCE_SIZE, &nonce))
		return -EPROTO;

	out->seed_size = (uint32_t)seed_len;
	if (seed_len)
		memcpy(out->seed, seed, seed_len);
	memcpy(out->nonce, nonce, KM_HMAC_NONCE_SIZE);
	return 0;
}

int km_encode_compute_shared_hmac_req(uint8_t *buf, size_t cap,
	const struct km_hmac_params *params, size_t *out_len)
{
	if (!buf || !params || !out_len || params->seed_size > KM_HMAC_SEED_MAX)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	/* Single participant: count = 1, seed blob, 32-byte nonce. */
	if (w_u32(&w, 1u) ||
	    w_blob(&w, params->seed, params->seed_size) ||
	    w_bytes(&w, params->nonce, KM_HMAC_NONCE_SIZE))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_decode_compute_shared_hmac_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error)
{
	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *check = NULL;
	size_t check_len = 0;
	if (r_blob(&r, &check, &check_len) || check_len != KM_HMAC_MAC_SIZE)
		return -EPROTO;
	return 0;
}

int km_encode_timestamp_req(uint8_t *buf, size_t cap, uint64_t challenge,
	size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_u64(&w, challenge))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_decode_timestamp_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_timestamp_token *out)
{
	if (!out || km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	memset(out, 0, sizeof(*out));
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *mac = NULL;
	size_t mac_len = 0;
	if (r_u64(&r, &out->challenge) ||
	    r_u64(&r, &out->timestamp) ||
	    r_u32(&r, &out->security_level) ||
	    r_blob(&r, &mac, &mac_len) ||
	    mac_len != KM_HMAC_MAC_SIZE)
		return -EPROTO;

	unsigned nonzero = 0;
	for (size_t i = 0; i < KM_HMAC_MAC_SIZE; i++)
		nonzero |= mac[i];
	if (!nonzero)
		return -EPROTO;
	memcpy(out->mac, mac, KM_HMAC_MAC_SIZE);
	return 0;
}

int km_encode_generate_disk_key_req(uint8_t *buf, size_t cap,
	uint32_t message_version, uint64_t secure_user_id,
	uint64_t creation_time_ms, size_t *out_len)
{
	if (!buf || !out_len || !secure_user_id ||
	    (message_version != 3u && message_version != 4u))
		return -EINVAL;

	/* AES-256-GCM bound to secure_user_id with HW_AUTH_PASSWORD and no
	 * timeout (per-operation Gatekeeper token required). Never requests
	 * RollbackResistance or NoAuthRequired. */
	const struct km_param params[] = {
		{ .tag = KM_TAG_ALGORITHM, .u64 = KM_ALGORITHM_AES },
		{ .tag = KM_TAG_KEY_SIZE, .u64 = 256u },
		{ .tag = KM_TAG_PURPOSE, .u64 = KEYMINT_PURPOSE_ENCRYPT },
		{ .tag = KM_TAG_PURPOSE, .u64 = KEYMINT_PURPOSE_DECRYPT },
		{ .tag = KM_TAG_BLOCK_MODE, .u64 = KM_MODE_GCM },
		{ .tag = KM_TAG_PADDING, .u64 = KM_PAD_NONE },
		{ .tag = KM_TAG_MIN_MAC_LENGTH, .u64 = KEYMINT_GCM_TAG_BITS },
		{ .tag = KM_TAG_USER_SECURE_ID, .u64 = secure_user_id },
		{ .tag = KM_TAG_USER_AUTH_TYPE, .u64 = KM_HW_AUTH_PASSWORD },
		{ .tag = KM_TAG_CREATION_DATETIME, .u64 = creation_time_ms },
	};

	struct writer w = { .buf = buf, .cap = cap };
	int ret = w_authset(&w, params, sizeof(params) / sizeof(params[0]));
	if (ret)
		return ret;

	/* message_version >= 4 appends attestation_signing_key_blob,
	 * attest_key_params (empty AuthorizationSet), and issuer_subject. */
	if (message_version >= 4u) {
		if (w_blob(&w, NULL, 0) ||
		    w_authset(&w, NULL, 0) ||
		    w_blob(&w, NULL, 0))
			return -EMSGSIZE;
	}

	*out_len = w.pos;
	return 0;
}

struct gen_key_check {
	uint64_t expected_sid;
	bool saw_sid;
	bool saw_pw_auth;
	bool saw_forbidden;
};

static int check_enforced_tag(uint32_t tag, uint64_t u64,
	const uint8_t *bytes, size_t bytes_len, void *ctx)
{
	(void)bytes;
	(void)bytes_len;
	struct gen_key_check *c = ctx;

	if (km_tag_forbidden(tag))
		c->saw_forbidden = true;
	else if (tag == KM_TAG_USER_SECURE_ID && u64 == c->expected_sid)
		c->saw_sid = true;
	else if (tag == KM_TAG_USER_AUTH_TYPE && u64 == KM_HW_AUTH_PASSWORD)
		c->saw_pw_auth = true;
	return 0;
}

int km_decode_generate_key_rsp(const uint8_t *buf, size_t len,
	uint32_t message_version, uint64_t expected_sid,
	int32_t *km_error, struct keymint_key_blob *key_out)
{
	if (!key_out || !expected_sid ||
	    (message_version != 3u && message_version != 4u))
		return -EINVAL;
	keymint_clear(key_out, sizeof(*key_out));

	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *blob = NULL;
	size_t blob_len = 0;

	if (r_blob(&r, &blob, &blob_len) || !blob_len ||
	    blob_len > KEYMINT_KEY_BLOB_MAX)
		return -EPROTO;

	struct gen_key_check chk = { .expected_sid = expected_sid };
	if (r_authset(&r, check_enforced_tag, &chk))
		return -EPROTO;
	/* Unenforced characteristics. */
	if (r_authset(&r, NULL, NULL))
		return -EPROTO;

	/* message_version >= 4 appends certificate_chain (count + count blobs). */
	if (message_version >= 4u) {
		uint32_t cert_count = 0;
		if (r_u32(&r, &cert_count) || cert_count > 16u)
			return -EPROTO;
		for (uint32_t i = 0; i < cert_count; i++) {
			const uint8_t *cert = NULL;
			size_t cert_len = 0;
			if (r_blob(&r, &cert, &cert_len))
				return -EPROTO;
		}
	}

	if (!chk.saw_sid || !chk.saw_pw_auth || chk.saw_forbidden)
		return -EPROTO;

	memcpy(key_out->data, blob, blob_len);
	key_out->size = blob_len;
	return 0;
}

int km_encode_begin_gcm_req(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len)
{
	if (!buf || !key || !out_len || !key->size ||
	    key->size > KEYMINT_KEY_BLOB_MAX)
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

	struct km_param params[4];
	size_t n = 0;
	params[n++] = (struct km_param){ .tag = KM_TAG_BLOCK_MODE, .u64 = KM_MODE_GCM };
	params[n++] = (struct km_param){ .tag = KM_TAG_PADDING, .u64 = KM_PAD_NONE };
	params[n++] = (struct km_param){ .tag = KM_TAG_MAC_LENGTH, .u64 = KEYMINT_GCM_TAG_BITS };
	if (purpose == KEYMINT_PURPOSE_DECRYPT) {
		params[n++] = (struct km_param){
			.tag = KM_TAG_NONCE,
			.bytes = nonce_in,
			.bytes_len = KEYMINT_GCM_NONCE_SIZE,
		};
	}

	struct writer w = { .buf = buf, .cap = cap };
	if (w_u32(&w, (uint32_t)purpose) ||
	    w_blob(&w, key->data, key->size))
		return -EMSGSIZE;
	int ret = w_authset(&w, params, n);
	if (ret)
		return ret;

	*out_len = w.pos;
	return 0;
}

struct nonce_finder {
	bool found;
	uint8_t nonce[KEYMINT_GCM_NONCE_SIZE];
};

static int find_nonce_tag(uint32_t tag, uint64_t u64,
	const uint8_t *bytes, size_t bytes_len, void *ctx)
{
	(void)u64;
	struct nonce_finder *nf = ctx;
	if (tag == KM_TAG_NONCE) {
		if (bytes_len != KEYMINT_GCM_NONCE_SIZE)
			return -EPROTO;
		memcpy(nf->nonce, bytes, KEYMINT_GCM_NONCE_SIZE);
		nf->found = true;
	}
	return 0;
}

int km_decode_begin_gcm_rsp(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, int32_t *km_error,
	uint64_t *op_handle, uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE])
{
	if (!op_handle || (purpose == KEYMINT_PURPOSE_ENCRYPT && !nonce_out))
		return -EINVAL;
	*op_handle = 0;
	if (nonce_out)
		memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);

	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	uint64_t handle = 0;
	if (r_u64(&r, &handle))
		return -EPROTO;

	struct nonce_finder nf = { 0 };
	if (r_authset(&r, find_nonce_tag, &nf))
		return -EPROTO;

	if (purpose == KEYMINT_PURPOSE_ENCRYPT) {
		if (!nf.found)
			return -EPROTO;
		memcpy(nonce_out, nf.nonce, KEYMINT_GCM_NONCE_SIZE);
	}
	*op_handle = handle;
	return 0;
}

static int build_op_params(struct km_param params[2], size_t *count,
	const uint8_t *aad, size_t aad_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE])
{
	size_t n = 0;
	if (aad_size > KEYMINT_AAD_MAX || (aad_size && !aad))
		return -EINVAL;
	if (aad_size) {
		params[n++] = (struct km_param){
			.tag = KM_TAG_ASSOCIATED_DATA,
			.bytes = aad,
			.bytes_len = aad_size,
		};
	}
	if (auth_token) {
		params[n++] = (struct km_param){
			.tag = KM_TAG_AUTH_TOKEN,
			.bytes = auth_token,
			.bytes_len = KEYMINT_HAT_SIZE,
		};
	}
	*count = n;
	return 0;
}

int km_encode_update_req(uint8_t *buf, size_t cap,
	uint64_t op_handle, const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !out_len || input_size > KEYMINT_DATA_MAX ||
	    (input_size && !input))
		return -EINVAL;

	struct km_param params[2];
	size_t n = 0;
	int ret = build_op_params(params, &n, aad, aad_size, auth_token);
	if (ret)
		return ret;

	struct writer w = { .buf = buf, .cap = cap };
	if (w_u64(&w, op_handle) || w_blob(&w, input, input_size))
		return -EMSGSIZE;
	ret = w_authset(&w, params, n);
	if (ret)
		return ret;

	*out_len = w.pos;
	return 0;
}

int km_decode_update_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size)
{
	if (!consumed || !output_size || (output_cap && !output))
		return -EINVAL;
	*consumed = 0;
	*output_size = 0;

	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *out_bytes = NULL;
	size_t out_len = 0;
	uint32_t in_consumed = 0;

	if (r_blob(&r, &out_bytes, &out_len) ||
	    r_u32(&r, &in_consumed) ||
	    r_authset(&r, NULL, NULL))
		return -EPROTO;

	if (out_len > output_cap)
		return -ENOSPC;
	if (out_len)
		memcpy(output, out_bytes, out_len);
	*consumed = in_consumed;
	*output_size = out_len;
	return 0;
}

int km_encode_finish_req(uint8_t *buf, size_t cap,
	uint32_t message_version, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len)
{
	if (!buf || !out_len || input_size > KEYMINT_DATA_MAX ||
	    (input_size && !input) ||
	    (message_version != 3u && message_version != 4u))
		return -EINVAL;

	struct km_param params[2];
	size_t n = 0;
	int ret = build_op_params(params, &n, aad, aad_size, auth_token);
	if (ret)
		return ret;

	/* AOSP FinishOperationRequest (message_version >= 3):
	 *   uint64 op_handle, Buffer signature (empty for AES-GCM),
	 *   AuthorizationSet additional_params, Buffer input. */
	struct writer w = { .buf = buf, .cap = cap };
	if (w_u64(&w, op_handle) || w_blob(&w, NULL, 0))
		return -EMSGSIZE;
	ret = w_authset(&w, params, n);
	if (ret)
		return ret;
	if (w_blob(&w, input, input_size))
		return -EMSGSIZE;

	*out_len = w.pos;
	return 0;
}

int km_decode_finish_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error,
	uint8_t *output, size_t output_cap, size_t *output_size)
{
	if (!output_size || (output_cap && !output))
		return -EINVAL;
	*output_size = 0;

	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *out_bytes = NULL;
	size_t out_len = 0;

	if (r_blob(&r, &out_bytes, &out_len) ||
	    r_authset(&r, NULL, NULL))
		return -EPROTO;

	if (out_len > output_cap)
		return -ENOSPC;
	if (out_len)
		memcpy(output, out_bytes, out_len);
	*output_size = out_len;
	return 0;
}

int km_encode_abort_req(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len)
{
	if (!buf || !out_len)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_u64(&w, op_handle))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}

int km_encode_upgrade_key_req(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key || !out_len || !key->size ||
	    key->size > KEYMINT_KEY_BLOB_MAX)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_blob(&w, key->data, key->size))
		return -EMSGSIZE;
	int ret = w_authset(&w, NULL, 0);
	if (ret)
		return ret;
	*out_len = w.pos;
	return 0;
}

int km_decode_upgrade_key_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_key_blob *upgraded_out)
{
	if (!upgraded_out)
		return -EINVAL;
	keymint_clear(upgraded_out, sizeof(*upgraded_out));

	if (km_decode_error_prefix(buf, len, km_error))
		return -EPROTO;
	if (*km_error)
		return km_error_to_errno(*km_error);

	struct reader r = { .buf = buf, .len = len, .pos = 4 };
	const uint8_t *blob = NULL;
	size_t blob_len = 0;
	if (r_blob(&r, &blob, &blob_len) || blob_len > KEYMINT_KEY_BLOB_MAX)
		return -EPROTO;
	if (blob_len)
		memcpy(upgraded_out->data, blob, blob_len);
	upgraded_out->size = blob_len;
	return 0;
}

int km_encode_delete_key_req(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len)
{
	if (!buf || !key || !out_len || !key->size ||
	    key->size > KEYMINT_KEY_BLOB_MAX)
		return -EINVAL;
	struct writer w = { .buf = buf, .cap = cap };
	if (w_blob(&w, key->data, key->size))
		return -EMSGSIZE;
	*out_len = w.pos;
	return 0;
}
