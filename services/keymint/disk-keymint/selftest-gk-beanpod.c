/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Beanpod Gatekeeper TA client for keymint-selftest, using the same wire
 * format as services/fingerprint/gatekeeper/gatekeeper-beanpod.c on isolated
 * test UIDs (never GATEKEEPER_NATIVE_UID = 941003). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "selftest-gk.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/tee.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#define BP_GK_FUNC		0x51u
#define BP_GK_BUF_SIZE		4096u
#define BP_GK_CMD_ENROLL	1u
#define BP_GK_CMD_VERIFY	2u
#define BP_GK_HANDLE_SIZE	58u
#define BP_GK_OK		0u
#define BP_GK_RETRY		2u
#define BP_GK_BAD_PW		4u

static const uint8_t bp_gk_uuid[16] = {
	0xc1, 0x88, 0x2f, 0x2d, 0x88, 0x5e, 0x4e, 0x13,
	0xa8, 0xc8, 0xe2, 0x62, 0x24, 0x61, 0xb2, 0xfa,
};

struct selftest_gk {
	int tee_fd;
	uint32_t session;
	int shm_fd;
	int32_t shm_id;
	size_t shm_size;
	uint8_t *buf;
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

int selftest_gk_open(struct selftest_gk **out)
{
	*out = NULL;
	int tee_fd = open("/dev/tee0", O_RDWR | O_CLOEXEC);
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
	memcpy(ob.arg.uuid, bp_gk_uuid, sizeof(bp_gk_uuid));
	ob.arg.clnt_login = TEE_IOCTL_LOGIN_PUBLIC;
	ob.arg.num_params = 4;
	if (ioctl(tee_fd, TEE_IOC_OPEN_SESSION, &bd) < 0 || ob.arg.ret != 0) {
		close(tee_fd);
		return -EIO;
	}

	struct tee_ioctl_shm_alloc_data sd = { .size = BP_GK_BUF_SIZE };
	int shm_fd = ioctl(tee_fd, TEE_IOC_SHM_ALLOC, &sd);
	if (shm_fd < 0 || sd.size < BP_GK_BUF_SIZE) {
		if (shm_fd >= 0)
			close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}
	uint8_t *buf = mmap(NULL, sd.size, PROT_READ | PROT_WRITE, MAP_SHARED,
			    shm_fd, 0);
	if (buf == MAP_FAILED) {
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}

	struct selftest_gk *gk = calloc(1, sizeof(*gk));
	if (!gk) {
		munmap(buf, sd.size);
		close(shm_fd);
		struct tee_ioctl_close_session_arg cs = { .session = ob.arg.session };
		ioctl(tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
		close(tee_fd);
		return -ENOMEM;
	}
	gk->tee_fd = tee_fd;
	gk->session = ob.arg.session;
	gk->shm_fd = shm_fd;
	gk->shm_id = sd.id;
	gk->shm_size = sd.size;
	gk->buf = buf;
	*out = gk;
	return 0;
}

void selftest_gk_close(struct selftest_gk *gk)
{
	if (!gk)
		return;
	if (gk->buf) {
		keymint_clear(gk->buf, gk->shm_size);
		munmap(gk->buf, gk->shm_size);
	}
	close(gk->shm_fd);
	struct tee_ioctl_close_session_arg cs = { .session = gk->session };
	ioctl(gk->tee_fd, TEE_IOC_CLOSE_SESSION, &cs);
	close(gk->tee_fd);
	free(gk);
}

static int invoke_gk(struct selftest_gk *gk)
{
	struct {
		struct tee_ioctl_invoke_arg arg;
		struct tee_ioctl_param params[4];
	} inv = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&inv,
		.buf_len = sizeof(inv),
	};
	inv.arg.func = BP_GK_FUNC;
	inv.arg.session = gk->session;
	inv.arg.num_params = 4;
	inv.params[0].attr = TEE_IOCTL_PARAM_ATTR_TYPE_MEMREF_INOUT;
	inv.params[0].b = BP_GK_BUF_SIZE;
	inv.params[0].c = (uint64_t)gk->shm_id;
	if (ioctl(gk->tee_fd, TEE_IOC_INVOKE, &bd) < 0 || inv.arg.ret != 0)
		return -EIO;
	return 0;
}

int selftest_gk_enroll(struct selftest_gk *gk, uint32_t uid, const char *pin,
	uint8_t handle[SELFTEST_GK_HANDLE_MAX], size_t *handle_size,
	uint64_t *sid)
{
	size_t pw_len = strlen(pin);
	if (!gk || uid == 941003u || pw_len == 0 || pw_len > 99u)
		return -EINVAL;

	memset(gk->buf, 0, BP_GK_BUF_SIZE);
	gk->buf[0] = BP_GK_CMD_ENROLL;
	put32(gk->buf + 1, uid);
	put32(gk->buf + 13, (uint32_t)pw_len);
	memcpy(gk->buf + 21, pin, pw_len);

	int ret = invoke_gk(gk);
	if (!ret) {
		uint32_t st = get32(gk->buf + 0);
		uint32_t hlen = get32(gk->buf + 4);
		if (st == BP_GK_RETRY) {
			ret = -EAGAIN;
		} else if (st != BP_GK_OK || hlen != BP_GK_HANDLE_SIZE) {
			ret = -EPROTO;
		} else {
			memcpy(handle, gk->buf + 12, BP_GK_HANDLE_SIZE);
			*handle_size = BP_GK_HANDLE_SIZE;
			*sid = get64(handle + 1);
		}
	}
	keymint_clear(gk->buf, BP_GK_BUF_SIZE);
	return ret;
}

int selftest_gk_verify(struct selftest_gk *gk, uint32_t uid,
	const uint8_t *handle, size_t handle_size, uint64_t challenge,
	const char *pin, uint8_t token[KEYMINT_HAT_SIZE], uint32_t *retry_ms)
{
	size_t pw_len = strlen(pin);
	if (retry_ms)
		*retry_ms = 0;
	if (!gk || uid == 941003u || handle_size != BP_GK_HANDLE_SIZE ||
	    pw_len == 0 || pw_len > 99u)
		return -EINVAL;

	memset(gk->buf, 0, BP_GK_BUF_SIZE);
	gk->buf[0] = BP_GK_CMD_VERIFY;
	put32(gk->buf + 1, uid);
	put64(gk->buf + 5, challenge);
	put32(gk->buf + 13, (uint32_t)handle_size);
	put32(gk->buf + 17, (uint32_t)pw_len);
	memcpy(gk->buf + 21, handle, handle_size);
	memcpy(gk->buf + 21 + handle_size, pin, pw_len);

	int ret = invoke_gk(gk);
	if (!ret) {
		uint32_t st = get32(gk->buf + 0);
		uint32_t hat_len = get32(gk->buf + 4);
		uint32_t r_ms = get32(gk->buf + 9);
		if (st == BP_GK_RETRY) {
			if (retry_ms)
				*retry_ms = r_ms;
			ret = -EAGAIN;
		} else if (st == BP_GK_BAD_PW) {
			ret = -EACCES;
		} else if (st != BP_GK_OK || hat_len != KEYMINT_HAT_SIZE) {
			ret = -EPROTO;
		} else if (token) {
			memcpy(token, gk->buf + 13, KEYMINT_HAT_SIZE);
		}
	}
	keymint_clear(gk->buf, BP_GK_BUF_SIZE);
	return ret;
}
