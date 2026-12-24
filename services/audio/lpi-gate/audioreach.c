/* SPDX-License-Identifier: MIT */
#include "audioreach.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>

static inline void put_le16(uint8_t *p, uint16_t v)
{
	p[0] = (uint8_t)(v & 0xffu);
	p[1] = (uint8_t)((v >> 8) & 0xffu);
}

static inline void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)(v & 0xffu);
	p[1] = (uint8_t)((v >> 8) & 0xffu);
	p[2] = (uint8_t)((v >> 16) & 0xffu);
	p[3] = (uint8_t)((v >> 24) & 0xffu);
}

static inline uint16_t get_le16(const uint8_t *p)
{
	return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}

static inline uint32_t get_le32(const uint8_t *p)
{
	return (uint32_t)p[0] |
	       ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) |
	       ((uint32_t)p[3] << 24);
}

static size_t align8(size_t n)
{
	return (n + 7u) & ~(size_t)7u;
}

static int lpi_buf_reserve(struct lpi_buf *b, size_t extra)
{
	size_t need, new_cap;
	uint8_t *p;

	if (extra > SIZE_MAX - b->len)
		return -EOVERFLOW;
	need = b->len + extra;
	if (need <= b->cap)
		return 0;
	new_cap = b->cap ? b->cap * 2 : 256;
	while (new_cap < need) {
		if (new_cap > SIZE_MAX / 2) {
			new_cap = need;
			break;
		}
		new_cap *= 2;
	}
	p = realloc(b->data, new_cap);
	if (!p)
		return -ENOMEM;
	b->data = p;
	b->cap = new_cap;
	return 0;
}

void lpi_buf_free(struct lpi_buf *b)
{
	free(b->data);
	b->data = NULL;
	b->len = 0;
	b->cap = 0;
}

static int lpi_buf_append_raw(struct lpi_buf *b, const void *src, size_t n)
{
	int ret = lpi_buf_reserve(b, n);

	if (ret)
		return ret;
	if (n)
		memcpy(b->data + b->len, src, n);
	b->len += n;
	return 0;
}

int lpi_buf_append_param(struct lpi_buf *b, uint32_t miid, uint32_t pid,
			 const void *body, uint32_t body_len)
{
	uint8_t hdr[16];
	uint8_t pad[8] = {0};
	size_t padded = align8(body_len);
	int ret;

	put_le32(hdr + 0, miid);
	put_le32(hdr + 4, pid);
	put_le32(hdr + 8, body_len);
	put_le32(hdr + 12, 0);

	ret = lpi_buf_reserve(b, sizeof(hdr) + padded);
	if (ret)
		return ret;
	ret = lpi_buf_append_raw(b, hdr, sizeof(hdr));
	if (ret)
		return ret;
	if (body_len) {
		ret = lpi_buf_append_raw(b, body, body_len);
		if (ret)
			return ret;
	}
	if (padded > body_len)
		ret = lpi_buf_append_raw(b, pad, padded - body_len);
	return ret;
}

static int append_hw_ep_cfg(struct lpi_buf *out, uint32_t miid,
			    uint32_t sample_rate, uint32_t channels)
{
	uint8_t mf[12];
	uint8_t intf[12];
	int ret;

	/* CODEC_DMA_INTF_CFG: lpaif_type=VA(3), intf_idx=TX0(1), active_ch_mask */
	put_le32(intf + 0, AR_LPAIF_INTF_TYPE_VA);
	put_le32(intf + 4, AR_CODEC_INTF_IDX_TX0);
	put_le32(intf + 8, channels == 2 ? 0x3u : 0x1u);
	ret = lpi_buf_append_param(out, miid, AR_PID_CODEC_DMA_INTF_CFG,
				   intf, sizeof(intf));
	if (ret)
		return ret;

	/* HW_EP_MF_CFG: sample_rate, bit_width=16, num_channels, data_format=FIXED(1) */
	put_le32(mf + 0, sample_rate);
	put_le16(mf + 4, 16);
	put_le16(mf + 6, (uint16_t)channels);
	put_le32(mf + 8, 1);
	return lpi_buf_append_param(out, miid, AR_PID_HW_EP_MF_CFG,
				    mf, sizeof(mf));
}

/*
 * Stock SM8750 ACDB HW-AAD parameters hold cxsd/ddr out of collapse across
 * s2idle. Dropping them switches the AAD module to SW-AAD in LPASS Island
 * while preserving full speech detection and CX/DDR collapse.
 */
static bool is_hwaad_param(uint32_t pid)
{
	return pid == 0x08001a70u ||
	       pid == 0x08001a71u ||
	       pid == 0x08001a72u ||
	       pid == 0x08001a80u;
}

int lpi_filter_acd_cfg(struct lpi_buf *out, const uint8_t *in, size_t in_len,
		       uint32_t codec_dma_miid, uint32_t sample_rate,
		       uint32_t channels, bool strip_hwaad)
{
	size_t off = 0;
	int ret;

	while (off + 16 <= in_len) {
		uint32_t miid = get_le32(in + off + 0);
		uint32_t pid = get_le32(in + off + 4);
		uint32_t psz = get_le32(in + off + 8);
		size_t step;

		if (psz > in_len - off - 16)
			return -EINVAL;
		step = 16 + align8(psz);
		if (step > in_len - off)
			return -EINVAL;

		if (!(strip_hwaad && is_hwaad_param(pid)) &&
		    !(miid == codec_dma_miid &&
		      (pid == AR_PID_HW_EP_MF_CFG ||
		       pid == AR_PID_CODEC_DMA_INTF_CFG))) {
			ret = lpi_buf_append_param(out, miid, pid,
						   in + off + 16, psz);
			if (ret)
				return ret;
		}
		off += step;
	}
	if (off != in_len)
		return -EINVAL;

	return append_hw_ep_cfg(out, codec_dma_miid, sample_rate, channels);
}

int lpi_build_acd_model_param(struct lpi_buf *out, uint32_t acd_miid,
			      uint32_t model_id, const uint8_t *model,
			      size_t model_len)
{
	uint8_t *body;
	int ret;

	if (!model || !model_len || model_len > Q6APM_LPI_MAX_BLOB_SIZE - 32)
		return -EINVAL;

	body = malloc(8 + model_len);
	if (!body)
		return -ENOMEM;
	put_le32(body + 0, model_id);
	put_le32(body + 4, (uint32_t)model_len);
	memcpy(body + 8, model, model_len);

	ret = lpi_buf_append_param(out, acd_miid, AR_PID_REG_MULTI_SOUND_MODEL,
				   body, (uint32_t)(8 + model_len));
	free(body);
	return ret;
}

int lpi_build_acd_event_cfg(struct lpi_buf *out, uint32_t context_id,
			    uint32_t threshold, uint32_t step)
{
	/*
	 * Generic ACD event registration header (12 bytes) followed by
	 * context list: num_contexts=1, (context_id, threshold, step).
	 */
	uint8_t cfg[28];

	put_le32(cfg + 0, 1);		/* version / num_events */
	put_le32(cfg + 4, 0);		/* reserved */
	put_le32(cfg + 8, 16);		/* payload_size */
	put_le32(cfg + 12, 1);		/* num_contexts */
	put_le32(cfg + 16, context_id);
	put_le32(cfg + 20, threshold);
	put_le32(cfg + 24, step);

	return lpi_buf_append_raw(out, cfg, sizeof(cfg));
}

int lpi_build_pdk_event_cfg(struct lpi_buf *out, uint32_t event_mode)
{
	uint8_t cfg[4];

	put_le32(cfg + 0, event_mode);
	return lpi_buf_append_raw(out, cfg, sizeof(cfg));
}

int lpi_build_pdk_params(struct lpi_buf *out, uint32_t pdk_miid,
			 uint32_t model_id, uint32_t confidence)
{
	uint8_t buf_cfg[12];
	uint8_t conf_cfg[12];
	int ret;

	/*
	 * PARAM_ID_DETECTION_ENGINE_MULTI_MODEL_BUFFERING_CONFIG (0x0800124f):
	 *   model_id, hist_buffer_duration_msec=2000, pre_roll_duration_msec=500
	 */
	put_le32(buf_cfg + 0, model_id);
	put_le32(buf_cfg + 4, 2000);
	put_le32(buf_cfg + 8, 500);
	ret = lpi_buf_append_param(out, pdk_miid, AR_PID_DE_MULTI_MODEL_BUF_CFG,
				   buf_cfg, sizeof(buf_cfg));
	if (ret)
		return ret;

	/*
	 * PARAM_ID_DETECTION_ENGINE_MULTI_MODEL_CONFIDENCE_LEVELS (0x08001250):
	 *   model_id, num_kw_levels=1, kw_conf_level (u32 / u8[4])
	 */
	put_le32(conf_cfg + 0, model_id);
	put_le32(conf_cfg + 4, 1);
	put_le32(conf_cfg + 8, confidence > 100 ? 100 : confidence);
	return lpi_buf_append_param(out, pdk_miid,
				    AR_PID_DE_MULTI_MODEL_CONF_LEVELS,
				    conf_cfg, sizeof(conf_cfg));
}

void lpi_parse_event(const struct q6apm_lpi_event *raw,
		     struct lpi_parsed_event *out)
{
	uint32_t psz;

	memset(out, 0, sizeof(*out));
	out->module_iid = raw->module_iid;
	out->event_id = raw->event_id;
	out->timestamp_ns = raw->timestamp_ns;

	psz = raw->payload_size;
	if (psz > Q6APM_LPI_MAX_EVENT_DATA)
		psz = Q6APM_LPI_MAX_EVENT_DATA;

	if (raw->event_id == AR_EID_ACD_DETECTION && psz >= 24) {
		uint32_t nctx = get_le32(raw->payload + 20);
		size_t off = 24;
		size_t i;

		out->is_acd = true;
		for (i = 0; i < nctx && i < LPI_MAX_ACD_EVENTS && off + 20 <= psz; i++) {
			struct lpi_acd_ctx_event *c = &out->contexts[out->num_contexts++];
			uint32_t dtl, dth;

			c->context_id = get_le32(raw->payload + off + 0);
			c->event_type = get_le32(raw->payload + off + 4);
			c->confidence = get_le32(raw->payload + off + 8);
			dtl = get_le32(raw->payload + off + 12);
			dth = get_le32(raw->payload + off + 16);
			c->detect_ts = ((uint64_t)dth << 32) | dtl;
			off += 20;
		}
	} else if (raw->event_id == AR_EID_DE_GENERIC_INFO && psz >= 4) {
		out->is_pdk = true;
		out->pdk_status = get_le16(raw->payload + 0);
	}
}

const char *lpi_acd_ctx_name(uint32_t context_id)
{
	switch (context_id) {
	case AR_ACD_CTX_SPEECH:
		return "speech";
	case AR_ACD_CTX_NOISY_SPL:
		return "noisy";
	case AR_ACD_CTX_SILENT_SPL:
		return "silent";
	default:
		return "unknown";
	}
}

const char *lpi_acd_state_name(uint32_t event_type)
{
	switch (event_type) {
	case 0:
		return "stopped";
	case 1:
		return "started";
	case 2:
		return "detected";
	default:
		return "unknown";
	}
}
