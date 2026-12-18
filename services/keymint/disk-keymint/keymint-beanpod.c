/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Microtrust Beanpod iSEE TEE KeyMint backend (keymint-backend.h).
 *
 * Talks to the stock signed Beanpod KeyMint TA
 * (UUID c09c9c5d-aa50-4b78-b0e4-6eda61556c3a) over /dev/tee0 using Linux's
 * GlobalPlatform TEE ioctls and AOSP system/keymaster messages:
 * - Commands with input: paramTypes = (VALUE_INOUT, MEMREF_INPUT, MEMREF_OUTPUT, NONE)
 * - Commands without input: paramTypes = (NONE, NONE, MEMREF_OUTPUT, NONE)
 * - Both shared-memory buffers are 0x23000 bytes (matching the vendor HAL).
 *
 * Strictly enforces km_command_allowed() before every TEE call and clears
 * shared memory after every exchange. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "km-messages.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/tee.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define BEANPOD_TEE_DEVICE	"/dev/tee0"
#define BEANPOD_KM_SHM_SIZE	0x23000u
#define BEANPOD_KM_MSG_VERSION	4u

static const uint8_t beanpod_km_uuid[16] = {
	0xc0, 0x9c, 0x9c, 0x5d, 0xaa, 0x50, 0x4b, 0x78,
	0xb0, 0xe4, 0x6e, 0xda, 0x61, 0x55, 0x6c, 0x3a,
};

struct beanpod_shm {
	int fd;
	int32_t id;
	size_t size;
	uint8_t *buf;
};

struct keymint_backend {
	int tee_fd;
	uint32_t session;
	uint32_t msg_version;
	struct beanpod_shm in;
	struct beanpod_shm out;
};

static int alloc_shm(int tee_fd, size_t size, struct beanpod_shm *shm)
{
	struct tee_ioctl_shm_alloc_data sd = { .size = size };
	int fd = ioctl(tee_fd, TEE_IOC_SHM_ALLOC, &sd);
	if (fd < 0)
		return -errno;
	if (sd.size < size) {
		close(fd);
		return -ENOMEM;
	}
	uint8_t *buf = mmap(NULL, sd.size, PROT_READ | PROT_WRITE,
			    MAP_SHARED, fd, 0);
	if (buf == MAP_FAILED) {
		int e = errno;
		close(fd);
		return -e;
	}
	shm->fd = fd;
	shm->id = sd.id;
	shm->size = sd.size;
	shm->buf = buf;
	return 0;
}

static void free_shm(struct beanpod_shm *shm)
{
	if (shm->buf) {
		keymint_clear(shm->buf, shm->size);
		munmap(shm->buf, shm->size);
		shm->buf = NULL;
	}
	if (shm->fd >= 0) {
		close(shm->fd);
		shm->fd = -1;
	}
	shm->size = 0;
	shm->id = 0;
}

int keymint_backend_open(struct keymint_backend **backend)
{
	if (!backend)
		return -EINVAL;
	*backend = NULL;

	int tee_fd = open(BEANPOD_TEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (tee_fd < 0)
		return -errno;

	struct {
		struct tee_ioctl_open_session_arg arg;
		struct tee_ioctl_param params[4];
	} ob = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&ob,
		.buf_len = sizeof(ob),
	};
	memcpy(ob.arg.uuid, beanpod_km_uuid, sizeof(beanpod_km_uuid));
	ob.arg.clnt_login = TEE_IOCTL_LOGIN_PUBLIC;
	ob.arg.num_params = 4;

	if (ioctl(tee_fd, TEE_IOC_OPEN_SESSION, &bd) < 0) {
		int e = errno;
		close(tee_fd);
		return -e;
	}
	if (ob.arg.ret != 0) {
		close(tee_fd);
		return -EIO;
	}

	struct keymint_backend *b = calloc(1, sizeof(*b));
	if (!b) {
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}
	b->tee_fd = tee_fd;
	b->session = ob.arg.session;
	b->msg_version = BEANPOD_KM_MSG_VERSION;
	b->in.fd = -1;
	b->out.fd = -1;

	int ret = alloc_shm(tee_fd, BEANPOD_KM_SHM_SIZE, &b->in);
	if (!ret)
		ret = alloc_shm(tee_fd, BEANPOD_KM_SHM_SIZE, &b->out);
	if (ret) {
		keymint_backend_close(b);
		return ret;
	}

	*backend = b;
	return 0;
}

void keymint_backend_close(struct keymint_backend *backend)
{
	if (!backend)
		return;
	free_shm(&backend->in);
	free_shm(&backend->out);
	if (backend->tee_fd >= 0) {
		struct tee_ioctl_close_session_arg cs = { .session = backend->session };
		ioctl(backend->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(backend->tee_fd);
	}
	free(backend);
}

static void init_result(struct keymint_result *r, const char *stage)
{
	if (r)
		*r = (struct keymint_result){ .stage = stage };
}

/* Exchange a request with input payload. Caller reads b->out.buf[0..*rsp_len]
 * and MUST clear b->out.buf afterward. */
static int invoke_with_input(struct keymint_backend *b, uint32_t cmd,
	size_t req_len, size_t *rsp_len, struct keymint_result *result)
{
	*rsp_len = 0;
	if (!km_command_allowed(cmd))
		return -EPERM;
	if (req_len > BEANPOD_KM_SHM_SIZE)
		return -EMSGSIZE;

	memset(b->out.buf, 0, BEANPOD_KM_SHM_SIZE);

	struct {
		struct tee_ioctl_invoke_arg arg;
		struct tee_ioctl_param params[4];
	} inv = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&inv,
		.buf_len = sizeof(inv),
	};

	inv.arg.func = cmd;
	inv.arg.session = b->session;
	inv.arg.num_params = 4;
	inv.params[0].attr = TEE_IOCTL_PARAM_ATTR_TYPE_VALUE_INOUT;
	inv.params[1].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_INPUT;
	inv.params[1].a = 0;
	inv.params[1].b = req_len;
	inv.params[1].c = (uint64_t)b->in.id;
	inv.params[2].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_OUTPUT;
	inv.params[2].a = 0;
	inv.params[2].b = BEANPOD_KM_SHM_SIZE;
	inv.params[2].c = (uint64_t)b->out.id;
	inv.params[3].attr = TEE_IOCTL_PARAM_ATTR_TYPE_NONE;

	int io_ret = ioctl(b->tee_fd, TEE_IOC_INVOKE, &bd);
	int io_err = io_ret < 0 ? -errno : 0;
	keymint_clear(b->in.buf, req_len);

	if (io_err) {
		if (result)
			result->exchange_status = io_err;
		return io_err;
	}
	if (inv.arg.ret != 0) {
		if (result)
			result->exchange_status = -EIO;
		return -EIO;
	}
	int32_t ta_err = (int32_t)inv.params[0].a;
	if (ta_err != 0) {
		if (result)
			result->km_error = ta_err;
		return km_error_to_errno(ta_err);
	}
	if (inv.params[2].b > BEANPOD_KM_SHM_SIZE) {
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}
	*rsp_len = (size_t)inv.params[2].b;
	if (result)
		result->reply_size = *rsp_len;
	return 0;
}

static int invoke_no_input(struct keymint_backend *b, uint32_t cmd,
	size_t *rsp_len, struct keymint_result *result)
{
	*rsp_len = 0;
	if (!km_command_allowed(cmd))
		return -EPERM;

	memset(b->out.buf, 0, BEANPOD_KM_SHM_SIZE);

	struct {
		struct tee_ioctl_invoke_arg arg;
		struct tee_ioctl_param params[4];
	} inv = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&inv,
		.buf_len = sizeof(inv),
	};

	inv.arg.func = cmd;
	inv.arg.session = b->session;
	inv.arg.num_params = 4;
	inv.params[0].attr = TEE_IOCTL_PARAM_ATTR_TYPE_NONE;
	inv.params[1].attr = TEE_IOCTL_PARAM_ATTR_TYPE_NONE;
	inv.params[2].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_OUTPUT;
	inv.params[2].a = 0;
	inv.params[2].b = BEANPOD_KM_SHM_SIZE;
	inv.params[2].c = (uint64_t)b->out.id;
	inv.params[3].attr = TEE_IOCTL_PARAM_ATTR_TYPE_NONE;

	if (ioctl(b->tee_fd, TEE_IOC_INVOKE, &bd) < 0) {
		int e = -errno;
		if (result)
			result->exchange_status = e;
		return e;
	}
	if (inv.arg.ret != 0) {
		if (result)
			result->exchange_status = -EIO;
		return -EIO;
	}
	if (inv.params[2].b > BEANPOD_KM_SHM_SIZE) {
		if (result)
			result->exchange_status = -EPROTO;
		return -EPROTO;
	}
	*rsp_len = (size_t)inv.params[2].b;
	if (result)
		result->reply_size = *rsp_len;
	return 0;
}

static int check_timestamp_ready(struct keymint_backend *b,
	struct keymint_result *result)
{
	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_timestamp_req(b->in.buf, BEANPOD_KM_SHM_SIZE, 0u,
					  &req_len);
	if (ret)
		return ret;
	ret = invoke_with_input(b, KM_CMD_GENERATE_TIMESTAMP_TOKEN, req_len,
				&rsp_len, result);
	if (!ret) {
		struct km_timestamp_token tok;
		int32_t km_err = 0;
		ret = km_decode_timestamp_rsp(b->out.buf, rsp_len, &km_err, &tok);
		if (result)
			result->km_error = km_err;
		keymint_clear(&tok, sizeof(tok));
	}
	keymint_clear(b->out.buf, rsp_len);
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

	size_t req_len = 0, rsp_len = 0;
	int32_t km_err = 0;
	int ret;

	/* 1. Configure OS version, OS patch level, and device info (idempotent). */
	init_result(result, "configure");
	ret = km_encode_configure_beanpod(backend->in.buf, BEANPOD_KM_SHM_SIZE,
					  config, &req_len);
	if (ret)
		return ret;
	ret = invoke_with_input(backend, KM_CMD_CONFIGURE, req_len, &rsp_len, result);
	if (!ret) {
		ret = km_decode_empty_rsp(backend->out.buf, rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret)
		return ret;

	/* 2. Configure vendor patch level (idempotent). */
	init_result(result, "configure vendor patchlevel");
	ret = km_encode_u32_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
				config->vendor_patchlevel, &req_len);
	if (ret)
		return ret;
	ret = invoke_with_input(backend, KM_CMD_CONFIGURE_VENDOR_PATCHLEVEL,
				req_len, &rsp_len, result);
	if (!ret) {
		ret = km_decode_empty_rsp(backend->out.buf, rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret)
		return ret;

	/* 3. Configure boot patch level (idempotent). */
	init_result(result, "configure boot patchlevel");
	uint32_t boot_pl = config->boot_patchlevel ?
			   config->boot_patchlevel :
			   ((config->os_patchlevel * 100u) | 1u);
	ret = km_encode_u32_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
				boot_pl, &req_len);
	if (ret)
		return ret;
	ret = invoke_with_input(backend, KM_CMD_BEANPOD_CONFIGURE_BOOT_PATCHLEVEL,
				req_len, &rsp_len, result);
	if (!ret) {
		ret = km_decode_empty_rsp(backend->out.buf, rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret)
		return ret;

	/* 4. Query HAL hardware info (read-only verification that TA is configured). */
	init_result(result, "get hw info");
	struct keymint_hw_info info = { 0 };
	ret = invoke_no_input(backend, KM_CMD_GET_HW_INFO, &rsp_len, result);
	if (!ret) {
		/* Unconfigured 0x0600 calls leave rsp_len == BEANPOD_KM_SHM_SIZE. */
		if (rsp_len >= BEANPOD_KM_SHM_SIZE) {
			ret = -EPROTO;
		} else {
			ret = km_decode_hw_info_rsp(backend->out.buf, rsp_len,
						    &km_err, &info);
			if (result)
				result->km_error = km_err;
		}
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret)
		return ret;

	/* 5. Check whether the shared auth-token HMAC key is already ready.
	 * On Beanpod KeyMint 3, KeyMint and Gatekeeper share an internal TEE
	 * HMAC key by default and GenerateTimestampToken succeeds immediately.
	 * Only agree a single-participant shared HMAC if the TA reports it is
	 * not yet ready. */
	init_result(result, "check shared hmac");
	ret = check_timestamp_ready(backend, result);
	if (!ret) {
		info.shared_hmac_agreed = true;
		if (hw_info)
			*hw_info = info;
		return 0;
	}
	if ((result && result->exchange_status) ||
	    (result && result->km_error != KEYMINT_ERR_KEYMASTER_NOT_CONFIGURED &&
	     result->km_error != KEYMINT_ERR_HARDWARE_NOT_YET_AVAILABLE))
		return ret;

	struct km_hmac_params hmac_params = { 0 };
	init_result(result, "get hmac sharing parameters");
	ret = invoke_no_input(backend, KM_CMD_GET_HMAC_SHARING_PARAMETERS,
			      &rsp_len, result);
	if (!ret) {
		if (rsp_len >= BEANPOD_KM_SHM_SIZE) {
			ret = -EPROTO;
		} else {
			ret = km_decode_hmac_params_rsp(backend->out.buf, rsp_len,
							&km_err, &hmac_params);
			if (result)
				result->km_error = km_err;
		}
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret) {
		keymint_clear(&hmac_params, sizeof(hmac_params));
		return ret;
	}

	init_result(result, "compute shared hmac");
	ret = km_encode_compute_shared_hmac_req(backend->in.buf,
						BEANPOD_KM_SHM_SIZE,
						&hmac_params, &req_len);
	keymint_clear(&hmac_params, sizeof(hmac_params));
	if (ret)
		return ret;
	ret = invoke_with_input(backend, KM_CMD_COMPUTE_SHARED_HMAC,
				req_len, &rsp_len, result);
	if (!ret) {
		ret = km_decode_compute_shared_hmac_rsp(backend->out.buf,
							rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret)
		return ret;

	init_result(result, "verify shared hmac");
	ret = check_timestamp_ready(backend, result);
	if (ret)
		return ret;

	info.shared_hmac_agreed = true;
	if (hw_info)
		*hw_info = info;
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

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_generate_disk_key_req(backend->in.buf,
						  BEANPOD_KM_SHM_SIZE,
						  backend->msg_version,
						  secure_user_id, now_ms,
						  &req_len);
	if (ret)
		return ret;

	init_result(result, "generate key");
	ret = invoke_with_input(backend, KM_CMD_GENERATE_KEY, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_generate_key_rsp(backend->out.buf, rsp_len,
						 backend->msg_version,
						 secure_user_id,
						 &km_err, key_out);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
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

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_begin_gcm_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
					  purpose, key, nonce_in, &req_len);
	if (ret)
		return ret;

	init_result(result, "begin");
	ret = invoke_with_input(backend, KM_CMD_BEGIN_OPERATION, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_begin_gcm_rsp(backend->out.buf, rsp_len, purpose,
					      &km_err, op_handle, nonce_out);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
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
	if (!backend || !consumed || !output_size)
		return -EINVAL;

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_update_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
				       op_handle, aad, aad_size,
				       input, input_size, auth_token, &req_len);
	if (ret)
		return ret;

	init_result(result, "update");
	ret = invoke_with_input(backend, KM_CMD_UPDATE_OPERATION, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_update_rsp(backend->out.buf, rsp_len, &km_err,
					   consumed, output, output_cap,
					   output_size);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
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
	if (!backend || !output_size)
		return -EINVAL;

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_finish_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
				       backend->msg_version, op_handle,
				       aad, aad_size, input, input_size,
				       auth_token, &req_len);
	if (ret)
		return ret;

	init_result(result, "finish");
	ret = invoke_with_input(backend, KM_CMD_FINISH_OPERATION, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_finish_rsp(backend->out.buf, rsp_len, &km_err,
					   output, output_cap, output_size);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	if (ret && output && output_cap)
		keymint_clear(output, output_cap);
	return ret;
}

int keymint_backend_abort(struct keymint_backend *backend,
	uint64_t op_handle,
	struct keymint_result *result)
{
	init_result(result, "input");
	if (!backend)
		return -EINVAL;

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_abort_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
				      op_handle, &req_len);
	if (ret)
		return ret;

	init_result(result, "abort");
	ret = invoke_with_input(backend, KM_CMD_ABORT_OPERATION, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_empty_rsp(backend->out.buf, rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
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

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_upgrade_key_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
					    key, &req_len);
	if (ret)
		return ret;

	init_result(result, "upgrade key");
	ret = invoke_with_input(backend, KM_CMD_UPGRADE_KEY, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_upgrade_key_rsp(backend->out.buf, rsp_len,
						&km_err, upgraded_out);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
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

	size_t req_len = 0, rsp_len = 0;
	int ret = km_encode_delete_key_req(backend->in.buf, BEANPOD_KM_SHM_SIZE,
					   key, &req_len);
	if (ret)
		return ret;

	init_result(result, "delete key");
	ret = invoke_with_input(backend, KM_CMD_DELETE_KEY, req_len,
				&rsp_len, result);
	if (!ret) {
		int32_t km_err = 0;
		ret = km_decode_empty_rsp(backend->out.buf, rsp_len, &km_err);
		if (result)
			result->km_error = km_err;
	}
	keymint_clear(backend->out.buf, rsp_len);
	return ret;
}
