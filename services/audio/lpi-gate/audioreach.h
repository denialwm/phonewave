/* SPDX-License-Identifier: MIT */
#ifndef LPI_GATE_AUDIOREACH_H
#define LPI_GATE_AUDIOREACH_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sound/q6apm-lpi.h>

/* Standard AudioReach APM / module / event IDs */
#define AR_APM_MODULE_IID			0x00000001u

#define AR_PID_HW_EP_MF_CFG			0x08001017u
#define AR_PID_CODEC_DMA_INTF_CFG		0x08001063u
#define AR_PID_REG_MULTI_SOUND_MODEL		0x0800124eu
#define AR_PID_DE_MULTI_MODEL_BUF_CFG		0x0800124fu
#define AR_PID_DE_MULTI_MODEL_CONF_LEVELS	0x08001250u
#define AR_PID_DE_GENERIC_EVENT_CFG		0x0800104eu

#define AR_EID_ACD_DETECTION			0x0800133du
#define AR_EID_DE_GENERIC_INFO			0x0800104fu

#define AR_ACD_CTX_SPEECH			0x08001335u
#define AR_ACD_CTX_NOISY_SPL			0x08001337u
#define AR_ACD_CTX_SILENT_SPL			0x08001338u
#define AR_ACD_MODEL_ID_SPEECH			0x0b001008u

/* Default VA_CODEC_DMA_TX_0 LPI interface parameters */
#define AR_LPAIF_INTF_TYPE_VA			3u
#define AR_CODEC_INTF_IDX_TX0			1u

struct lpi_buf {
	uint8_t *data;
	size_t len;
	size_t cap;
};

struct lpi_acd_ctx_event {
	uint32_t context_id;
	uint32_t event_type;
	uint32_t confidence;
	uint64_t detect_ts;
};

#define LPI_MAX_ACD_EVENTS 8

struct lpi_parsed_event {
	bool is_acd;
	bool is_pdk;
	uint32_t module_iid;
	uint32_t event_id;
	uint64_t timestamp_ns;
	uint16_t pdk_status;
	size_t num_contexts;
	struct lpi_acd_ctx_event contexts[LPI_MAX_ACD_EVENTS];
};

void lpi_buf_free(struct lpi_buf *b);
int lpi_buf_append_param(struct lpi_buf *b, uint32_t miid, uint32_t pid,
			 const void *body, uint32_t body_len);

/* ACD calibration filter: optionally strips HW-AAD params and sets VA TX0 + SR */
int lpi_filter_acd_cfg(struct lpi_buf *out, const uint8_t *in, size_t in_len,
		       uint32_t codec_dma_miid, uint32_t sample_rate,
		       uint32_t channels, bool strip_hwaad);

/* Wrap a raw .eai sound model in PARAM_ID_DETECTION_ENGINE_REGISTER_MULTI_SOUND_MODEL */
int lpi_build_acd_model_param(struct lpi_buf *out, uint32_t acd_miid,
			      uint32_t model_id, const uint8_t *model,
			      size_t model_len);

/* Build EVENT_ID_ACD_DETECTION_EVENT registration config */
int lpi_build_acd_event_cfg(struct lpi_buf *out, uint32_t context_id,
			    uint32_t threshold, uint32_t step);

/* Build EVENT_ID_DETECTION_ENGINE_GENERIC_INFO registration config (STAGE1_PDK) */
int lpi_build_pdk_event_cfg(struct lpi_buf *out, uint32_t event_mode);

/* Build STAGE1_PDK multi-model buffering + confidence level params */
int lpi_build_pdk_params(struct lpi_buf *out, uint32_t pdk_miid,
			 uint32_t model_id, uint32_t confidence);

/* Parse a kernel struct q6apm_lpi_event */
void lpi_parse_event(const struct q6apm_lpi_event *raw,
		     struct lpi_parsed_event *out);

const char *lpi_acd_ctx_name(uint32_t context_id);
const char *lpi_acd_state_name(uint32_t event_type);

#endif /* LPI_GATE_AUDIOREACH_H */
