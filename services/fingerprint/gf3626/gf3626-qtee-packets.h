/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Wire layout of ASUS's goodixfp64 for the Goodix GF3626 (Milan) on Qualcomm
 * QTEE (Zenfone 9, ai2202), reached through IQSEEComCompatApp's sendRequest.
 * The command IDs and status codes are the Milan app's, shared with the
 * Beanpod build (gf3626-packets.h); the envelope, packet sizes and offsets
 * are this app's, as the stock libgf_hal.so sends them. */
#ifndef GF3626_QTEE_PACKETS_H
#define GF3626_QTEE_PACKETS_H

#include "gf3626-packets.h"

/* sendRequest envelope: a 128-byte request and a 64-byte response beside
 * the packet, which sits at the start of the shared buffer. The app reads
 * the buffer's 32-bit physical address from request +0 (QTEE patches it:
 * offset 0, not 64-bit), so the buffer must lie below 4 GiB; qcomtee takes
 * a shared buffer over 4 MiB from the default CMA region, which does. */
#define GFQ_REQ_SIZE			128u
#define GFQ_RSP_SIZE			64u
#define GFQ_SHM_SIZE			(4u * 1024u * 1024u + 4096u)
#define GFQ_REQ_TOKEN_OFF		0x08u
#define GFQ_REQ_TARGET_OFF		0x0cu
#define GFQ_REQ_TIME_OFF		0x10u
#define GFQ_REQ_LOG_OFF			0x18u
#define GFQ_REQ_CMD_OFF			0x20u
#define GFQ_REQ_LEN_OFF			0x24u
#define GFQ_RSP_GF_STATUS_OFF		0x00u
#define GFQ_RSP_TA_STATUS_OFF		0x04u

#define GFQ_TARGET_HAL			1u
#define GFQ_TARGET_TEST			3u

/* Each packet opens with the app's 0x60-byte gf_cmd_header: on return +0
 * holds a reset request for the host, +4 the mode, +8 the operation. */
#define GFQ_HDR_SIZE			0x60u
#define GFQ_HDR_RESET_OFF		0x00u

#define GF_CMD_TEST_SET_CONFIG		0x422u

/* Packet sizes, header included */
#define GFQ_LEN_DETECT_SENSOR		528u
#define GFQ_LEN_INIT			344u
#define GFQ_LEN_INIT_FINISHED		100u
#define GFQ_LEN_SET_ACTIVE_GROUP	100u
#define GFQ_LEN_ENUMERATE		180u
#define GFQ_LEN_PRE_ENROLL		104u
#define GFQ_LEN_ENROLL			176u
#define GFQ_LEN_POST_ENROLL		GFQ_HDR_SIZE
#define GFQ_LEN_SAVE			108u
#define GFQ_LEN_REMOVE			188u
#define GFQ_LEN_AUTHENTICATE		120u
#define GFQ_LEN_CANCEL			100u
#define GFQ_LEN_SCREEN_ON		GFQ_HDR_SIZE
#define GFQ_LEN_IRQ			0x65a30u

/* GF_CMD_DETECT_SENSOR returns the sensor configuration after the header;
 * GF_CMD_TEST_SET_CONFIG (target test) takes it back. Its byte 0x58 makes
 * the app check enrollment's hardware auth token. */
#define GFQ_CONFIG_LEN			424u
#define GFQ_LEN_TEST_SET_CONFIG		(GFQ_HDR_SIZE + GFQ_CONFIG_LEN)
#define GFQ_CFG_CHIP_TYPE_OFF		0u
#define GFQ_CFG_CHIP_SERIES_OFF		4u
#define GFQ_CFG_MAX_FINGERS_OFF		12u
#define GFQ_CFG_HAT_CHECK_OFF		0x58u

/* Offsets after the header */
#define GFQ_INIT_FINISHED_W_OFF		0x60u
#define GFQ_INIT_FINISHED_H_OFF		0x62u
#define GFQ_GROUP_OFF			0x60u
#define GFQ_FINGER_OFF			0x64u
#define GFQ_CHALLENGE_OFF		0x60u
#define GFQ_ENUM_COUNT_OFF		0x60u
#define GFQ_ENUM_FIDS_OFF		0x8cu
#define GFQ_MAX_TEMPLATES		10u
#define GFQ_ENROLL_HAT_OFF		0x6au
#define GFQ_AUTH_OP_ID_OFF		0x68u
#define GFQ_AUTH_SCREEN_OFF		0x70u

/* GF_CMD_IRQ's state */
#define GFQ_IRQ_TYPE_OFF		0x00060u
#define GFQ_IRQ_OP_OFF			0x00064u
#define GFQ_IRQ_MODE_OFF		0x00068u
#define GFQ_IRQ_GID_OFF			0x65748u
#define GFQ_IRQ_FID_OFF			0x6574cu
#define GFQ_IRQ_SAMPLES_OFF		0x65750u
#define GFQ_IRQ_DUP_FID_OFF		0x65754u
#define GFQ_IRQ_SAVE_FLAG_OFF		0x65758u
#define GFQ_IRQ_HAT_FLAG_OFF		0x657d4u
#define GFQ_IRQ_INIT_2M_OFF		0x657edu
#define GFQ_IRQ_INIT_Z8_OFF		0x657f1u
#define GFQ_IRQ_INIT_200_OFF		0x6581cu
#define GFQ_IRQ_STEP_OFF		0x65a24u

/* The host's steps through one interrupt (hal_milan_irq) */
#define GFQ_IRQ_STEP_GET_TYPE		1u
#define GFQ_IRQ_STEP_POLLING		2u
#define GFQ_IRQ_STEP_GET_IMAGE		4u
#define GFQ_IRQ_STEP_POST_GET_IMAGE	5u

/* Interrupt types after which the host resets the sensor */
#define GFQ_IRQ_FARGO_ERR_MASK		(1u << 16)
#define GFQ_IRQ_RESET_FIRST_MASK	(1u << 18)

/* Status codes this build adds to gf3626-packets.h's */
#define GF_ERROR_SENSOR_NOT_AVAILABLE	1062u

/* The records the helper expects (services/fingerprint/uff): a sample's
 * code is 0 for a match or a taken enrollment sample, 1 for no match, 3 for
 * an image to take again. */
#define GFQ_CODE_OK			0u
#define GFQ_CODE_NO_MATCH		1u
#define GFQ_CODE_RETRY			3u

static inline void gfq_put64(uint8_t *p, uint64_t v)
{
	memcpy(p, &v, 8);
}

static inline void gfq_build_request(uint8_t req[GFQ_REQ_SIZE], uint32_t token,
				     uint32_t target, uint64_t time_ms,
				     uint32_t cmd_id, uint32_t len)
{
	memset(req, 0, GFQ_REQ_SIZE);
	gf_put32(req + GFQ_REQ_TOKEN_OFF, token);
	gf_put32(req + GFQ_REQ_TARGET_OFF, target);
	gfq_put64(req + GFQ_REQ_TIME_OFF, time_ms);
	gf_put32(req + GFQ_REQ_LOG_OFF, 0u);
	gf_put32(req + GFQ_REQ_CMD_OFF, cmd_id);
	gf_put32(req + GFQ_REQ_LEN_OFF, len);
}

/* The app's status of the command, or a negative value when the envelope
 * says the app failed the request itself. */
static inline int64_t gfq_decode_response(const uint8_t rsp[GFQ_RSP_SIZE])
{
	if ((int32_t)gf_get32(rsp + GFQ_RSP_TA_STATUS_OFF) != 0)
		return -1;
	return (int64_t)gf_get32(rsp + GFQ_RSP_GF_STATUS_OFF);
}

/* The configuration with the app's enrollment token check turned off, as
 * GF_CMD_TEST_SET_CONFIG takes it. Returns false when it is already off. */
static inline bool gfq_build_hat_check_off(uint8_t out[GFQ_LEN_TEST_SET_CONFIG],
					   const uint8_t config[GFQ_CONFIG_LEN])
{
	memset(out, 0, GFQ_LEN_TEST_SET_CONFIG);
	memcpy(out + GFQ_HDR_SIZE, config, GFQ_CONFIG_LEN);
	out[GFQ_HDR_SIZE + GFQ_CFG_HAT_CHECK_OFF] = 0;
	return config[GFQ_CFG_HAT_CHECK_OFF] != 0;
}

/* Enrollment carries a 69-byte hw_auth_token_t: version, then the
 * challenge (little endian) and the rest. With the app's check off, a token
 * that only names the challenge is enough. */
static inline void gfq_build_enroll(uint8_t out[GFQ_LEN_ENROLL], uint32_t gid,
				    const uint8_t hat[GF_HAT_SIZE])
{
	memset(out, 0, GFQ_LEN_ENROLL);
	gf_put32(out + GFQ_GROUP_OFF, gid);
	memcpy(out + GFQ_ENROLL_HAT_OFF, hat, GF_HAT_SIZE);
}

static inline void gfq_challenge_token(uint8_t hat[GF_HAT_SIZE], uint64_t challenge)
{
	memset(hat, 0, GF_HAT_SIZE);
	gfq_put64(hat + 1, challenge);
}

/* The screen state +0x70 is 1, on: the sensor is armed the same way with
 * the panel off, which the stock HAL only changes for its gestures. */
static inline void gfq_build_authenticate(uint8_t out[GFQ_LEN_AUTHENTICATE],
					  uint32_t gid, uint64_t op_id)
{
	memset(out, 0, GFQ_LEN_AUTHENTICATE);
	gf_put32(out + GFQ_GROUP_OFF, gid);
	gfq_put64(out + GFQ_AUTH_OP_ID_OFF, op_id);
	gf_put32(out + GFQ_AUTH_SCREEN_OFF, 1u);
}

static inline void gfq_build_finger(uint8_t *out, size_t len, uint32_t gid, uint32_t fid)
{
	memset(out, 0, len);
	gf_put32(out + GFQ_GROUP_OFF, gid);
	gf_put32(out + GFQ_FINGER_OFF, fid);
}

/* The prints the app lists (the worker keeps one group), without empty
 * slots or repeats. */
static inline uint32_t gfq_parse_enumerate(const uint8_t buf[GFQ_LEN_ENUMERATE],
					   uint32_t fids_out[GFQ_MAX_TEMPLATES])
{
	uint32_t n = gf_get32(buf + GFQ_ENUM_COUNT_OFF);
	uint32_t out = 0;

	if (n > GFQ_MAX_TEMPLATES)
		n = GFQ_MAX_TEMPLATES;
	for (uint32_t i = 0; i < n; i++) {
		uint32_t fid = gf_get32(buf + GFQ_ENUM_FIDS_OFF + i * 4u);
		bool seen = false;

		for (uint32_t j = 0; j < out; j++)
			seen |= fids_out[j] == fid;
		if (fid && !seen)
			fids_out[out++] = fid;
	}
	return out;
}

/* A fresh GF_CMD_IRQ state, at its first step. */
static inline void gfq_build_irq(uint8_t out[GFQ_LEN_IRQ])
{
	memset(out, 0, GFQ_LEN_IRQ);
	out[GFQ_IRQ_HAT_FLAG_OFF] = 0;
	gf_put32(out + GFQ_IRQ_INIT_2M_OFF, 0x02000000u);
	gfq_put64(out + GFQ_IRQ_INIT_Z8_OFF, 0);
	gf_put32(out + GFQ_IRQ_INIT_200_OFF, 0x200u);
	gf_put32(out + GFQ_IRQ_STEP_OFF, GFQ_IRQ_STEP_GET_TYPE);
}

struct gfq_irq {
	uint32_t status;
	uint32_t type;
	uint32_t operation;
	uint32_t mode;
	uint32_t gid;
	uint32_t fid;
	uint32_t remaining;
	uint32_t duplicate;
	uint32_t step;
	bool save;
};

static inline void gfq_parse_irq(const uint8_t buf[GFQ_LEN_IRQ], uint32_t status,
				 struct gfq_irq *out)
{
	out->status = status;
	out->type = gf_get32(buf + GFQ_IRQ_TYPE_OFF);
	out->operation = gf_get32(buf + GFQ_IRQ_OP_OFF);
	out->mode = gf_get32(buf + GFQ_IRQ_MODE_OFF);
	out->gid = gf_get32(buf + GFQ_IRQ_GID_OFF);
	out->fid = gf_get32(buf + GFQ_IRQ_FID_OFF);
	out->remaining = gf_get16(buf + GFQ_IRQ_SAMPLES_OFF);
	out->duplicate = gf_get32(buf + GFQ_IRQ_DUP_FID_OFF);
	out->step = gf_get32(buf + GFQ_IRQ_STEP_OFF);
	out->save = buf[GFQ_IRQ_SAVE_FLAG_OFF] != 0;
}

/* The verification's answer for the helper. */
static inline uint32_t gfq_verify_code(uint32_t status, uint32_t fid)
{
	if (status == GF_SUCCESS)
		return fid ? GFQ_CODE_OK : GFQ_CODE_NO_MATCH;
	if (status == GF_ERROR_NOT_MATCH || status == GF_ERROR_MATCH_FAIL_AND_RETRY)
		return GFQ_CODE_NO_MATCH;
	return gf_is_retryable_status(status) ? GFQ_CODE_RETRY : GFQ_CODE_NO_MATCH;
}

/* An interrupt that ends the wait for an image: one came, or the app gave
 * up on this touch. */
static inline bool gfq_irq_final(const struct gfq_irq *irq, bool verify)
{
	if (irq->type & GF_IRQ_IMAGE_MASK)
		return true;
	if (verify && (irq->status == GF_ERROR_NOT_MATCH ||
		       irq->status == GF_ERROR_MATCH_FAIL_AND_RETRY))
		return true;
	return irq->status != GF_SUCCESS && gf_is_retryable_status(irq->status);
}

/* QTEE's time listener (0xb), which the app may ask for wall-clock and
 * uptime: the replies of minkipc's libtimeservice, in place in buf. Returns
 * false for an unknown command or a short buffer. */
#define GFQ_TIME_LISTENER_ID		0x0bu
#define GFQ_TIME_BUF_LEN		(20u * 1024u)
#define GFQ_TIME_GET_UTC_SEC		0x302u
#define GFQ_TIME_GET_SYSTIME		0x303u
#define GFQ_TIME_GET_TIME_MS		0x304u
#define GFQ_TIME_GET_HLOS_UTC		0x305u

static inline bool gfq_time_reply(uint8_t *buf, size_t size, int64_t utc_sec,
				  uint32_t utc_nsec, const int32_t tm[9],
				  uint64_t uptime_ms)
{
	if (size < 44)
		return false;
	uint32_t cmd = gf_get32(buf);
	memset(buf, 0, 44);
	gf_put32(buf, cmd);
	switch (cmd) {
	case GFQ_TIME_GET_UTC_SEC:
	case GFQ_TIME_GET_HLOS_UTC:
		gf_put32(buf + 4, (uint32_t)utc_sec);
		gf_put32(buf + 8, utc_nsec);
		return true;
	case GFQ_TIME_GET_SYSTIME:
		for (int i = 0; i < 9; i++)
			gf_put32(buf + 4 + 4 * i, (uint32_t)tm[i]);
		return true;
	case GFQ_TIME_GET_TIME_MS:
		gfq_put64(buf + 4, uptime_ms);
		return true;
	default:
		gf_put32(buf + 4, (uint32_t)-1);
		return false;
	}
}

#endif /* GF3626_QTEE_PACKETS_H */
