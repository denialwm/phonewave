// SPDX-License-Identifier: LGPL-2.1-or-later
/* The Gatekeeper worker's backend for barbet: Gatekeeper inside keymaster64
 * through /dev/qsee_app, the kernel's root-only command channel. This
 * firmware's qcomtee application loader rejects every operation, so the
 * qcomtee backend cannot reach the trusted application here; the legacy
 * command set does, and its enroll and verify wire shapes are the ones the
 * token work proved.
 *
 * No shared-secret agreement runs ahead of these commands on this build:
 * the legacy enroll and verify answers carry the credential and the signed
 * token directly. */
#define _GNU_SOURCE
#include "gatekeeper.h"
#include <errno.h>
#include <fcntl.h>
#include <linux/qsee_app.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define QSEE_NAME "keymaster64"

struct gatekeeper_backend {
	int fd;
	uint32_t app_id;
};

static uint32_t put_word(uint8_t *p, uint32_t v)
{ for (unsigned i = 0; i < 4; i++) p[i] = v >> (8 * i); return 4; }
static uint32_t put_qword(uint8_t *p, uint64_t v)
{ for (unsigned i = 0; i < 8; i++) p[i] = v >> (8 * i); return 8; }
static uint64_t get_qword(const uint8_t *p)
{ uint64_t v = 0; for (unsigned i = 0; i < 8; i++) v |= (uint64_t)p[i] << (8 * i); return v; }

/* One command: write {app id + request}, read the zeroed reply. The legacy
 * replies carry {s32 status, u32 offset, u32 length} and the payload at
 * offset; a missing payload keeps *payload_size at zero. */
static int32_t km_command(const struct gatekeeper_backend *b,
			  const uint8_t *request, size_t size,
			  uint8_t *reply, size_t reply_cap,
			  size_t *payload_size)
{
	uint8_t buf[4 + GATEKEEPER_REQUEST_MAX];
	if (size > GATEKEEPER_REQUEST_MAX)
		return -EMSGSIZE;
	memcpy(buf, &b->app_id, 4);
	memcpy(buf + 4, request, size);
	if (write(b->fd, buf, 4 + size) < 0)
		return -errno;
	memset(reply, 0, reply_cap);
	if (read(b->fd, reply, reply_cap) < 0)
		return -errno;
	int32_t status;
	memcpy(&status, reply, 4);
	if (!status && payload_size) {
		uint32_t off, len;
		memcpy(&off, reply + 4, 4);
		memcpy(&len, reply + 8, 4);
		if (off > reply_cap || len > reply_cap - off)
			return -EBADMSG;
		*payload_size = len;
		if (len)
			memmove(reply, reply + off, len);
	}
	return status;
}

int gatekeeper_backend_open(struct gatekeeper_backend **backend)
{
	*backend = NULL;
	struct gatekeeper_backend *b = calloc(1, sizeof(*b));
	if (!b)
		return -ENOMEM;
	b->fd = open("/dev/qsee_app", O_RDWR | O_CLOEXEC);
	if (b->fd < 0) {
		int ret = -errno;
		free(b);
		return ret;
	}
	struct qsee_app_id id = {0};
	strcpy(id.name, QSEE_NAME);
	if (ioctl(b->fd, QSEE_APP_GET_ID, &id) || !id.id) {
		close(b->fd);
		free(b);
		return -ENODEV;
	}
	b->app_id = id.id;
	*backend = b;
	return 0;
}

void gatekeeper_backend_close(struct gatekeeper_backend *backend)
{
	if (!backend)
		return;
	if (backend->fd >= 0)
		close(backend->fd);
	free(backend);
}

int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
    const struct gatekeeper_credential *current,
    const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result)
{
	if (!backend || !result) return -EINVAL;
	*result = (struct gatekeeper_result){.stage = "input"};
	if (!output || output == current) return -EINVAL;
	if (desired_size > GATEKEEPER_PASSWORD_MAX ||
	    (current && (!password || password_size > GATEKEEPER_PASSWORD_MAX)))
		return -EINVAL;

	/* {cmd, uid, handle off/len, current password off/len,
	 *  desired password off/len} + the three buffers. A first enrollment
	 * carries no handle and no current password. */
	uint8_t request[32 + 2 * GATEKEEPER_HANDLE_MAX + GATEKEEPER_PASSWORD_MAX];
	uint32_t hdl_off = 32, hdl_len = current ? current->handle_size : 0;
	uint32_t pw_len = current ? password_size : 0;
	uint32_t pw_off = hdl_off + hdl_len;
	uint32_t new_off = pw_off + pw_len;
	uint8_t *p = request;
	p += put_word(p, 0x1001);
	p += put_word(p, uid);
	p += put_word(p, hdl_len ? hdl_off : 0);
	p += put_word(p, hdl_len ? hdl_len : 0);
	p += put_word(p, pw_len ? pw_off : 0);
	p += put_word(p, pw_len ? pw_len : 0);
	p += put_word(p, new_off);
	p += put_word(p, desired_size);
	if (hdl_len)
		memcpy(request + hdl_off, current->handle, hdl_len);
	if (pw_len)
		memcpy(request + pw_off, password, password_size);
	memcpy(request + new_off, desired, desired_size);
	size_t size = new_off + desired_size;

	uint8_t *reply = calloc(1, QSEE_APP_BUF_SIZE);
	if (!reply)
		return -ENOMEM;
	size_t handle_size = 0;
	result->stage = "exchange";
	/* The channel's read only accepts its full buffer size. */
	int32_t status = km_command(backend, request, size, reply,
				    QSEE_APP_BUF_SIZE, &handle_size);
	result->exchange_status = status;
	if (!status && (handle_size < 9 || handle_size > GATEKEEPER_HANDLE_MAX)) {
		status = -EBADMSG;
		result->stage = "handle size";
	}
	if (!status) {
		output->uid = uid;
		/* The trusted application generates the credential's secure user
		 * id; the handle carries it right after the version byte and every
		 * signed token repeats it. Denial's client requires the reply's sid
		 * to equal the token's user id, so report the application's id,
		 * not the Gatekeeper uid. */
		output->secure_user_id = get_qword(reply + 1);
		output->handle_size = handle_size;
		memcpy(output->handle, reply, handle_size);
		result->stage = "enrolled";
	} else {
		result->stage = status == -1 ? "rejected" : "service";
		result->service_status = status;
	}
	gatekeeper_clear(reply, KEYMASTER_REPLY_CAPACITY);
	free(reply);
	return status > 0 ? -EREMOTEIO : status;
}

int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result)
{
	if (!backend || !result) return -EINVAL;
	*result = (struct gatekeeper_result){.stage = "input"};
	if (!credential || !credential->handle_size ||
	    credential->handle_size > GATEKEEPER_HANDLE_MAX ||
	    !password || password_size > GATEKEEPER_PASSWORD_MAX)
		return -EINVAL;

	uint8_t request[32 + GATEKEEPER_HANDLE_MAX + GATEKEEPER_PASSWORD_MAX];
	uint32_t hdl_off = 32, hdl_len = credential->handle_size;
	uint32_t pw_off = hdl_off + hdl_len;
	uint8_t *p = request;
	p += put_word(p, 0x1002);
	p += put_word(p, credential->uid);
	p += put_qword(p, challenge);
	p += put_word(p, hdl_off);
	p += put_word(p, hdl_len);
	p += put_word(p, pw_off);
	p += put_word(p, password_size);
	memcpy(request + hdl_off, credential->handle, hdl_len);
	memcpy(request + pw_off, password, password_size);
	size_t size = pw_off + password_size;

	uint8_t *reply = calloc(1, QSEE_APP_BUF_SIZE);
	if (!reply)
		return -ENOMEM;
	size_t token_size = 0;
	result->stage = "exchange";
	int32_t status = km_command(backend, request, size, reply,
				    QSEE_APP_BUF_SIZE, &token_size);
	result->exchange_status = status;
	if (!status && token_size != GATEKEEPER_HAT_SIZE) {
		status = -EBADMSG;
		result->stage = "token size";
	}
	if (!status && get_qword(reply + 9) != credential->secure_user_id) {
		/* The token belongs to another credential: never hand it out as
		 * this one's proof. */
		status = -EBADMSG;
		result->stage = "token user";
	}
	if (!status) {
		memcpy(token, reply, GATEKEEPER_HAT_SIZE);
		result->stage = "verified";
	} else {
		result->stage = status == -1 ? "rejected" : "service";
		result->service_status = status;
	}
	gatekeeper_clear(reply, KEYMASTER_REPLY_CAPACITY);
	free(reply);
	return status == -2 ? -EAGAIN : status > 0 ? -EREMOTEIO : status;
}
