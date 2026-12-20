/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm OneKeyMint (SM8850 keymaster64, kmr-wire CBOR) KeyMint backend
 * for keymint-backend.h, `keymint=qcom` in the tail's phone.conf.
 *
 * Borrows the already-loaded keymaster64 TA over /dev/tee0 (libqcomtee) and
 * never unloads it. Setup only checks the shared auth-token HMAC key and
 * agrees it with KeyMint as the single participant when nobody has yet, as
 * qcom-keymintd and the Goodix Gatekeeper do. It never sends SetHalInfo or
 * SetBootInfo: those stay Droidloom's, so Android's keys keep the OS and
 * patch levels they were made under. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "km-messages.h"
#include "km-onekm-messages.h"
#include "keymaster-shared-secret.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define ONEKM_PAYLOAD_CAP (ONEKM_MAX_MSG_SIZE - 4u)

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

static void init_result(struct keymint_result *result, const char *stage)
{
	if (result)
		*result = (struct keymint_result){ .stage = stage };
}

/* Raw keymaster64 invocation for keymaster-shared-secret.c: request already
 * carries its 4-byte prefix; reply keeps the 8-byte length header. */
static int raw_exchange(void *context, const void *request, size_t size,
	void *reply, size_t *reply_size)
{
	struct keymint_backend *b = context;
	if (size > ONEKM_MAX_MSG_SIZE || *reply_size > ONEKM_MAX_MSG_SIZE)
		return -EMSGSIZE;
	memcpy(b->req_wire, request, size);
	memset(b->req_out, 0, size);
	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in(b->req_wire, size),
		p_in(reply, *reply_size),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(b->req_out, size),
		p_out(reply, *reply_size),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};
	int ret = invoke_obj(b->app, 0, p, 10);
	*reply_size = p[5].ubuf.size;
	keymint_clear(b->req_wire, size);
	keymint_clear(b->req_out, size);
	return ret;
}

/* Send b->req_wire + 4 (body_len bytes of kmr-wire CBOR) as op.
 * On 0, the reply CBOR is at b->rsp_wire + 8 with length *rsp_len; the
 * caller decodes it and clears b->rsp_wire. */
static int onekm_exchange(struct keymint_backend *b, uint32_t op,
	size_t body_len, size_t *rsp_len, struct keymint_result *result)
{
	*rsp_len = 0;
	if (!km_onekm_op_allowed(op))
		return -EPERM;
	if (body_len > ONEKM_PAYLOAD_CAP)
		return -EMSGSIZE;

	size_t req_len = body_len + 4u;
	b->req_wire[0] = 0xad;
	b->req_wire[1] = 0xde;
	b->req_wire[2] = 0;
	b->req_wire[3] = 0;
	memset(b->req_out, 0, req_len);
	memset(b->rsp_wire, 0, ONEKM_MAX_MSG_SIZE);

	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in(b->req_wire, req_len),
		p_in(b->rsp_wire, ONEKM_MAX_MSG_SIZE),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(b->req_out, req_len),
		p_out(b->rsp_wire, ONEKM_MAX_MSG_SIZE),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};
	int ret = invoke_obj(b->app, 0, p, 10);
	size_t raw_size = p[5].ubuf.size;
	keymint_clear(b->req_wire, req_len);
	keymint_clear(b->req_out, req_len);
	if (ret) {
		keymint_clear(b->rsp_wire, ONEKM_MAX_MSG_SIZE);
		if (result)
			result->exchange_status = ret;
		return ret;
	}

	uint64_t n = 0;
	if (raw_size >= 8u && raw_size <= ONEKM_MAX_MSG_SIZE)
		for (unsigned i = 0; i < 8; i++)
			n |= (uint64_t)b->rsp_wire[i] << (8u * i);
	if (!n || n > raw_size - 8u) {
		keymint_clear(b->rsp_wire, ONEKM_MAX_MSG_SIZE);
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}
	*rsp_len = (size_t)n;
	if (result)
		result->reply_size = (size_t)n;
	return 0;
}

static void note_km_error(struct keymint_result *result, int32_t km_error)
{
	if (result)
		result->km_error = km_error;
}

int keymint_backend_open(struct keymint_backend **backend)
{
	if (!backend)
		return -EINVAL;
	*backend = NULL;

	struct keymint_backend *b = calloc(1, sizeof(*b));
	if (!b)
		return -ENOMEM;
	b->req_wire = calloc(1, ONEKM_MAX_MSG_SIZE);
	b->req_out = calloc(1, ONEKM_MAX_MSG_SIZE);
	b->rsp_wire = calloc(1, ONEKM_MAX_MSG_SIZE);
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
	if (backend->req_wire)
		keymint_clear(backend->req_wire, ONEKM_MAX_MSG_SIZE);
	if (backend->req_out)
		keymint_clear(backend->req_out, ONEKM_MAX_MSG_SIZE);
	if (backend->rsp_wire)
		keymint_clear(backend->rsp_wire, ONEKM_MAX_MSG_SIZE);
	free(backend->req_wire);
	free(backend->req_out);
	free(backend->rsp_wire);
	free(backend);
}

int keymint_backend_setup(struct keymint_backend *backend,
	const struct keymint_boot_config *config,
	struct keymint_hw_info *hw_info,
	struct keymint_result *result)
{
	(void)config; /* the OS and patch levels are Droidloom's to set */
	init_result(result, "input");
	if (hw_info)
		memset(hw_info, 0, sizeof(*hw_info));
	if (!backend)
		return -EINVAL;

	init_result(result, "shared hmac");
	struct keymaster_agreement_result agreement = { 0 };
	int ret = keymaster_shared_secret_agree_single_tee(raw_exchange, backend,
							   &agreement);
	if (result) {
		result->exchange_status = agreement.exchange_status;
		result->km_error = agreement.keymint_status;
		if (agreement.stage)
			result->stage = agreement.stage;
	}
	if (ret)
		return ret;

	init_result(result, "get hardware info");
	struct keymint_hw_info info;
	size_t body_len = 0, rsp_len = 0;
	ret = km_onekm_encode_get_hardware_info(backend->req_wire + 4u,
						ONEKM_PAYLOAD_CAP, &body_len);
	if (ret)
		return ret;
	ret = onekm_exchange(backend, ONEKM_OP_GET_HARDWARE_INFO, body_len,
			     &rsp_len, result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_get_hardware_info(backend->rsp_wire + 8u,
							rsp_len, &km_error, &info);
		note_km_error(result, km_error);
	}
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret)
		return ret;
	if (hw_info) {
		*hw_info = info;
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

	size_t body_len = 0, rsp_len = 0;
	int ret = km_onekm_encode_generate_disk_key(backend->req_wire + 4u,
						    ONEKM_PAYLOAD_CAP,
						    secure_user_id, &body_len);
	if (ret)
		return ret;

	init_result(result, "generate key");
	ret = onekm_exchange(backend, ONEKM_OP_GENERATE_KEY, body_len, &rsp_len,
			     result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_generate_key(backend->rsp_wire + 8u, rsp_len,
						   &km_error, key_out);
		note_km_error(result, km_error);
	}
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
	int ret = km_onekm_encode_begin_gcm(backend->req_wire + 4u,
					    ONEKM_PAYLOAD_CAP, purpose, key,
					    nonce_in, &body_len);
	if (ret)
		return ret;

	init_result(result, "begin");
	ret = onekm_exchange(backend, ONEKM_OP_BEGIN, body_len, &rsp_len, result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_begin_gcm(backend->rsp_wire + 8u, rsp_len,
						purpose, &km_error, op_handle,
						nonce_out);
		note_km_error(result, km_error);
	}
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}

static int send_update(struct keymint_backend *backend, uint32_t op,
	uint64_t op_handle, const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result)
{
	size_t body_len = 0, rsp_len = 0;
	int ret = km_onekm_encode_update(backend->req_wire + 4u,
					 ONEKM_PAYLOAD_CAP, op, op_handle,
					 input, input_size, auth_token,
					 &body_len);
	if (ret)
		return ret;
	init_result(result, op == ONEKM_OP_UPDATE_AAD ? "update aad" : "update");
	ret = onekm_exchange(backend, op, body_len, &rsp_len, result);
	if (!ret) {
		int32_t km_error = 0;
		if (op == ONEKM_OP_UPDATE_AAD)
			ret = km_onekm_decode_empty(backend->rsp_wire + 8u,
						    rsp_len, op, &km_error);
		else
			ret = km_onekm_decode_bytes(backend->rsp_wire + 8u,
						    rsp_len, op, &km_error,
						    output, output_cap,
						    output_size);
		note_km_error(result, km_error);
	}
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

	if (aad_size) {
		size_t none = 0;
		int ret = send_update(backend, ONEKM_OP_UPDATE_AAD, op_handle,
				      aad, aad_size, auth_token, NULL, 0, &none,
				      result);
		if (ret)
			return ret;
	}
	if (!input_size)
		return 0;

	int ret = send_update(backend, ONEKM_OP_UPDATE, op_handle, input,
			      input_size, auth_token, output, output_cap,
			      output_size, result);
	if (ret) {
		*output_size = 0;
		if (output && output_cap)
			keymint_clear(output, output_cap);
		return ret;
	}
	/* KeyMint consumes all of an Update's input. */
	*consumed = input_size;
	return 0;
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

	if (aad_size) {
		size_t none = 0;
		int ret = send_update(backend, ONEKM_OP_UPDATE_AAD, op_handle,
				      aad, aad_size, auth_token, NULL, 0, &none,
				      result);
		if (ret)
			return ret;
	}

	size_t body_len = 0, rsp_len = 0;
	int ret = km_onekm_encode_finish(backend->req_wire + 4u,
					 ONEKM_PAYLOAD_CAP, op_handle, input,
					 input_size, auth_token, &body_len);
	if (ret)
		return ret;

	init_result(result, "finish");
	ret = onekm_exchange(backend, ONEKM_OP_FINISH, body_len, &rsp_len, result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_bytes(backend->rsp_wire + 8u, rsp_len,
					    ONEKM_OP_FINISH, &km_error, output,
					    output_cap, output_size);
		note_km_error(result, km_error);
	}
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	if (ret) {
		*output_size = 0;
		if (output && output_cap)
			keymint_clear(output, output_cap);
	}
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
	int ret = km_onekm_encode_abort(backend->req_wire + 4u, ONEKM_PAYLOAD_CAP,
					op_handle, &body_len);
	if (ret)
		return ret;

	init_result(result, "abort");
	ret = onekm_exchange(backend, ONEKM_OP_ABORT, body_len, &rsp_len, result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_empty(backend->rsp_wire + 8u, rsp_len,
					    ONEKM_OP_ABORT, &km_error);
		note_km_error(result, km_error);
	}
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
	int ret = km_onekm_encode_upgrade_key(backend->req_wire + 4u,
					      ONEKM_PAYLOAD_CAP, key, &body_len);
	if (ret)
		return ret;

	init_result(result, "upgrade key");
	ret = onekm_exchange(backend, ONEKM_OP_UPGRADE_KEY, body_len, &rsp_len,
			     result);
	if (!ret) {
		/* An empty blob means the key is already current. */
		int32_t km_error = 0;
		ret = km_onekm_decode_bytes(backend->rsp_wire + 8u, rsp_len,
					    ONEKM_OP_UPGRADE_KEY, &km_error,
					    upgraded_out->data,
					    sizeof(upgraded_out->data),
					    &upgraded_out->size);
		note_km_error(result, km_error);
	}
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
	int ret = km_onekm_encode_delete_key(backend->req_wire + 4u,
					     ONEKM_PAYLOAD_CAP, key, &body_len);
	if (ret)
		return ret;

	init_result(result, "delete key");
	ret = onekm_exchange(backend, ONEKM_OP_DELETE_KEY, body_len, &rsp_len,
			     result);
	if (!ret) {
		int32_t km_error = 0;
		ret = km_onekm_decode_empty(backend->rsp_wire + 8u, rsp_len,
					    ONEKM_OP_DELETE_KEY, &km_error);
		note_km_error(result, km_error);
	}
	keymint_clear(backend->rsp_wire, rsp_len + 8u);
	return ret;
}
