/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Gatekeeper worker's backend for Trustonic Kinibi 500a: talks to
 * tlTeeGatekeeper (UUID 07061000000000000000000000000000) through
 * /dev/mobicore-user using its 460-byte native TCI protocol and bulk
 * memory mappings, as stock libMcGatekeeper.so does.
 *
 * Failure records (372 bytes) live under GATEKEEPER_STATE_DIRECTORY so
 * throttling persists across reboots without touching /persist. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <sys/types.h>
#include "gatekeeper-backend.h"
#include "../g3s/trustonic/mc_user.h"

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

#ifndef GATEKEEPER_STATE_DIRECTORY
#define GATEKEEPER_STATE_DIRECTORY "/var/lib/trustonic-gatekeeper"
#endif

#define TRUSTONIC_DEVICE "/dev/mobicore-user"
#define TRUSTONIC_GK_TCI_LEN 0x1ccu
#define TRUSTONIC_GK_CMD_ENROLL 1u
#define TRUSTONIC_GK_CMD_VERIFY 2u
#define TRUSTONIC_GK_FAILREC_OFF 0x56u
#define TRUSTONIC_GK_FAILREC_LEN 372u
#define TRUSTONIC_HANDLE_SIZE 58u
#define TRUSTONIC_HANDLE_SID 1u

/* gatekeeper_error_t */
#define TRUSTONIC_GK_NONE 0u
#define TRUSTONIC_GK_INVALID 1u
#define TRUSTONIC_GK_RETRY 2u

struct __attribute__((packed)) mc_bulk_ref {
	uint32_t sva;
	uint32_t len;
};

struct gatekeeper_backend {
	int fd;
	uint32_t sid;
	uint8_t *tci;
};

static uint32_t get32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 |
	       (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static uint64_t get64(const uint8_t *p)
{
	return get32(p) | (uint64_t)get32(p + 4) << 32;
}

static int credential_valid(const struct gatekeeper_credential *c)
{
	return c && c->uid == GATEKEEPER_NATIVE_UID && c->secure_user_id &&
	       c->handle_size == TRUSTONIC_HANDLE_SIZE;
}

static int password_valid(const uint8_t *p, size_t size)
{
	return p && size && size <= GATEKEEPER_PASSWORD_MAX;
}

static void load_failure_records(uint8_t out[TRUSTONIC_GK_FAILREC_LEN])
{
	char path[256];
	snprintf(path, sizeof(path), "%s/failure_records.dat", GATEKEEPER_STATE_DIRECTORY);
	int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0)
		return;
	ssize_t n = read(fd, out, TRUSTONIC_GK_FAILREC_LEN);
	if (n < 0 || (size_t)n > TRUSTONIC_GK_FAILREC_LEN)
		memset(out, 0, TRUSTONIC_GK_FAILREC_LEN);
	close(fd);
}

static int save_failure_records(const uint8_t data[TRUSTONIC_GK_FAILREC_LEN])
{
	char path[256], tmp[272];
	snprintf(path, sizeof(path), "%s/failure_records.dat", GATEKEEPER_STATE_DIRECTORY);
	snprintf(tmp, sizeof(tmp), "%s/.failure_records.tmp", GATEKEEPER_STATE_DIRECTORY);
	int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
	if (fd < 0)
		return -errno;
	ssize_t n = write(fd, data, TRUSTONIC_GK_FAILREC_LEN);
	int err = (n == (ssize_t)TRUSTONIC_GK_FAILREC_LEN && fsync(fd) == 0) ? 0 : (errno ? errno : EIO);
	close(fd);
	if (err || rename(tmp, path) < 0) {
		int e = err ? err : errno;
		unlink(tmp);
		return -e;
	}
	return 0;
}

static int map_copy(struct gatekeeper_backend *b, const uint8_t *src, size_t len,
		    uint8_t **buf_out, struct mc_ioctl_map *map_out, struct mc_bulk_ref *ref_out)
{
	*buf_out = NULL;
	memset(map_out, 0, sizeof(*map_out));
	memset(ref_out, 0, sizeof(*ref_out));
	if (!src || !len)
		return 0;

	size_t alloc_len = (len + 4095u) & ~4095u;
	void *raw = NULL;
	if (posix_memalign(&raw, 4096, alloc_len) != 0 || !raw)
		return -ENOMEM;
	memset(raw, 0, alloc_len);
	memcpy(raw, src, len);

	map_out->sid = b->sid;
	map_out->buf.va = (uint64_t)(uintptr_t)raw;
	map_out->buf.len = (uint32_t)len;
	map_out->buf.flags = MC_IO_MAP_INPUT_OUTPUT;
	if (ioctl(b->fd, MC_IO_MAP, map_out) < 0) {
		int e = errno;
		gatekeeper_clear(raw, alloc_len);
		free(raw);
		return -e;
	}
	*buf_out = raw;
	ref_out->sva = (uint32_t)map_out->buf.sva;
	ref_out->len = (uint32_t)len;
	return 0;
}

static void unmap_free(struct gatekeeper_backend *b, uint8_t *buf, size_t len,
		       struct mc_ioctl_map *map)
{
	if (!buf)
		return;
	ioctl(b->fd, MC_IO_UNMAP, map);
	size_t alloc_len = (len + 4095u) & ~4095u;
	gatekeeper_clear(buf, alloc_len);
	free(buf);
}

static int secure_call(struct gatekeeper_backend *b)
{
	if (ioctl(b->fd, MC_IO_NOTIFY, (unsigned long)b->sid) < 0)
		return -errno;
	struct mc_ioctl_wait w = { .sid = b->sid, .timeout = 30000 };
	if (ioctl(b->fd, MC_IO_WAIT, &w) < 0)
		return -errno;
	return 0;
}

int gatekeeper_backend_open(struct gatekeeper_backend **backend, const char *layout)
{
	(void)layout;
	*backend = NULL;
	int fd = open(TRUSTONIC_DEVICE, O_RDWR | O_CLOEXEC);
	if (fd < 0)
		return -errno;

	void *tci = NULL;
	if (posix_memalign(&tci, 4096, 4096) != 0 || !tci) {
		close(fd);
		return -ENOMEM;
	}
	memset(tci, 0, 4096);

	/* tlTeeGatekeeper UUID: 07061000000000000000000000000000 */
	static const uint8_t gk_uuid[16] = {
		0x07, 0x06, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
		0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
	};
	struct mc_ioctl_open_session os = { 0 };
	memcpy(os.uuid.value, gk_uuid, 16);
	os.is_gp_uuid = 0;
	os.tci = (uint64_t)(uintptr_t)tci;
	os.tcilen = TRUSTONIC_GK_TCI_LEN;

	if (ioctl(fd, MC_IO_OPEN_SESSION, &os) < 0) {
		int e = errno;
		free(tci);
		close(fd);
		return -e;
	}

	struct gatekeeper_backend *b = calloc(1, sizeof(*b));
	if (!b) {
		ioctl(fd, MC_IO_CLOSE_SESSION, (unsigned long)os.sid);
		free(tci);
		close(fd);
		return -ENOMEM;
	}
	b->fd = fd;
	b->sid = os.sid;
	b->tci = tci;
	*backend = b;
	return 0;
}

void gatekeeper_backend_close(struct gatekeeper_backend *backend)
{
	if (!backend)
		return;
	ioctl(backend->fd, MC_IO_CLOSE_SESSION, (unsigned long)backend->sid);
	gatekeeper_clear(backend->tci, 4096);
	free(backend->tci);
	close(backend->fd);
	free(backend);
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

	uint8_t *b_des = NULL, *b_cur_pw = NULL, *b_cur_hdl = NULL;
	struct mc_ioctl_map m_des, m_cur_pw, m_cur_hdl;
	struct mc_bulk_ref r_des, r_cur_pw, r_cur_hdl;
	int ret;

	ret = map_copy(backend, desired, desired_size, &b_des, &m_des, &r_des);
	if (!ret && current)
		ret = map_copy(backend, current->handle, current->handle_size, &b_cur_hdl, &m_cur_hdl, &r_cur_hdl);
	else {
		memset(&m_cur_hdl, 0, sizeof(m_cur_hdl));
		memset(&r_cur_hdl, 0, sizeof(r_cur_hdl));
	}
	if (!ret && current)
		ret = map_copy(backend, password, password_size, &b_cur_pw, &m_cur_pw, &r_cur_pw);
	else {
		memset(&m_cur_pw, 0, sizeof(m_cur_pw));
		memset(&r_cur_pw, 0, sizeof(r_cur_pw));
	}

	if (!ret) {
		memset(backend->tci, 0, TRUSTONIC_GK_TCI_LEN);
		uint32_t cmd = TRUSTONIC_GK_CMD_ENROLL;
		memcpy(backend->tci + 0x00, &cmd, 4);
		memcpy(backend->tci + 0x0c, &uid, 4);
		memcpy(backend->tci + 0x10, &r_cur_hdl, 8);
		memcpy(backend->tci + 0x18, &r_cur_pw, 8);
		memcpy(backend->tci + 0x20, &r_des, 8);
		load_failure_records(backend->tci + TRUSTONIC_GK_FAILREC_OFF);

		result->stage = "exchange";
		ret = secure_call(backend);
		result->exchange_status = ret;
	}

	if (!ret) {
		(void)save_failure_records(backend->tci + TRUSTONIC_GK_FAILREC_OFF);
		uint32_t gk_ret = get32(backend->tci + 0x04);
		uint32_t retry_ms = get32(backend->tci + 0x46);
		result->service_status = (int32_t)gk_ret;
		result->retry_ms = retry_ms;
		result->stage = "response semantics";
		if (gk_ret == TRUSTONIC_GK_RETRY) {
			ret = retry_ms ? -EAGAIN : -EPROTO;
		} else if (gk_ret != TRUSTONIC_GK_NONE) {
			ret = gk_ret == TRUSTONIC_GK_INVALID ? -EACCES : -EREMOTEIO;
		} else {
			const uint8_t *handle = backend->tci + 0x0c;
			uint64_t sid = get64(handle + TRUSTONIC_HANDLE_SID);
			result->stage = "credential binding";
			if (!sid || (current && sid != current->secure_user_id)) {
				ret = -EPROTO;
			} else {
				output->uid = uid;
				output->secure_user_id = sid;
				output->handle_size = TRUSTONIC_HANDLE_SIZE;
				memcpy(output->handle, handle, TRUSTONIC_HANDLE_SIZE);
			}
		}
	}

	gatekeeper_clear(backend->tci, TRUSTONIC_GK_TCI_LEN);
	unmap_free(backend, b_cur_pw, current ? password_size : 0, &m_cur_pw);
	unmap_free(backend, b_cur_hdl, current ? current->handle_size : 0, &m_cur_hdl);
	unmap_free(backend, b_des, desired_size, &m_des);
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

	uint8_t *b_hdl = NULL, *b_pw = NULL;
	struct mc_ioctl_map m_hdl, m_pw;
	struct mc_bulk_ref r_hdl, r_pw;
	int ret;

	ret = map_copy(backend, credential->handle, credential->handle_size, &b_hdl, &m_hdl, &r_hdl);
	if (!ret)
		ret = map_copy(backend, password, password_size, &b_pw, &m_pw, &r_pw);

	if (!ret) {
		memset(backend->tci, 0, TRUSTONIC_GK_TCI_LEN);
		uint32_t cmd = TRUSTONIC_GK_CMD_VERIFY;
		uint32_t uid = credential->uid;
		memcpy(backend->tci + 0x00, &cmd, 4);
		memcpy(backend->tci + 0x0c, &uid, 4);
		memcpy(backend->tci + 0x10, &challenge, 8);
		memcpy(backend->tci + 0x18, &r_hdl, 8);
		memcpy(backend->tci + 0x20, &r_pw, 8);
		load_failure_records(backend->tci + TRUSTONIC_GK_FAILREC_OFF);

		result->stage = "exchange";
		ret = secure_call(backend);
		result->exchange_status = ret;
	}

	if (!ret) {
		(void)save_failure_records(backend->tci + TRUSTONIC_GK_FAILREC_OFF);
		uint32_t gk_ret = get32(backend->tci + 0x04);
		uint32_t retry_ms = get32(backend->tci + 0x0d);
		result->service_status = (int32_t)gk_ret;
		result->retry_ms = retry_ms;
		result->stage = "response semantics";
		if (gk_ret == TRUSTONIC_GK_RETRY) {
			ret = retry_ms ? -EAGAIN : -EPROTO;
		} else if (gk_ret != TRUSTONIC_GK_NONE) {
			ret = gk_ret == TRUSTONIC_GK_INVALID ? -EACCES : -EREMOTEIO;
		} else {
			const uint8_t *hat = backend->tci + 0x11;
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

	gatekeeper_clear(backend->tci, TRUSTONIC_GK_TCI_LEN);
	unmap_free(backend, b_pw, password_size, &m_pw);
	unmap_free(backend, b_hdl, credential->handle_size, &m_hdl);
	return ret;
}
