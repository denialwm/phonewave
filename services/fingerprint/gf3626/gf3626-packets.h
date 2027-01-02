/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Wire packet layout for the Goodix GF3626 (Milan) capacitive fingerprint TA
 * on Microtrust Beanpod iSEE TEE (7778c03fc30c4dd0a319ea29643d4d4b.ta). */
#ifndef GF3626_PACKETS_H
#define GF3626_PACKETS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

/* CA invoke header (32 bytes) prepended before the TA payload in MEMREF_INOUT.
 * On return, offset 0 holds the u32 GF status code (0 = GF_SUCCESS). */
#define GF_CA_HDR_SIZE			0x20u
#define GF_TA_HDR_SIZE			0x60u
#define GF_TARGET_HAL			1u

/* Goodix Milan TA command IDs */
#define GF_CMD_DETECT_SENSOR		0x3e8u
#define GF_CMD_INIT			0x3e9u
#define GF_CMD_EXIT			0x3eau
#define GF_CMD_INIT_FINISHED		0x3edu
#define GF_CMD_PRE_ENROLL		0x3eeu
#define GF_CMD_ENROLL			0x3efu
#define GF_CMD_POST_ENROLL		0x3f0u
#define GF_CMD_CANCEL			0x3f1u
#define GF_CMD_AUTHENTICATE		0x3f2u
#define GF_CMD_GET_AUTH_ID		0x3f3u
#define GF_CMD_SAVE			0x3f4u
#define GF_CMD_REMOVE			0x3f5u
#define GF_CMD_SET_ACTIVE_GROUP		0x3f6u
#define GF_CMD_ENUMERATE		0x3f7u
#define GF_CMD_IRQ			0x3f8u
#define GF_CMD_SCREEN_ON		0x3f9u
#define GF_CMD_SCREEN_OFF		0x3fau
#define GF_CMD_RESET_LOCKOUT		0x442u
#define GF_CMD_ARM_KEY_MODE		0x44du
#define GF_CMD_1104			0x450u
#define GF_CMD_POST_INIT		0x455u
#define GF_CMD_INIT_MODEL_SUB		0x457u
#define GF_CMD_INIT_MODEL		0x459u

/* Payload sizes (excluding the 32-byte CA header) */
#define GF_LEN_DETECT_SENSOR		0x238u
#define GF_LEN_INIT			0x158u
#define GF_LEN_EXIT			0x60u
#define GF_LEN_INIT_FINISHED		0x64u
#define GF_LEN_PRE_ENROLL		0x68u
#define GF_LEN_ENROLL			0xb0u
#define GF_LEN_POST_ENROLL		0x60u
#define GF_LEN_CANCEL			0x64u
#define GF_LEN_AUTHENTICATE		0x78u
#define GF_LEN_GET_AUTH_ID		0x68u
#define GF_LEN_SAVE			0x6cu
#define GF_LEN_REMOVE			0xc0u
#define GF_LEN_SET_ACTIVE_GROUP		0x64u
#define GF_LEN_ENUMERATE		0xb4u
#define GF_LEN_IRQ			0xd020u
#define GF_LEN_RESET_LOCKOUT		0xa8u
#define GF_LEN_POST_INIT		0xb4u
#define GF_LEN_MODEL_BUF		0x2490fcu
#define GF_LEN_MODEL_CHUNK_DATA		0x7cf9cu
#define GF_LEN_MODEL_CHUNK_PKT		0x7d008u
#define GF_MODEL_NUM_CHUNKS		5u

/* Offsets within GF_CMD_DETECT_SENSOR payload */
#define GF_DETECT_CFG_OFF		0x60u
#define GF_CFG_CHIP_TYPE_OFF		0u
#define GF_CFG_MISTOUCH_OFF		388u
#define GF_CFG_MT_FLAG_OFF		428u
#define GF_CFG_ASP_ENABLE_OFF		429u
#define GF_CFG_ASP_TYPE_B_OFF		457u
#define GF_CHIP_GF3626			0x2eu

/* Offsets within GF_CMD_ENUMERATE payload */
#define GF_ENUM_SIZE_OFF		0x60u
#define GF_ENUM_GIDS_OFF		0x64u
#define GF_ENUM_FIDS_OFF		0x8cu
#define GF_MAX_TEMPLATES		10u

/* Offsets within GF_CMD_ENROLL payload */
#define GF_ENROLL_GID_OFF		0x60u
#define GF_ENROLL_HAT_OFF		0x6au
#define GF_HAT_SIZE			69u

/* Offsets within GF_CMD_AUTHENTICATE payload */
#define GF_AUTH_GID_OFF			0x60u
#define GF_AUTH_OP_ID_OFF		0x68u
#define GF_AUTH_FILTER_OFF		0x70u

/* Offsets within GF_CMD_IRQ payload */
#define GF_IRQ_TYPE_OFF			0x60u
#define GF_IRQ_OP_OFF			0x64u
#define GF_IRQ_GID_OFF			0x74u
#define GF_IRQ_FID_OFF			0x78u
#define GF_IRQ_SAMPLES_REM_OFF		0x7cu
#define GF_IRQ_UPDATE_FLAG_OFF		0x84u
#define GF_IRQ_RW_SPI_FLAG_OFF		0x88u
#define GF_IRQ_STEP_OFF			0x8cu
#define GF_IRQ_BUF_LIMIT_OFF		0x9cu
#define GF_IRQ_HAT_OFF			0x2a0u
#define GF_IRQ_MAGIC_OFF		0x2b9u
#define GF_IRQ_MAGIC_VAL		0x02000000u

/* IRQ type bits */
#define GF_IRQ_FINGER_DOWN_MASK		(1u << 1)
#define GF_IRQ_FINGER_UP_MASK		(1u << 2)
#define GF_IRQ_IMAGE_MASK		(1u << 7)
#define GF_IRQ_RESET_MASK		((1u << 11) | (1u << 16) | (1u << 18))

/* Operations reported at GF_IRQ_OP_OFF */
#define GF_OP_ENROLL			0u
#define GF_OP_AUTH_IMAGE		1u
#define GF_OP_AUTH_FF			2u
#define GF_OP_AUTH_FIDO			3u

/* Goodix TA status codes */
#define GF_SUCCESS			0u
#define GF_ERROR_NOT_MATCH		1006u
#define GF_ERROR_CANCELED		1007u
#define GF_ERROR_TIMEOUT		1008u
#define GF_ERROR_PREPROCESS_FAILED	1009u
#define GF_ERROR_ACQUIRED_PARTIAL	1011u
#define GF_ERROR_ACQUIRED_IMAGER_DIRTY	1012u
#define GF_ERROR_DUPLICATE_FINGER	1013u
#define GF_ERROR_DUPLICATE_AREA		1045u
#define GF_ERROR_TA_DEAD		1049u
#define GF_ERROR_INVALID_FINGER_PRESS	1052u
#define GF_ERROR_SENSOR_NOT_AVAILABLE	1062u
#define GF_ERROR_MATCH_FAIL_AND_RETRY	1064u
#define GF_ERROR_FINGER_NOT_LEAVE	1065u
#define GF_ERROR_TOO_FAST		1094u
#define GF_ERROR_ALGO_DIRTY_FINGER	1101u
#define GF_ERROR_PREPROCESS_RETRY	1102u
#define GF_ERROR_CRC_RETRY		1103u
#define GF_ERROR_NEED_RESET		1107u
#define GF_ERROR_ALGO_PALM_DETECT	1110u
#define GF_ERROR_TOO_SLOW		1117u
#define GF_ERROR_ALGO_FAKE		1119u
#define GF_ERROR_TA_REFUSED		0xffffffffu

/* Model layout offsets inside GF_LEN_MODEL_BUF */
#define GF_MODEL_TYPE_OFF		0x60u
#define GF_MODEL_DATA1_OFF		0x64u
#define GF_MODEL_LEN1_OFF		0x1248acu
#define GF_MODEL_DATA2_OFF		0x1248b0u
#define GF_MODEL_MISTOUCH_LEN_OFF	0x124fe4u
#define GF_MODEL_LEN2_OFF		0x2490f8u
#define GF_MODEL_ASP1_LEN		0xc11e8u
#define GF_MODEL_ASP2_LEN		0x124848u
#define GF_MODEL_MISTOUCH_WORDS		0x12321u
#define GF_MODEL_MISTOUCH_BYTES		0x48c84u

static inline void gf_put32(uint8_t *p, uint32_t v)
{
	memcpy(p, &v, 4);
}

static inline void gf_put64(uint8_t *p, uint64_t v)
{
	memcpy(p, &v, 8);
}

static inline uint16_t gf_get16(const uint8_t *p)
{
	uint16_t v;
	memcpy(&v, p, 2);
	return v;
}

static inline uint32_t gf_get32(const uint8_t *p)
{
	uint32_t v;
	memcpy(&v, p, 4);
	return v;
}

static inline uint64_t gf_get64(const uint8_t *p)
{
	uint64_t v;
	memcpy(&v, p, 8);
	return v;
}

/* Encode the 32-byte CA header + payload into dst (size >= GF_CA_HDR_SIZE + plen). */
static inline size_t gf_encode_cmd(uint8_t *dst, size_t cap,
				   uint32_t cmd_id, const void *payload,
				   uint32_t plen)
{
	size_t total = (size_t)GF_CA_HDR_SIZE + plen;
	if (cap < total)
		return 0;
	memset(dst, 0, GF_CA_HDR_SIZE);
	gf_put32(dst + 0x08, GF_TARGET_HAL);
	gf_put32(dst + 0x0c, plen + 0x10u);
	gf_put32(dst + 0x10, cmd_id);
	if (payload && plen)
		memcpy(dst + GF_CA_HDR_SIZE, payload, plen);
	else if (plen)
		memset(dst + GF_CA_HDR_SIZE, 0, plen);
	return total;
}

static inline uint32_t gf_decode_status(const uint8_t *src, size_t len)
{
	if (len < GF_CA_HDR_SIZE)
		return UINT32_MAX;
	return gf_get32(src);
}

static inline void gf_build_enroll(uint8_t out[GF_LEN_ENROLL], uint32_t gid,
				   const uint8_t hat[GF_HAT_SIZE])
{
	memset(out, 0, GF_LEN_ENROLL);
	gf_put32(out + GF_ENROLL_GID_OFF, gid);
	memcpy(out + GF_ENROLL_HAT_OFF, hat, GF_HAT_SIZE);
}

static inline void gf_build_authenticate(uint8_t out[GF_LEN_AUTHENTICATE],
					 uint32_t gid, uint64_t op_id)
{
	memset(out, 0, GF_LEN_AUTHENTICATE);
	gf_put32(out + GF_AUTH_GID_OFF, gid);
	gf_put64(out + GF_AUTH_OP_ID_OFF, op_id);
	gf_put32(out + GF_AUTH_FILTER_OFF, 0xffffffffu);
}

static inline void gf_build_irq(uint8_t out[GF_LEN_IRQ])
{
	memset(out, 0, GF_LEN_IRQ);
	gf_put32(out + GF_IRQ_STEP_OFF, 1u);
	gf_put32(out + GF_IRQ_BUF_LIMIT_OFF, 0x200u);
	gf_put32(out + GF_IRQ_MAGIC_OFF, GF_IRQ_MAGIC_VAL);
}

static inline void gf_build_model_chunk(uint8_t out[GF_LEN_MODEL_CHUNK_PKT],
					const uint8_t *model_buf,
					uint32_t chunk_idx)
{
	uint32_t off = chunk_idx * GF_LEN_MODEL_CHUNK_DATA;
	uint32_t n = 0;

	memset(out, 0, GF_LEN_MODEL_CHUNK_PKT);
	if (off < GF_LEN_MODEL_BUF) {
		n = GF_LEN_MODEL_BUF - off;
		if (n > GF_LEN_MODEL_CHUNK_DATA)
			n = GF_LEN_MODEL_CHUNK_DATA;
		memcpy(out + GF_TA_HDR_SIZE, model_buf + off, n);
	}
	out[0x7cffcu] = (uint8_t)chunk_idx;
	gf_put32(out + 0x7d000u, GF_LEN_MODEL_BUF);
	gf_put32(out + 0x7d004u, GF_CMD_INIT_MODEL_SUB);
}

static inline uint32_t gf_parse_enumerate(const uint8_t buf[GF_LEN_ENUMERATE],
					  uint32_t fids_out[GF_MAX_TEMPLATES])
{
	uint32_t n = gf_get32(buf + GF_ENUM_SIZE_OFF);
	uint32_t out = 0;

	if (n > GF_MAX_TEMPLATES)
		n = GF_MAX_TEMPLATES;
	for (uint32_t i = 0; i < n; i++) {
		uint32_t fid = gf_get32(buf + GF_ENUM_FIDS_OFF + i * 4u);
		if (fid != 0)
			fids_out[out++] = fid;
	}
	return out;
}

static inline bool gf_is_retryable_status(uint32_t st)
{
	switch (st) {
	case GF_ERROR_PREPROCESS_FAILED:
	case GF_ERROR_ACQUIRED_PARTIAL:
	case GF_ERROR_ACQUIRED_IMAGER_DIRTY:
	case GF_ERROR_DUPLICATE_FINGER:
	case GF_ERROR_DUPLICATE_AREA:
	case GF_ERROR_INVALID_FINGER_PRESS:
	case GF_ERROR_FINGER_NOT_LEAVE:
	case GF_ERROR_TOO_FAST:
	case GF_ERROR_ALGO_DIRTY_FINGER:
	case GF_ERROR_PREPROCESS_RETRY:
	case GF_ERROR_CRC_RETRY:
	case GF_ERROR_ALGO_PALM_DETECT:
	case GF_ERROR_TOO_SLOW:
	case GF_ERROR_ALGO_FAKE:
		return true;
	default:
		return false;
	}
}

/* Normalized outcome of one verification attempt:
 *   MATCH    -> UFW1 sample 0 (unlock)
 *   NO_MATCH -> UFW1 sample 1 (wrong finger; counts toward PIN lockout)
 *   RETRY    -> UFW1 sample 3 (retryable acquisition / short touch)
 *   ERROR    -> worker fails the operation (sensor error; never burns lockout) */
enum gf_verify_outcome {
	GF_VERIFY_PENDING = 0,
	GF_VERIFY_MATCH,
	GF_VERIFY_NO_MATCH,
	GF_VERIFY_RETRY,
	GF_VERIFY_ERROR,
};

static inline enum gf_verify_outcome gf_classify_verify_status(uint32_t st,
							       uint32_t fid)
{
	if (st == GF_SUCCESS)
		return fid ? GF_VERIFY_MATCH : GF_VERIFY_NO_MATCH;
	if (st == GF_ERROR_NOT_MATCH || st == GF_ERROR_MATCH_FAIL_AND_RETRY)
		return GF_VERIFY_NO_MATCH;
	if (gf_is_retryable_status(st))
		return GF_VERIFY_RETRY;
	return GF_VERIFY_ERROR;
}

#endif /* GF3626_PACKETS_H */
