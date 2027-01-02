/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Milan command framing and strict allowlist for the Goodix GF3626 QSEE
 * trusted application (goodixfp) on Qualcomm QSEECOM.
 *
 * Shares the Goodix Milan command IDs, status codes, IRQ masks, and
 * gf_is_retryable_status() with gf3626-packets.h. Commands 1079 (template
 * dump), 1080 (algo/state debug dump), and 1018 (screen-off) are deliberately
 * omitted from the allowlist. */
#ifndef GF3626_QSEE_PROTO_H
#define GF3626_QSEE_PROTO_H

#include "gf3626-packets.h"

#define GF_MILAN_HDR			64u
#define GF_CAP_LEN			0x4ffa0u
#define GF_QSEE_MAX_FINGERS		5u

/* Milan header entry types (+0x0c) */
#define GF_ENTRY_INVOKE			1u
#define GF_ENTRY_USER_CMD		2u

/* Entry-2 user command for keymaster64 -> goodixfp HMAC key relay */
#define GF_HMAC_KEY_RELAY		109u

/* QSEE-specific request body lengths */
#define GF_QSEE_LEN_HMAC_RELAY		0x100u
#define GF_QSEE_LEN_HMAC_STAGE		0x120u
#define GF_QSEE_LEN_DETECT		0x208u
#define GF_QSEE_LEN_1104		0x74u
#define GF_QSEE_LEN_SCREEN_ON		0x64u
#define GF_QSEE_LEN_ARM_KEY_MODE	0x60u
#define GF_QSEE_LEN_REMOVE		0xbcu

/* IRQ capture context offsets (0x4ffa0 persistent body) */
#define GF_CTX_IRQ_TYPE			0x60u
#define GF_CTX_OP			0x64u
#define GF_CTX_MODE			0x68u
#define GF_EV_FID_OFF			0x4fcc4u
#define GF_CAP_CFG_ZERO			0x4fd4cu
#define GF_CAP_CFG_FLAG			0x4fd65u
#define GF_CAP_CFG_VAL			0x4fd94u
#define GF_CTX_DONE_FLAG		0x4ff98u
#define GF_CTX_STEP			0x4ff9cu
#define GF_OP_COMPLETED			52u

/* Strict command allowlist: rejects 1079 (template dump), 1080 (debug dump),
 * 1018 (screen off), and any unlisted command. */
static inline bool gf_milan_allowed(uint32_t entry, uint32_t cmd_id)
{
	if (entry == GF_ENTRY_USER_CMD)
		return cmd_id == GF_HMAC_KEY_RELAY;
	if (entry != GF_ENTRY_INVOKE)
		return false;
	switch (cmd_id) {
	case GF_CMD_DETECT_SENSOR:
	case GF_CMD_INIT:
	case GF_CMD_INIT_FINISHED:
	case GF_CMD_PRE_ENROLL:
	case GF_CMD_ENROLL:
	case GF_CMD_POST_ENROLL:
	case GF_CMD_CANCEL:
	case GF_CMD_AUTHENTICATE:
	case GF_CMD_SAVE:
	case GF_CMD_REMOVE:
	case GF_CMD_SET_ACTIVE_GROUP:
	case GF_CMD_ENUMERATE:
	case GF_CMD_IRQ:
	case GF_CMD_SCREEN_ON:
	case GF_CMD_ARM_KEY_MODE:
	case GF_CMD_1104:
		return true;
	default:
		return false;
	}
}

/* Pack the 64-byte Milan transport header sent via QCOM_QSEECOM_IOC_SEND_DATA
 * with data_offset = 0 (the kernel patches the 32-bit physical address of the
 * side buffer into offset 0x00). */
static inline bool gf_milan_pack_hdr(uint8_t hdr[GF_MILAN_HDR], uint32_t entry,
				     uint32_t cmd_id, uint32_t seq,
				     uint64_t ts_ms, uint32_t data_len)
{
	if (!gf_milan_allowed(entry, cmd_id))
		return false;
	if (data_len < GF_TA_HDR_SIZE && entry != GF_ENTRY_USER_CMD)
		return false;
	memset(hdr, 0, GF_MILAN_HDR);
	/* +0x00: patched with side buffer physical address by kernel */
	gf_put32(hdr + 0x04, data_len);
	gf_put32(hdr + 0x08, seq);
	gf_put32(hdr + 0x0c, entry);
	gf_put64(hdr + 0x10, ts_ms);
	/* +0x18: log level = 0, +0x1c: result/status = 0 */
	gf_put32(hdr + 0x20, cmd_id);
	gf_put32(hdr + 0x24, data_len);
	return true;
}

static inline void gf_milan_stage_cap_cfg(uint8_t cap[GF_CAP_LEN])
{
	cap[GF_CAP_CFG_ZERO] = 0;
	gf_put32(cap + GF_CAP_CFG_FLAG, GF_IRQ_MAGIC_VAL);
	gf_put32(cap + GF_CAP_CFG_VAL, 0x200u);
}

/* goodixfp entry-2 cmd 109 (gf_ta_set_hmac_key -> gf_set_hmac_key) copies
 * 0x100 bytes from data[0], reads token_encap_key_offset at +0x04 and
 * token_encap_key_len at +0x08 (keymaster64 0x205 reply struct layout),
 * and calls qsee_decapsulate_inter_app_message() on data + offset. */
static inline bool gf_milan_build_hmac_relay(uint8_t out[GF_QSEE_LEN_HMAC_RELAY],
					     const uint8_t *blob, size_t len)
{
	if (!blob || !len || len > GF_QSEE_LEN_HMAC_RELAY - 0x0cu)
		return false;
	memset(out, 0, GF_QSEE_LEN_HMAC_RELAY);
	gf_put32(out + 0x00, 0u);
	gf_put32(out + 0x04, 0x0cu);
	gf_put32(out + 0x08, (uint32_t)len);
	memcpy(out + 0x0c, blob, len);
	return true;
}

static inline void gf_milan_build_enroll(uint8_t out[GF_LEN_ENROLL],
					 uint32_t gid,
					 const uint8_t hat[GF_HAT_SIZE])
{
	gf_build_enroll(out, gid, hat);
	out[0x69] = hat[0];
}

static inline void gf_milan_build_save(uint8_t out[GF_LEN_SAVE],
				       uint32_t gid, uint32_t fid)
{
	memset(out, 0, GF_LEN_SAVE);
	gf_put32(out + GF_TA_HDR_SIZE, gid);
	gf_put32(out + GF_TA_HDR_SIZE + 4u, fid);
}

/* Strictly refuses fid == 0, which wipes the entire TA group. */
static inline bool gf_milan_build_remove(uint8_t out[GF_QSEE_LEN_REMOVE],
					 uint32_t gid, uint32_t fid)
{
	if (!fid)
		return false;
	memset(out, 0, GF_QSEE_LEN_REMOVE);
	gf_put32(out + GF_TA_HDR_SIZE, gid);
	gf_put32(out + GF_TA_HDR_SIZE + 4u, fid);
	return true;
}

/* ELF32 header check for goodixfp.mdt; returns segment count via @phnum. */
static inline bool gf_milan_elf32_phnum(const uint8_t *mdt, size_t len,
					unsigned *phnum)
{
	if (!mdt || len < 52u || memcmp(mdt, "\177ELF\1", 5) != 0)
		return false;
	unsigned n = (unsigned)mdt[44] | ((unsigned)mdt[45] << 8);
	if (!n || n > 32u)
		return false;
	*phnum = n;
	return true;
}

#endif /* GF3626_QSEE_PROTO_H */
