/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm QTEE (SM8550 numbered-CBOR keymaster64) KeyMint backend
 * implementing keymint-backend.h over /dev/tee0 (libqcomtee).
 *
 * Strictly scoped to auth-bound AES-256-GCM disk-key wrapping. Borrows the
 * already-loaded keymaster64 TA (never unloads it), checks
 * km_qti_command_allowed() before every QTEE call, and wipes request/reply
 * buffers after every exchange. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "km-qti-messages.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define QTI_KM_PAYLOAD_CAP	(QTI_KM_MAX_MSG_SIZE - 8u)

struct keymint_backend {
	struct qcomtee_object *root;
	struct qcomtee_object *env;
	struct qcomtee_object *loader;
	struct qcomtee_object *app;
	uint8_t *req_wire;
	uint8_t *req_out;
	uint8_t *rsp_wire;
};

static struct qcomtee_param p_in(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_INPUT, .ubuf = { p, n } };
}

static struct qcomtee_param p_out(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_OUTPUT, .ubuf = { p, n } };
}

static struct qcomtee_param p_obj(void)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_INPUT, .object = NULL };
}

static struct qcomtee_param p_new(void)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_OUTPUT };
}

static int invoke_obj(struct qcomtee_object *obj, uint32_t op,
	struct qcomtee_param *p, unsigned count)
{
	qcomtee_result_t svc = UINT32_MAX;
	int ret = qcomtee_object_invoke(obj, op, p, count, &svc);
	return ret ? -EIO : svc ? -EACCES : 0;
}

static void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static uint32_t get_le32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static void init_result(struct keymint_result *r, const char *stage)
{
	if (r)
		*r = (struct keymint_result){ .stage = stage };
}

int keymint_backend_open(struct keymint_backend **backend)
{
	if (!backend)
		return -EINVAL;
	*backend = NULL;

	struct keymint_backend *b = calloc(1, sizeof(*b));
	if (!b)
		return -ENOMEM;

	b->req_wire = calloc(1, QTI_KM_MAX_MSG_SIZE);
	b->req_out = calloc(1, QTI_KM_MAX_MSG_SIZE);
	b->rsp_wire = calloc(1, QTI_KM_MAX_MSG_SIZE);
	if (!b->req_wire || !b->req_out || !b->rsp_wire) {
		keymint_backend_close(b);
		return -ENOMEM;
	}

	b->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
	if (!b->root) {
		keymint_backend_close(b);
		return -ENODEV;
	}

	uint32_t uid = geteuid();
	uint8_t identity[] = {
		0xa2, 1, 0x1a,
		(uint8_t)(uid >> 24), (uint8_t)(uid >> 16),
		(uint8_t)(uid >> 8), (uint8_t)uid,
		3, 0x6c, 'd','i','s','k','-','k','e','y','m','i','n','t',
	};
	struct qcomtee_param reg[] = { p_in(identity, sizeof(identity)), p_new() };
	int ret = invoke_obj(b->root, 1, reg, 2);
	if (ret) {
		keymint_backend_close(b);
		return ret;
	}
	b->env = reg[1].object;

	uint32_t loader_id = 122;
	struct qcomtee_param open_args[] = { p_in(&loader_id, 4), p_new() };
	ret = invoke_obj(b->env, 0, open_args, 2);
	if (ret) {
		keymint_backend_close(b);
		return ret;
	}
	b->loader = open_args[1].object;

	char name[] = "keymaster64";
	uint32_t arch = 0;
	struct qcomtee_param find[] = {
		p_in(name, sizeof(name) - 1),
		p_out(&arch, 4),
		p_new(),
	};
	ret = invoke_obj(b->loader, 2, find, 3);
	if (ret) {
		keymint_backend_close(b);
		return ret;
	}
	b->app = find[2].object;
	if (arch != 2) {
		keymint_backend_close(b);
		return -EPROTO;
	}

	*backend = b;
	return 0;
}

void keymint_backend_close(struct keymint_backend *backend)
{
	if (!backend)
		return;
	/* Every QTEE object is borrowed; never unload keymaster64. */
	if (backend->app)
		qcomtee_object_refs_dec(backend->app);
	if (backend->loader)
		qcomtee_object_refs_dec(backend->loader);
	if (backend->env)
		qcomtee_object_refs_dec(backend->env);
	if (backend->root)
		qcomtee_object_refs_dec(backend->root);
	if (backend->req_wire) {
		keymint_clear(backend->req_wire, QTI_KM_MAX_MSG_SIZE);
		free(backend->req_wire);
	}
	if (backend->req_out) {
		keymint_clear(backend->req_out, QTI_KM_MAX_MSG_SIZE);
		free(backend->req_out);
	}
	if (backend->rsp_wire) {
		keymint_clear(backend->rsp_wire, QTI_KM_MAX_MSG_SIZE);
		free(backend->rsp_wire);
	}
	free(backend);
}

/* Exchange a CBOR command (4-byte cmd_id + cbor_body).
 * On return 0, payload is at b->rsp_wire + 8 with length *rsp_len; caller
 * MUST clear b->rsp_wire afterward. */
static int qti_exchange_cbor(struct keymint_backend *b, uint32_t cmd,
	size_t body_len, size_t *rsp_len, struct keymint_result *result)
{
	*rsp_len = 0;
	if (!km_qti_command_allowed(cmd))
		return -EPERM;
	if (body_len > QTI_KM_MAX_MSG_SIZE - 4u)
		return -EMSGSIZE;

	size_t req_len = body_len + 4u;
	put_le32(b->req_wire, cmd);
	memset(b->req_out, 0, req_len);
	memset(b->rsp_wire, 0, QTI_KM_MAX_MSG_SIZE);

	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in(b->req_wire, req_len),
		p_in(b->rsp_wire, QTI_KM_MAX_MSG_SIZE),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(b->req_out, req_len),
		p_out(b->rsp_wire, QTI_KM_MAX_MSG_SIZE),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};

	int ret = invoke_obj(b->app, 0, p, 10);
	size_t raw_size = p[5].ubuf.size;
	keymint_clear(b->req_wire, req_len);
	keymint_clear(b->req_out, req_len);

	if (ret) {
		keymint_clear(b->rsp_wire, QTI_KM_MAX_MSG_SIZE);
		if (result)
			result->exchange_status = ret;
		return ret;
	}
	if (raw_size < 8u || raw_size > QTI_KM_MAX_MSG_SIZE) {
		keymint_clear(b->rsp_wire, QTI_KM_MAX_MSG_SIZE);
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}

	int32_t status = (int32_t)get_le32(b->rsp_wire);
	uint32_t payload_len = get_le32(b->rsp_wire + 4u);
	if (result)
		result->km_error = status;
	if (status != 0) {
		keymint_clear(b->rsp_wire, raw_size);
		return km_error_to_errno(status);
	}
	if (payload_len > raw_size - 8u) {
		keymint_clear(b->rsp_wire, raw_size);
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}

	*rsp_len = payload_len;
	if (result)
		result->reply_size = payload_len;
	return 0;
}

/* Query legacy GET_DATE_SUPPORT (0x215, 12-byte binary request). */
static int qti_get_date_support(struct keymint_backend *b, bool *supported,
	struct keymint_result *result)
{
	*supported = false;
	if (!km_qti_command_allowed(QTI_KM_CMD_GET_DATE_SUPPORT))
		return -EPERM;

	memset(b->req_wire, 0, 12u);
	put_le32(b->req_wire, QTI_KM_CMD_GET_DATE_SUPPORT);
	memset(b->req_out, 0, 12u);
	memset(b->rsp_wire, 0, 64u);

	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in(b->req_wire, 12u),
		p_in(b->rsp_wire, 64u),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(b->req_out, 12u),
		p_out(b->rsp_wire, 64u),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};
	int ret = invoke_obj(b->app, 0, p, 10);
	size_t raw_size = p[5].ubuf.size;
	keymint_clear(b->req_wire, 12u);
	keymint_clear(b->req_out, 12u);
	if (ret) {
		keymint_clear(b->rsp_wire, 64u);
		if (result)
			result->exchange_status = ret;
		return ret;
	}
	if (raw_size < 4u) {
		keymint_clear(b->rsp_wire, 64u);
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}
	int32_t st = (int32_t)get_le32(b->rsp_wire);
	keymint_clear(b->rsp_wire, 64u);
	if (st == 0) {
		*supported = true;
		return 0;
	}
	if (st == -40) { /* KM_ERROR_UNIMPLEMENTED */
		*supported = false;
		return 0;
	}
	if (result)
		result->km_error = st;
	return km_error_to_errno(st);
}

static int check_timestamp_ready(struct keymint_backend *b,
	struct keymint_result *result)
{
	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_timestamp(b->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
					  0u, &body_len);
	if (ret)
		return ret;
	ret = qti_exchange_cbor(b, QTI_KM_CMD_GENERATE_TIMESTAMP, body_len,
				&rsp_len, result);
	if (!ret) {
		struct km_timestamp_token tok;
		ret = km_qti_decode_timestamp(b->rsp_wire + 8u, rsp_len, &tok);
		keymint_clear(&tok, sizeof(tok));
	}
	keymint_clear(b->rsp_wire, rsp_len + 8u);
	return ret;
}

int keymint_backend_setup(struct keymint_backend *backend,
	const struct keymint_boot_config *config,
	struct keymint_hw_info *hw_info,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (hw_info)
		memset(hw_info, 0, sizeof(*hw_info));
	if (!backend || !config || !config->os_version ||
	    !config->os_patchlevel || !config->vendor_patchlevel)
		return -EINVAL;

	/* 1. Check whether the TA expects YYYYMMDD for patchlevels. */
	init_result(result, "get date support");
	bool date_support = false;
	int ret = qti_get_date_support(backend, &date_support, result);
	if (ret)
		return ret;

	/* 2. Tell keymaster64 we speak KeyMint 2.0 (200); ignore UNIMPLEMENTED (-40)
	 * just as libqtikeymint's KeymasterHalDevice::configure() does. */
	init_result(result, "set version");
	size_t body_len = 0, rsp_len = 0;
	ret = km_qti_encode_set_version(backend->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
					QTI_KM_VERSION_2, &body_len);
	if (ret)
		return ret;
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_SET_VERSION, body_len,
				&rsp_len, result);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret && (!result || result->km_error != -40))
		return ret;

	/* 3. Configure OS version, OS patchlevel, and vendor patchlevel. */
	init_result(result, "configure");
	uint32_t os_pl = config->os_patchlevel;
	uint32_t vendor_pl = config->vendor_patchlevel;
	if (date_support) {
		if (os_pl < 1000000u)
			os_pl = config->boot_patchlevel ?
				config->boot_patchlevel :
				(os_pl * 100u + 1u);
	} else {
		if (vendor_pl >= 1000000u)
			vendor_pl /= 100u;
	}
	ret = km_qti_encode_configure(backend->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
				      config->os_version, os_pl, vendor_pl,
				      &body_len);
	if (ret)
		return ret;
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_CONFIGURE, body_len,
				&rsp_len, result);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret)
		return ret;

	/* 4. Check whether the shared auth-token HMAC key is already ready.
	 * Agree single-participant shared HMAC only when not yet computed so
	 * an existing agreement (e.g. from Gatekeeper) is never disturbed. */
	init_result(result, "check shared hmac");
	ret = check_timestamp_ready(backend, result);
	if (ret) {
		if (result && result->exchange_status)
			return ret;

		struct km_hmac_params hmac_params = { 0 };
		init_result(result, "get hmac sharing parameters");
		ret = km_qti_encode_empty_map(backend->req_wire + 4u,
					      QTI_KM_PAYLOAD_CAP, &body_len);
		if (ret)
			return ret;
		ret = qti_exchange_cbor(backend,
					QTI_KM_CMD_GET_HMAC_SHARING_PARAMETERS,
					body_len, &rsp_len, result);
		if (!ret)
			ret = km_qti_decode_hmac_params(backend->rsp_wire + 8u,
							rsp_len, &hmac_params);
		keymint_clear(backend->rsp_wire, rsp_len + 8u);
		if (ret) {
			keymint_clear(&hmac_params, sizeof(hmac_params));
			return ret;
		}

		init_result(result, "compute shared hmac");
		ret = km_qti_encode_compute_hmac(backend->req_wire + 4u,
						 QTI_KM_PAYLOAD_CAP,
						 &hmac_params, &body_len);
		keymint_clear(&hmac_params, sizeof(hmac_params));
		if (ret)
			return ret;
		ret = qti_exchange_cbor(backend, QTI_KM_CMD_COMPUTE_SHARED_HMAC,
					body_len, &rsp_len, result);
		if (!ret)
			ret = km_qti_decode_compute_hmac(backend->rsp_wire + 8u,
							 rsp_len);
		keymint_clear(backend->rsp_wire, rsp_len + 8u);
		if (ret)
			return ret;

		init_result(result, "verify shared hmac");
		ret = check_timestamp_ready(backend, result);
		if (ret)
			return ret;
	}

	if (hw_info) {
		hw_info->version = QTI_KM_VERSION_2;
		hw_info->security_level = 1u;
		snprintf(hw_info->author, sizeof(hw_info->author), "QTI");
		snprintf(hw_info->name, sizeof(hw_info->name), "keymaster64-qti");
		hw_info->timestamp_token_required = false;
		hw_info->shared_hmac_agreed = true;
	}
	return 0;
}

int keymint_backend_generate_key(struct keymint_backend *backend,
	uint64_t secure_user_id,
	struct keymint_key_blob *key_out,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (key_out)
		keymint_clear(key_out, sizeof(*key_out));
	if (!backend || !secure_user_id || !key_out)
		return -EINVAL;

	time_t now = time(NULL);
	uint64_t now_ms = now > 0 ? (uint64_t)now * 1000u : 0u;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_generate_disk_key(backend->req_wire + 4u,
						  QTI_KM_PAYLOAD_CAP,
						  secure_user_id, now_ms,
						  &body_len);
	if (ret)
		return ret;

	init_result(result, "generate key");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_GENERATE_KEY, body_len,
				&rsp_len, result);
	if (!ret)
		ret = km_qti_decode_generate_key(backend->rsp_wire + 8u, rsp_len,
						 key_out);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret)
		keymint_clear(key_out, sizeof(*key_out));
	return ret;
}

int keymint_backend_begin(struct keymint_backend *backend,
	enum keymint_purpose purpose,
	const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE],
	uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE],
	struct keymint_result *result)
{
	init_result(result, "input");
	if (op_handle)
		*op_handle = 0;
	if (nonce_out)
		memset(nonce_out, 0, KEYMINT_GCM_NONCE_SIZE);
	if (!backend || !key || !op_handle)
		return -EINVAL;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_begin_gcm(backend->req_wire + 4u,
					  QTI_KM_PAYLOAD_CAP,
					  purpose, key, nonce_in, &body_len);
	if (ret)
		return ret;

	init_result(result, "begin");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_BEGIN, body_len,
				&rsp_len, result);
	if (!ret)
		ret = km_qti_decode_begin_gcm(backend->rsp_wire + 8u, rsp_len,
					      purpose, op_handle, nonce_out);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}

static int send_update_aad(struct keymint_backend *backend, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	struct keymint_result *result)
{
	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_update_aad(backend->req_wire + 4u,
					   QTI_KM_PAYLOAD_CAP,
					   op_handle, aad, aad_size,
					   auth_token, &body_len);
	if (ret)
		return ret;
	init_result(result, "update aad");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_UPDATE_AAD, body_len,
				&rsp_len, result);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}

int keymint_backend_update(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (consumed)
		*consumed = 0;
	if (output_size)
		*output_size = 0;
	if (!backend || !op_handle || !consumed || !output_size)
		return -EINVAL;
	if ((aad_size && !aad) || aad_size > KEYMINT_AAD_MAX ||
	    (input_size && !input) || input_size > KEYMINT_DATA_MAX)
		return -EINVAL;

	if (aad_size > 0) {
		int ret = send_update_aad(backend, op_handle, aad, aad_size,
					  auth_token, result);
		if (ret)
			return ret;
	}
	if (input_size == 0)
		return 0;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_update(backend->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
				       op_handle, input, input_size,
				       auth_token, &body_len);
	if (ret)
		return ret;

	init_result(result, "update");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_UPDATE, body_len,
				&rsp_len, result);
	if (!ret)
		ret = km_qti_decode_update(backend->rsp_wire + 8u, rsp_len,
					   consumed, output, output_cap,
					   output_size);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret && output && output_cap)
		keymint_clear(output, output_cap);
	return ret;
}

int keymint_backend_finish(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (output_size)
		*output_size = 0;
	if (!backend || !op_handle || !output_size)
		return -EINVAL;
	if ((aad_size && !aad) || aad_size > KEYMINT_AAD_MAX ||
	    (input_size && !input) || input_size > KEYMINT_DATA_MAX)
		return -EINVAL;

	if (aad_size > 0) {
		int ret = send_update_aad(backend, op_handle, aad, aad_size,
					  auth_token, result);
		if (ret)
			return ret;
	}

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_finish(backend->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
				       op_handle, input, input_size,
				       auth_token, &body_len);
	if (ret)
		return ret;

	init_result(result, "finish");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_FINISH, body_len,
				&rsp_len, result);
	if (!ret)
		ret = km_qti_decode_finish(backend->rsp_wire + 8u, rsp_len,
					   output, output_cap, output_size);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret && output && output_cap)
		keymint_clear(output, output_cap);
	return ret;
}

int keymint_backend_abort(struct keymint_backend *backend,
	uint64_t op_handle,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (!backend || !op_handle)
		return -EINVAL;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_abort(backend->req_wire + 4u, QTI_KM_PAYLOAD_CAP,
				      op_handle, &body_len);
	if (ret)
		return ret;

	init_result(result, "abort");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_ABORT, body_len,
				&rsp_len, result);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}

int keymint_backend_upgrade_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_key_blob *upgraded_out,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (upgraded_out)
		keymint_clear(upgraded_out, sizeof(*upgraded_out));
	if (!backend || !key || !upgraded_out)
		return -EINVAL;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_upgrade_key(backend->req_wire + 4u,
					    QTI_KM_PAYLOAD_CAP, key, &body_len);
	if (ret)
		return ret;

	init_result(result, "upgrade key");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_UPGRADE_KEY, body_len,
				&rsp_len, result);
	if (!ret)
		ret = km_qti_decode_upgrade_key(backend->rsp_wire + 8u, rsp_len,
						upgraded_out);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret)
		keymint_clear(upgraded_out, sizeof(*upgraded_out));
	return ret;
}

int keymint_backend_delete_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (!backend || !key)
		return -EINVAL;

	size_t body_len = 0, rsp_len = 0;
	int ret = km_qti_encode_delete_key(backend->req_wire + 4u,
					   QTI_KM_PAYLOAD_CAP, key, &body_len);
	if (ret)
		return ret;

	init_result(result, "delete key");
	ret = qti_exchange_cbor(backend, QTI_KM_CMD_DELETE_KEY, body_len,
				&rsp_len, result);
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}
