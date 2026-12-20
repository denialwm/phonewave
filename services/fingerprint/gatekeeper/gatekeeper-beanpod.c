/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Gatekeeper worker's backend for Microtrust Beanpod iSEE TEE: talks to
 * the Beanpod Gatekeeper TA (UUID c1882f2d-885e-4e13-a8c8-e2622461b2fa) over
 * /dev/tee0 using command 0x51 with a 4096-byte MEMREF_INOUT buffer, matching
 * gatekeeper.beanpod.so. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "gatekeeper-backend.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/tee.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#define BEANPOD_TEE_DEVICE	"/dev/tee0"
#define BEANPOD_GK_FUNC		0x51u
#define BEANPOD_GK_BUF_SIZE	4096u
#define BEANPOD_GK_CMD_ENROLL	1u
#define BEANPOD_GK_CMD_VERIFY	2u
#define BEANPOD_GK_HANDLE_SIZE	58u
#define BEANPOD_GK_HANDLE_SID	1u
/* Beanpod Gatekeeper TA rejects passwords longer than 99 bytes. */
#define BEANPOD_GK_PW_MAX	99u

/* Beanpod Gatekeeper TA status codes */
#define BEANPOD_GK_OK		0u
#define BEANPOD_GK_BAD_PARAM	1u
#define BEANPOD_GK_RETRY	2u
#define BEANPOD_GK_BAD_PW	4u

struct gatekeeper_backend {
	int tee_fd;
	uint32_t session;
	int shm_fd;
	int32_t shm_id;
	size_t shm_size;
	uint8_t *buf;
};

static const uint8_t beanpod_gk_uuid[16] = {
	0xc1, 0x88, 0x2f, 0x2d, 0x88, 0x5e, 0x4e, 0x13,
	0xa8, 0xc8, 0xe2, 0x62, 0x24, 0x61, 0xb2, 0xfa,
};

static uint32_t get32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static uint64_t get64(const uint8_t *p)
{
	return get32(p) | ((uint64_t)get32(p + 4) << 32);
}

static void put32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static void put64(uint8_t *p, uint64_t v)
{
	put32(p, (uint32_t)v);
	put32(p + 4, (uint32_t)(v >> 32));
}

static int credential_valid(const struct gatekeeper_credential *c)
{
	return c && c->uid == GATEKEEPER_NATIVE_UID && c->secure_user_id &&
	       c->handle_size == BEANPOD_GK_HANDLE_SIZE;
}

static int password_valid(const uint8_t *p, size_t size)
{
	return p && size > 0 && size <= BEANPOD_GK_PW_MAX;
}

int gatekeeper_backend_open(struct gatekeeper_backend **backend, const char *layout)
{
	(void)layout;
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
	memcpy(ob.arg.uuid, beanpod_gk_uuid, 16);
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

	struct tee_ioctl_shm_alloc_data sd = { .size = BEANPOD_GK_BUF_SIZE };
	int shm_fd = ioctl(tee_fd, TEE_IOC_SHM_ALLOC, &sd);
	if (shm_fd < 0) {
		int e = errno;
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -e;
	}
	if (sd.size < BEANPOD_GK_BUF_SIZE) {
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}
	uint8_t *buf = mmap(NULL, sd.size, PROT_READ | PROT_WRITE,
			    MAP_SHARED, shm_fd, 0);
	if (buf == MAP_FAILED) {
		int e = errno;
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -e;
	}

	struct gatekeeper_backend *b = calloc(1, sizeof(*b));
	if (!b) {
		munmap(buf, sd.size);
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}

	b->tee_fd = tee_fd;
	b->session = ob.arg.session;
	b->shm_fd = shm_fd;
	b->shm_id = sd.id;
	b->shm_size = sd.size;
	b->buf = buf;
	*backend = b;
	return 0;
}

void gatekeeper_backend_close(struct gatekeeper_backend *backend)
{
	if (!backend)
		return;
	gatekeeper_clear(backend->buf, backend->shm_size);
	munmap(backend->buf, backend->shm_size);
	close(backend->shm_fd);
	struct tee_ioctl_close_session_arg cs = { .session = backend->session };
	ioctl(backend->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
	close(backend->tee_fd);
	free(backend);
}

static int invoke_gk(struct gatekeeper_backend *b)
{
	struct {
		struct tee_ioctl_invoke_arg arg;
		struct tee_ioctl_param params[4];
	} inv = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&inv,
		.buf_len = sizeof(inv),
	};

	inv.arg.func = BEANPOD_GK_FUNC;
	inv.arg.session = b->session;
	inv.arg.num_params = 4;
	inv.params[0].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_INOUT;
	inv.params[0].a = 0;
	inv.params[0].b = BEANPOD_GK_BUF_SIZE;
	inv.params[0].c = (uint64_t)b->shm_id;

	if (ioctl(b->tee_fd, TEE_IOC_INVOKE, &bd) < 0)
		return -errno;
	if (inv.arg.ret != 0)
		return -EIO;
	return 0;
}

int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
	const struct gatekeeper_credential *current,
	const uint8_t *password, size_t password_size,
	const uint8_t *desired, size_t desired_size,
	struct gatekeeper_credential *output, struct gatekeeper_result *result)
{
	if (output && output != current)
		gatekeeper_clear(output, sizeof(*output));
	if (!result)
		return -EINVAL;
	*result = (struct gatekeeper_result){ .stage = "input" };
	if (!backend || !output || output == current)
		return -EINVAL;
	if (uid != GATEKEEPER_NATIVE_UID || !password_valid(desired, desired_size) ||
	    (current ? (!credential_valid(current) || !password_valid(password, password_size)) :
		       password_size != 0))
		return -EINVAL;

	uint32_t cur_hdl_len = current ? (uint32_t)current->handle_size : 0u;
	uint32_t cur_pw_len = current ? (uint32_t)password_size : 0u;
	uint32_t des_pw_len = (uint32_t)desired_size;

	memset(backend->buf, 0, BEANPOD_GK_BUF_SIZE);
	backend->buf[0] = BEANPOD_GK_CMD_ENROLL;
	put32(backend->buf + 1, uid);
	put32(backend->buf + 5, cur_hdl_len);
	put32(backend->buf + 9, cur_pw_len);
	put32(backend->buf + 13, des_pw_len);

	uint8_t *p = backend->buf + 21;
	if (cur_hdl_len) {
		memcpy(p, current->handle, cur_hdl_len);
		p += cur_hdl_len;
	}
	if (cur_pw_len) {
		memcpy(p, password, cur_pw_len);
		p += cur_pw_len;
	}
	memcpy(p, desired, des_pw_len);

	result->stage = "exchange";
	int ret = invoke_gk(backend);
	result->exchange_status = ret;

	if (!ret) {
		uint32_t status = get32(backend->buf + 0);
		uint32_t handle_len = get32(backend->buf + 4);
		uint32_t retry_ms = get32(backend->buf + 8);
		result->retry_ms = 0;
		result->stage = "response semantics";
		if (status == BEANPOD_GK_RETRY) {
			result->service_status = -2;
			result->retry_ms = retry_ms;
			ret = retry_ms ? -EAGAIN : -EPROTO;
		} else if (status == BEANPOD_GK_BAD_PW) {
			result->service_status = -1;
			ret = -EACCES;
		} else if (status == BEANPOD_GK_BAD_PARAM) {
			result->service_status = (int32_t)status;
			ret = -EINVAL;
		} else if (status != BEANPOD_GK_OK) {
			result->service_status = (int32_t)status;
			ret = -EREMOTEIO;
		} else if (handle_len != BEANPOD_GK_HANDLE_SIZE) {
			result->service_status = 0;
			ret = -EPROTO;
		} else {
			result->service_status = 0;
			const uint8_t *handle = backend->buf + 12;
			uint64_t sid = get64(handle + BEANPOD_GK_HANDLE_SID);
			result->stage = "credential binding";
			if (!sid || (current && sid != current->secure_user_id)) {
				ret = -EPROTO;
			} else {
				output->uid = uid;
				output->secure_user_id = sid;
				output->handle_size = BEANPOD_GK_HANDLE_SIZE;
				memcpy(output->handle, handle, BEANPOD_GK_HANDLE_SIZE);
			}
		}
	}

	gatekeeper_clear(backend->buf, BEANPOD_GK_BUF_SIZE);
	return ret;
}

int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
	const struct gatekeeper_credential *credential, uint64_t challenge,
	const uint8_t *password, size_t password_size,
	uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result)
{
	if (token)
		gatekeeper_clear(token, GATEKEEPER_HAT_SIZE);
	if (!result || !token)
		return -EINVAL;
	*result = (struct gatekeeper_result){ .stage = "input" };
	if (!backend || !credential_valid(credential) || !password_valid(password, password_size))
		return -EINVAL;

	memset(backend->buf, 0, BEANPOD_GK_BUF_SIZE);
	backend->buf[0] = BEANPOD_GK_CMD_VERIFY;
	put32(backend->buf + 1, credential->uid);
	put64(backend->buf + 5, challenge);
	put32(backend->buf + 13, (uint32_t)credential->handle_size);
	put32(backend->buf + 17, (uint32_t)password_size);
	memcpy(backend->buf + 21, credential->handle, credential->handle_size);
	memcpy(backend->buf + 21 + credential->handle_size, password, password_size);

	result->stage = "exchange";
	int ret = invoke_gk(backend);
	result->exchange_status = ret;

	if (!ret) {
		uint32_t status = get32(backend->buf + 0);
		uint32_t hat_len = get32(backend->buf + 4);
		uint32_t retry_ms = get32(backend->buf + 9);
		result->retry_ms = 0;
		result->stage = "response semantics";
		if (status == BEANPOD_GK_RETRY) {
			result->service_status = -2;
			result->retry_ms = retry_ms;
			ret = retry_ms ? -EAGAIN : -EPROTO;
		} else if (status == BEANPOD_GK_BAD_PW) {
			result->service_status = -1;
			ret = -EACCES;
		} else if (status == BEANPOD_GK_BAD_PARAM) {
			result->service_status = (int32_t)status;
			ret = -EINVAL;
		} else if (status != BEANPOD_GK_OK) {
			result->service_status = (int32_t)status;
			ret = -EREMOTEIO;
		} else if (hat_len != GATEKEEPER_HAT_SIZE) {
			result->service_status = 0;
			ret = -EPROTO;
		} else {
			result->service_status = 0;
			const uint8_t *hat = backend->buf + 13;
			unsigned mac_nonzero = 0;
			for (unsigned i = 37; i < GATEKEEPER_HAT_SIZE; i++)
				mac_nonzero |= hat[i];
			result->stage = "token binding";
			if (hat[0] || get64(hat + 1) != challenge ||
			    get64(hat + 9) != credential->secure_user_id ||
			    memcmp(hat + 25, "\0\0\0\1", 4) || !mac_nonzero)
				ret = -EPROTO;
			else
				memcpy(token, hat, GATEKEEPER_HAT_SIZE);
		}
	}

	gatekeeper_clear(backend->buf, BEANPOD_GK_BUF_SIZE);
	return ret;
}
