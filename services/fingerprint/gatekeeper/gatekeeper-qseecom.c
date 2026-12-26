/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm QSEECOM keymaster64 over /dev/qseecom_app. API 4.0 uses
 * offset/length pairs. API 4.1 uses GatekeeperSerialize CBOR maps. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "gatekeeper-backend.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/qcom_qseecom.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define QSEECOM_GK_DEVICE	"/dev/qseecom_app"
#define QSEECOM_GK_APP_NAME	"keymaster64"
#define QSEECOM_GET_VERSION	0x200u
#define QSEECOM_GK_ENROLL_V40	0x1001u
#define QSEECOM_GK_VERIFY_V40	0x1002u
#define QSEECOM_GK_ENROLL	0x21001u
#define QSEECOM_GK_VERIFY	0x21002u
#define QSEECOM_GK_MAX		16384u
#define QSEECOM_GK_REPLY_CAP	4096u
#define QSEECOM_HANDLE_SIZE	58u

/* Keymaster Gatekeeper status codes returned in the 4-byte response header. */
#define QSEECOM_KM_VERIFICATION_FAILED	(-30)
#define QSEECOM_KM_INVALID_ARGUMENT	(-38)

/* CBOR map keys used by keymaster64's GatekeeperSerialize codec. */
enum {
	GK_KEY_UID		= 0x03,
	GK_KEY_CHALLENGE	= 0x04,
	GK_KEY_CURRENT_HANDLE	= 0x05,
	GK_KEY_ENROLLED_HANDLE	= 0x06,
	GK_KEY_CURRENT_PASSWORD	= 0x07,
	GK_KEY_DESIRED_PASSWORD	= 0x08,
	GK_KEY_PROVIDED_PASSWORD = 0x09,
	GK_KEY_HAT_VERSION	= 0x0b,
	GK_KEY_HAT_USER_ID	= 0x0c,
	GK_KEY_HAT_AUTH_ID	= 0x0d,
	GK_KEY_HAT_AUTH_TYPE	= 0x0e,
	GK_KEY_HAT_TIMESTAMP	= 0x0f,
	GK_KEY_HAT_HMAC		= 0x10,
};

struct gatekeeper_backend {
	int fd;
	uint32_t app_id;
	bool api40;
	int (*exchange)(struct gatekeeper_backend *b,
			const uint8_t *request, size_t request_size,
			uint8_t *reply, size_t *reply_size);
};

struct cbor_enc {
	uint8_t *data;
	size_t cap;
	size_t size;
	int error;
};

struct cbor_dec {
	const uint8_t *next;
	const uint8_t *end;
};

static uint32_t le32_get(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static uint64_t le64_get(const uint8_t *p)
{
	return (uint64_t)le32_get(p) | ((uint64_t)le32_get(p + 4) << 32);
}

static void le32_put(uint8_t *p, uint32_t v)
{
	for (unsigned i = 0; i < 4; i++)
		p[i] = (uint8_t)(v >> (8 * i));
}

static void le64_put(uint8_t *p, uint64_t v)
{
	for (unsigned i = 0; i < 8; i++)
		p[i] = (uint8_t)(v >> (8 * i));
}

static void enc_put(struct cbor_enc *e, const void *src, size_t n)
{
	if (e->error)
		return;
	if (n > e->cap - e->size) {
		e->error = -EMSGSIZE;
		return;
	}
	if (n)
		memcpy(e->data + e->size, src, n);
	e->size += n;
}

static void enc_head(struct cbor_enc *e, unsigned major, uint64_t value)
{
	uint8_t b[9];
	size_t n = 1;

	if (value < 24) {
		b[0] = (uint8_t)((major << 5) | value);
	} else {
		unsigned bytes = value <= UINT8_MAX ? 1 :
				 value <= UINT16_MAX ? 2 :
				 value <= UINT32_MAX ? 4 : 8;
		b[0] = (uint8_t)((major << 5) |
				 (bytes == 1 ? 24 : bytes == 2 ? 25 : bytes == 4 ? 26 : 27));
		for (unsigned i = 0; i < bytes; i++)
			b[n++] = (uint8_t)(value >> ((bytes - i - 1) * 8));
	}
	enc_put(e, b, n);
}

static void enc_uint(struct cbor_enc *e, uint64_t key, uint64_t value)
{
	enc_head(e, 0, key);
	enc_head(e, 0, value);
}

static void enc_bytes(struct cbor_enc *e, uint64_t key, const uint8_t *data, size_t size)
{
	enc_head(e, 0, key);
	enc_head(e, 2, size);
	enc_put(e, data, size);
}

static int dec_head(struct cbor_dec *d, unsigned *major, uint64_t *value)
{
	if (d->next == d->end)
		return -EPROTO;
	unsigned first = *d->next++;
	unsigned ai = first & 31;
	*major = first >> 5;
	*value = ai;
	if (ai < 24)
		return 0;
	unsigned n = ai == 24 ? 1 : ai == 25 ? 2 : ai == 26 ? 4 : ai == 27 ? 8 : 0;
	if (!n || (size_t)(d->end - d->next) < n)
		return -EPROTO;
	uint64_t v = 0;
	for (unsigned i = 0; i < n; i++)
		v = (v << 8) | *d->next++;
	*value = v;
	return 0;
}

static int dec_uint(struct cbor_dec *d, uint64_t *value)
{
	unsigned major;
	return dec_head(d, &major, value) || major != 0 ? -EPROTO : 0;
}

static void dec_stage(struct gatekeeper_result *result, const char *stage,
		      const uint8_t *start, const struct cbor_dec *d)
{
	result->stage = stage;
	result->parse_offset = (size_t)(d->next - start);
	result->parse_major = d->next < d->end ? (unsigned)(*d->next >> 5) : 8u;
}

static int qseecom_exchange(struct gatekeeper_backend *b,
			    const uint8_t *request, size_t request_size,
			    uint8_t *reply, size_t *reply_size)
{
	if (!b || b->fd < 0 || !b->app_id || !request || !request_size ||
	    request_size > QCOM_QSEECOM_MAX_SEND_BUF || !reply || !reply_size ||
	    *reply_size < 8 || *reply_size > QCOM_QSEECOM_MAX_SEND_BUF)
		return -EINVAL;

	struct qcom_qseecom_send s = {
		.app_id = b->app_id,
		.req_len = (uint32_t)request_size,
		.rsp_len = (uint32_t)*reply_size,
		.req_ptr = (uintptr_t)request,
		.rsp_ptr = (uintptr_t)reply,
	};
	if (ioctl(b->fd, QCOM_QSEECOM_IOC_SEND, &s) < 0)
		return -errno;
	return 0;
}

int gatekeeper_backend_open(struct gatekeeper_backend **backend)
{
	if (!backend)
		return -EINVAL;
	*backend = NULL;

	int fd = open(QSEECOM_GK_DEVICE, O_RDWR | O_CLOEXEC);
	if (fd < 0)
		return -errno;

	struct qcom_qseecom_lookup lk = { 0 };
	memcpy(lk.name, QSEECOM_GK_APP_NAME, sizeof(QSEECOM_GK_APP_NAME));
	if (ioctl(fd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0) {
		int err = -errno;
		close(fd);
		return err;
	}
	if (!lk.app_id) {
		close(fd);
		return -ENOENT;
	}

	struct gatekeeper_backend *b = calloc(1, sizeof(*b));
	if (!b) {
		close(fd);
		return -ENOMEM;
	}
	b->fd = fd;
	b->app_id = lk.app_id;
	b->exchange = qseecom_exchange;
	/* Select the wire format before any credential operation. An error
	 * from a PIN request must never trigger a second attempt. */
	uint8_t request[4], version[64] = { 0 };
	size_t size = sizeof(version);
	le32_put(request, QSEECOM_GET_VERSION);
	int ret = b->exchange(b, request, sizeof(request), version, &size);
	if (ret || size < 20 || le32_get(version)) {
		gatekeeper_backend_close(b);
		return ret ? ret : -EPROTO;
	}
	b->api40 = le32_get(version + 4) == 4 && le32_get(version + 8) == 0;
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

static bool credential_valid(const struct gatekeeper_credential *c)
{
	return c && c->uid == GATEKEEPER_NATIVE_UID && c->secure_user_id != 0 &&
	       c->handle_size == QSEECOM_HANDLE_SIZE;
}

static bool password_valid(const uint8_t *p, size_t size)
{
	return p && size > 0 && size <= GATEKEEPER_PASSWORD_MAX;
}

static int map_service_status(int32_t status, bool auth_check, struct gatekeeper_result *result)
{
	if (status == 0) {
		result->service_status = 0;
		return 0;
	}
	if (status > 0) {
		result->service_status = -2;
		result->retry_ms = (uint32_t)status;
		return -EAGAIN;
	}
	/* keymaster64 returns -30 on handle/signature mismatch and -38 when
	 * HWKM key unwrap fails on a wrong password during verify or change. */
	if (status == QSEECOM_KM_VERIFICATION_FAILED ||
	    (auth_check && status == QSEECOM_KM_INVALID_ARGUMENT)) {
		result->service_status = -1;
		return -EACCES;
	}
	result->service_status = status;
	if (status == QSEECOM_KM_INVALID_ARGUMENT)
		return -EINVAL;
	return -EREMOTEIO;
}

/* In API 4.0, offsets are relative to the start of the request or reply.
 * The request has a 32-byte header and no padding between its fields. */
static void api40_field(uint8_t *buf, size_t *used, size_t at,
			const uint8_t *data, size_t size)
{
	le32_put(buf + at, *used);
	le32_put(buf + at + 4, size);
	memcpy(buf + *used, data, size);
	*used += size;
}

static int api40_exchange(struct gatekeeper_backend *backend, uint8_t *request,
			  size_t size, uint8_t *reply, bool auth_check,
			  uint8_t *data, size_t expected, struct gatekeeper_result *result)
{
	size_t len = QSEECOM_GK_REPLY_CAP;
	int ret = backend->exchange(backend, request, size, reply, &len);

	result->exchange_status = ret;
	result->reply_size = len;
	if (ret)
		return ret > 0 ? -EIO : ret;
	result->stage = "API 4.0 response";
	if (len < 4 || len > QSEECOM_GK_REPLY_CAP)
		return -EPROTO;
	ret = map_service_status((int32_t)le32_get(reply), auth_check, result);
	if (ret)
		return ret;
	if (len < 12)
		return -EPROTO;
	uint32_t offset = le32_get(reply + 4);
	if (offset < 12 || offset > len || le32_get(reply + 8) != expected ||
	    expected > len - offset)
		return -EPROTO;
	memcpy(data, reply + offset, expected);
	return 0;
}

static int send_and_check_header(struct gatekeeper_backend *backend,
				 const struct cbor_enc *enc, bool auth_check,
				 uint8_t *reply, size_t *cbor_len_out,
				 struct gatekeeper_result *result)
{
	if (enc->error)
		return enc->error;
	size_t rsize = QSEECOM_GK_REPLY_CAP;
	int ret = backend->exchange(backend, enc->data, enc->size, reply, &rsize);
	result->exchange_status = ret;
	result->reply_size = rsize;
	if (ret)
		return ret > 0 ? -EIO : ret;

	result->stage = "response header";
	if (rsize < 8)
		return -EPROTO;

	int32_t status = (int32_t)le32_get(reply);
	uint32_t cbor_len = le32_get(reply + 4);
	ret = map_service_status(status, auth_check, result);
	if (ret)
		return ret;

	if (!cbor_len || cbor_len > rsize - 8) {
		result->stage = "invalid response length";
		return -EPROTO;
	}
	*cbor_len_out = cbor_len;
	return 0;
}

int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
			      const struct gatekeeper_credential *current,
			      const uint8_t *password, size_t password_size,
			      const uint8_t *desired, size_t desired_size,
			      struct gatekeeper_credential *output,
			      struct gatekeeper_result *result)
{
	if (output && output != current)
		gatekeeper_clear(output, sizeof(*output));
	if (!result)
		return -EINVAL;
	*result = (struct gatekeeper_result){ .stage = "input" };
	if (!output || output == current)
		return -EINVAL;
	if (!backend || !backend->exchange || uid != GATEKEEPER_NATIVE_UID ||
	    !password_valid(desired, desired_size) ||
	    (current ? (!credential_valid(current) || !password_valid(password, password_size)) :
		       password_size != 0))
		return -EINVAL;

	uint8_t *request = calloc(1, QSEECOM_GK_MAX);
	uint8_t *reply = calloc(1, QSEECOM_GK_REPLY_CAP);
	if (!request || !reply) {
		free(request);
		free(reply);
		return -ENOMEM;
	}

	uint8_t handle[QSEECOM_HANDLE_SIZE] = { 0 };
	int ret;
	if (backend->api40) {
		size_t used = 32;
		le32_put(request, QSEECOM_GK_ENROLL_V40);
		le32_put(request + 4, uid);
		if (current) {
			api40_field(request, &used, 8, current->handle, current->handle_size);
			api40_field(request, &used, 16, password, password_size);
		}
		api40_field(request, &used, 24, desired, desired_size);
		ret = api40_exchange(backend, request, used, reply, current != NULL,
				     handle, sizeof(handle), result);
	} else {
		uint8_t cmd_bytes[4];
		le32_put(cmd_bytes, QSEECOM_GK_ENROLL);
		struct cbor_enc enc = { .data = request, .cap = QSEECOM_GK_MAX };
		enc_put(&enc, cmd_bytes, sizeof(cmd_bytes));
		enc_head(&enc, 5, current ? 4 : 2);
		enc_uint(&enc, GK_KEY_UID, uid);
		if (current) {
			enc_bytes(&enc, GK_KEY_CURRENT_HANDLE, current->handle, current->handle_size);
			enc_bytes(&enc, GK_KEY_CURRENT_PASSWORD, password, password_size);
		}
		enc_bytes(&enc, GK_KEY_DESIRED_PASSWORD, desired, desired_size);

		size_t cbor_len = 0;
		ret = send_and_check_header(backend, &enc, current != NULL, reply, &cbor_len, result);
		if (!ret) {
			struct cbor_dec d = { .next = reply + 8, .end = reply + 8 + cbor_len };
			unsigned major;
			uint64_t fields = 0;
			bool got_handle = false;

			dec_stage(result, "enroll map", reply, &d);
			if (dec_head(&d, &major, &fields) || major != 5 || fields != 1) {
				ret = -EPROTO;
			} else {
				uint64_t key = 0, val_len = 0;
				unsigned val_major = 0;

				dec_stage(result, "enroll key", reply, &d);
				if (dec_uint(&d, &key) || key != GK_KEY_ENROLLED_HANDLE) {
					ret = -EPROTO;
				} else {
					dec_stage(result, "enroll handle", reply, &d);
					if (dec_head(&d, &val_major, &val_len) || val_major != 2 ||
					    val_len != QSEECOM_HANDLE_SIZE ||
					    (size_t)(d.end - d.next) < val_len) {
						ret = -EPROTO;
					} else {
						memcpy(handle, d.next, QSEECOM_HANDLE_SIZE);
						d.next += QSEECOM_HANDLE_SIZE;
						got_handle = true;
					}
				}
			}
			if (!ret) {
				dec_stage(result, "enroll end", reply, &d);
				if (!got_handle || d.next != d.end)
					ret = -EPROTO;
			}
		}
	}
	if (!ret) {
		result->stage = "credential binding";
		uint64_t sid = le64_get(handle + 1);
		if (handle[0] != 0 || handle[57] != 1 || !sid ||
		    (current && sid != current->secure_user_id)) {
			ret = -EPROTO;
		} else {
			output->uid = uid;
			output->secure_user_id = sid;
			output->handle_size = QSEECOM_HANDLE_SIZE;
			memcpy(output->handle, handle, QSEECOM_HANDLE_SIZE);
		}
	}
	gatekeeper_clear(handle, sizeof(handle));

	gatekeeper_clear(request, QSEECOM_GK_MAX);
	gatekeeper_clear(reply, QSEECOM_GK_REPLY_CAP);
	free(request);
	free(reply);
	return ret;
}

int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
			      const struct gatekeeper_credential *credential,
			      uint64_t challenge,
			      const uint8_t *password, size_t password_size,
			      uint8_t token[GATEKEEPER_HAT_SIZE],
			      struct gatekeeper_result *result)
{
	if (token)
		gatekeeper_clear(token, GATEKEEPER_HAT_SIZE);
	if (!result || !token)
		return -EINVAL;
	*result = (struct gatekeeper_result){ .stage = "input" };
	if (!backend || !backend->exchange || !credential_valid(credential) ||
	    !password_valid(password, password_size))
		return -EINVAL;

	uint8_t *request = calloc(1, QSEECOM_GK_MAX);
	uint8_t *reply = calloc(1, QSEECOM_GK_REPLY_CAP);
	if (!request || !reply) {
		free(request);
		free(reply);
		return -ENOMEM;
	}

	uint8_t hat[GATEKEEPER_HAT_SIZE] = { 0 };
	int ret;
	if (backend->api40) {
		size_t used = 32;
		le32_put(request, QSEECOM_GK_VERIFY_V40);
		le32_put(request + 4, credential->uid);
		le64_put(request + 8, challenge);
		api40_field(request, &used, 16, credential->handle, credential->handle_size);
		api40_field(request, &used, 24, password, password_size);
		ret = api40_exchange(backend, request, used, reply, true,
				     hat, sizeof(hat), result);
	} else {
		uint8_t cmd_bytes[4];
		le32_put(cmd_bytes, QSEECOM_GK_VERIFY);
		struct cbor_enc enc = { .data = request, .cap = QSEECOM_GK_MAX };
		enc_put(&enc, cmd_bytes, sizeof(cmd_bytes));
		enc_head(&enc, 5, 4);
		enc_uint(&enc, GK_KEY_UID, credential->uid);
		enc_uint(&enc, GK_KEY_CHALLENGE, challenge);
		enc_bytes(&enc, GK_KEY_ENROLLED_HANDLE, credential->handle, credential->handle_size);
		enc_bytes(&enc, GK_KEY_PROVIDED_PASSWORD, password, password_size);

		size_t cbor_len = 0;
		ret = send_and_check_header(backend, &enc, true, reply, &cbor_len, result);
		if (!ret) {
			struct cbor_dec d = { .next = reply + 8, .end = reply + 8 + cbor_len };
			unsigned major;
			uint64_t fields = 0;
			unsigned seen = 0;

			dec_stage(result, "verify map", reply, &d);
			if (dec_head(&d, &major, &fields) || major != 5 || fields != 7) {
				ret = -EPROTO;
			} else {
				for (unsigned i = 0; i < 7 && !ret; i++) {
					uint64_t key = 0, val = 0;
					unsigned vmaj = 0;

					dec_stage(result, "verify key", reply, &d);
					if (dec_uint(&d, &key)) {
						ret = -EPROTO;
						break;
					}
					unsigned bit;
					switch (key) {
					case GK_KEY_HAT_VERSION:   bit = 0; break;
					case GK_KEY_CHALLENGE:     bit = 1; break;
					case GK_KEY_HAT_USER_ID:   bit = 2; break;
					case GK_KEY_HAT_AUTH_ID:   bit = 3; break;
					case GK_KEY_HAT_AUTH_TYPE: bit = 4; break;
					case GK_KEY_HAT_TIMESTAMP: bit = 5; break;
					case GK_KEY_HAT_HMAC:      bit = 6; break;
					default:
						ret = -EPROTO;
						continue;
					}
					if (seen & (1u << bit)) {
						ret = -EPROTO;
						break;
					}
					seen |= 1u << bit;

					dec_stage(result, "verify field", reply, &d);
					if (key == GK_KEY_HAT_HMAC) {
						if (dec_head(&d, &vmaj, &val) || vmaj != 2 ||
						    val != 32 || (size_t)(d.end - d.next) < 32) {
							ret = -EPROTO;
							break;
						}
						memcpy(hat + 37, d.next, 32);
						d.next += 32;
					} else {
						if (dec_uint(&d, &val)) {
							ret = -EPROTO;
							break;
						}
						if (key == GK_KEY_HAT_VERSION) {
							if (val > UINT8_MAX) {
								ret = -EPROTO;
								break;
							}
							hat[0] = (uint8_t)val;
						} else if (key == GK_KEY_CHALLENGE) {
							le64_put(hat + 1, val);
						} else if (key == GK_KEY_HAT_USER_ID) {
							le64_put(hat + 9, val);
						} else if (key == GK_KEY_HAT_AUTH_ID) {
							le64_put(hat + 17, val);
						} else if (key == GK_KEY_HAT_AUTH_TYPE) {
							if (val > UINT32_MAX) {
								ret = -EPROTO;
								break;
							}
							/* keymaster64 already encodes network-order bytes
							 * into the CBOR integer's little-endian layout. */
							le32_put(hat + 25, (uint32_t)val);
						} else if (key == GK_KEY_HAT_TIMESTAMP) {
							le64_put(hat + 29, val);
						}
					}
				}
			}

			if (!ret) {
				dec_stage(result, "verify end", reply, &d);
				if (d.next != d.end || seen != 0x7fu)
					ret = -EPROTO;
			}
		}
	}
	if (!ret) {
		result->stage = "token binding";
		unsigned mac_nonzero = 0;
		for (unsigned i = 37; i < GATEKEEPER_HAT_SIZE; i++)
			mac_nonzero |= hat[i];
		if (hat[0] != 0 ||
		    le64_get(hat + 1) != challenge ||
		    le64_get(hat + 9) != credential->secure_user_id ||
		    memcmp(hat + 25, "\0\0\0\1", 4) != 0 ||
		    !mac_nonzero) {
			ret = -EPROTO;
		} else {
			memcpy(token, hat, GATEKEEPER_HAT_SIZE);
		}
	}
	gatekeeper_clear(hat, sizeof(hat));

	gatekeeper_clear(request, QSEECOM_GK_MAX);
	gatekeeper_clear(reply, QSEECOM_GK_REPLY_CAP);
	free(request);
	free(reply);
	return ret;
}
