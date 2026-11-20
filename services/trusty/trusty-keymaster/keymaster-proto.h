/* SPDX-License-Identifier: Apache-2.0 */
/* The few Trusty Keymaster messages trusty-keymaster sends, after AOSP's
 * system/core/trusty/keymaster/ipc/keymaster_ipc.h and system/keymaster's
 * android_keymaster_messages: a 32-bit little-endian command (the message
 * number shifted left by two; replies set bit 0, the last chunk bit 1), then
 * the message's fields, little-endian, a blob as its 32-bit length and its
 * bytes. Every reply starts with the keymaster error. */
#ifndef TRUSTY_KEYMASTER_PROTO_H
#define TRUSTY_KEYMASTER_PROTO_H

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define KM_RESP_BIT	1u
#define KM_STOP_BIT	2u

#define KM_CONFIGURE			(18u << 2)
#define KM_GET_HMAC_SHARING_PARAMETERS	(19u << 2)
#define KM_COMPUTE_SHARED_HMAC		(20u << 2)
#define KM_GET_VERSION_2		(28u << 2)
#define KM_CONFIGURE_VENDOR_PATCHLEVEL	(33u << 2)

/* Trusty's IPC message limit, and room for a reply in several chunks. */
#define KM_MAX_MESSAGE	4096u
#define KM_MAX_REPLY	(4 * KM_MAX_MESSAGE)

/* The highest message version this sends: GetVersion2's own. */
#define KM_MESSAGE_VERSION	4u

#define KM_HMAC_SEED_MAX	64u
#define KM_HMAC_NONCE_SIZE	32u

struct km_version {
	uint32_t max_message_version, km_version, km_date;
};

struct km_hmac_params {
	uint32_t seed_size;
	uint8_t seed[KM_HMAC_SEED_MAX];
	uint8_t nonce[KM_HMAC_NONCE_SIZE];
};

static inline uint32_t km_get32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 |
	       (uint32_t)p[3] << 24;
}

static inline void km_put32(uint8_t *p, uint32_t v)
{
	for (unsigned int i = 0; i < 4; i++)
		p[i] = v >> (8 * i);
}

/* The error every reply starts with. */
static inline int km_reply_error(const uint8_t *r, size_t n, int32_t *error)
{
	if (n < 4)
		return -EPROTO;
	*error = (int32_t)km_get32(r);
	return 0;
}

static inline size_t km_get_version2_request(uint8_t *b)
{
	km_put32(b, KM_MESSAGE_VERSION);
	return 4;
}

/* error, max_message_version, km_version, km_date. */
static inline int km_get_version2_reply(const uint8_t *r, size_t n,
					struct km_version *v)
{
	if (n < 16)
		return -EPROTO;
	v->max_message_version = km_get32(r + 4);
	v->km_version = km_get32(r + 8);
	v->km_date = km_get32(r + 12);
	return 0;
}

static inline size_t km_configure_request(uint8_t *b, uint32_t os_version,
					  uint32_t os_patchlevel)
{
	km_put32(b, os_version);
	km_put32(b + 4, os_patchlevel);
	return 8;
}

static inline size_t km_vendor_patchlevel_request(uint8_t *b, uint32_t level)
{
	km_put32(b, level);
	return 4;
}

/* error, seed blob, 32-byte nonce; later versions may append fields. */
static inline int km_hmac_params_reply(const uint8_t *r, size_t n,
				       struct km_hmac_params *p)
{
	uint32_t seed;

	if (n < 8)
		return -EPROTO;
	seed = km_get32(r + 4);
	if (seed > KM_HMAC_SEED_MAX || n < 8 + (size_t)seed + KM_HMAC_NONCE_SIZE)
		return -EPROTO;
	p->seed_size = seed;
	memcpy(p->seed, r + 8, seed);
	memcpy(p->nonce, r + 8 + seed, KM_HMAC_NONCE_SIZE);
	return 0;
}

/* One participant: count, then its seed blob and nonce. 0 if it does not fit. */
static inline size_t km_compute_shared_hmac_request(uint8_t *b, size_t cap,
						    const struct km_hmac_params *p)
{
	size_t n = 8 + (size_t)p->seed_size + KM_HMAC_NONCE_SIZE;

	if (n > cap)
		return 0;
	km_put32(b, 1);
	km_put32(b + 4, p->seed_size);
	memcpy(b + 8, p->seed, p->seed_size);
	memcpy(b + 8 + p->seed_size, p->nonce, KM_HMAC_NONCE_SIZE);
	return n;
}

/* error, sharing check blob. */
static inline int km_shared_hmac_reply(const uint8_t *r, size_t n)
{
	uint32_t check;

	if (n < 8)
		return -EPROTO;
	check = km_get32(r + 4);
	return check && n >= 8 + (size_t)check ? 0 : -EPROTO;
}

#endif
