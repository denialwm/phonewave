/* SPDX-License-Identifier: MIT */
#include "../audioreach.h"
#include "../config.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)(v & 0xffu);
	p[1] = (uint8_t)((v >> 8) & 0xffu);
	p[2] = (uint8_t)((v >> 16) & 0xffu);
	p[3] = (uint8_t)((v >> 24) & 0xffu);
}

static uint32_t get_le32(const uint8_t *p)
{
	return (uint32_t)p[0] |
	       ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) |
	       ((uint32_t)p[3] << 24);
}

static void test_filter_acd_cfg_strips_hwaad_and_overrides_ep(void)
{
	struct lpi_buf raw = {0}, filtered = {0};
	uint8_t dummy4[4] = { 1, 0, 0, 0 };
	uint8_t dummy12[12] = { 0x80, 0xbb, 0, 0, 16, 0, 1, 0, 1, 0, 0, 0 };
	size_t off = 0;
	int seen_keep = 0, seen_intf = 0, seen_mf = 0;

	/* Mix of params to keep, HW-AAD params to drop, and old 48 kHz HW_EP_MF_CFG */
	assert(lpi_buf_append_param(&raw, 0x43d4, AR_PID_HW_EP_MF_CFG, dummy12, 12) == 0);
	assert(lpi_buf_append_param(&raw, 0x43d4, 0x08001a72, dummy4, 4) == 0);
	assert(lpi_buf_append_param(&raw, 0x427f, 0x08001a70, dummy4, 4) == 0);
	assert(lpi_buf_append_param(&raw, 0x427f, 0x08001a71, dummy4, 4) == 0);
	assert(lpi_buf_append_param(&raw, 0x427f, 0x08001a80, dummy4, 4) == 0);
	assert(lpi_buf_append_param(&raw, 0x4762, 0x080011df, dummy4, 4) == 0);

	assert(lpi_filter_acd_cfg(&filtered, raw.data, raw.len, 0x43d4,
				  16000, 1, true) == 0);
	assert((filtered.len % 8) == 0);

	while (off + 16 <= filtered.len) {
		uint32_t miid = get_le32(filtered.data + off + 0);
		uint32_t pid = get_le32(filtered.data + off + 4);
		uint32_t psz = get_le32(filtered.data + off + 8);

		assert(pid != 0x08001a70 && pid != 0x08001a71 &&
		       pid != 0x08001a72 && pid != 0x08001a80);
		if (miid == 0x4762 && pid == 0x080011df)
			seen_keep++;
		if (miid == 0x43d4 && pid == AR_PID_CODEC_DMA_INTF_CFG)
			seen_intf++;
		if (miid == 0x43d4 && pid == AR_PID_HW_EP_MF_CFG) {
			assert(get_le32(filtered.data + off + 16) == 16000);
			seen_mf++;
		}
		off += 16 + ((psz + 7u) & ~(size_t)7u);
	}
	assert(off == filtered.len);
	assert(seen_keep == 1 && seen_intf == 1 && seen_mf == 1);

	lpi_buf_free(&raw);
	lpi_buf_free(&filtered);
}

static void test_model_and_event_cfg(void)
{
	struct lpi_buf m = {0}, ev = {0};
	uint8_t fake_model[13] = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13 };

	assert(lpi_build_acd_model_param(&m, 0x4762, AR_ACD_MODEL_ID_SPEECH,
					 fake_model, sizeof(fake_model)) == 0);
	assert((m.len % 8) == 0);
	assert(get_le32(m.data + 0) == 0x4762u);
	assert(get_le32(m.data + 4) == AR_PID_REG_MULTI_SOUND_MODEL);
	assert(get_le32(m.data + 8) == 8 + sizeof(fake_model));
	assert(get_le32(m.data + 16) == AR_ACD_MODEL_ID_SPEECH);
	assert(get_le32(m.data + 20) == sizeof(fake_model));

	assert(lpi_build_acd_event_cfg(&ev, AR_ACD_CTX_SPEECH, 50, 10) == 0);
	assert(ev.len == 28);
	assert(get_le32(ev.data + 16) == AR_ACD_CTX_SPEECH);
	assert(get_le32(ev.data + 20) == 50);

	lpi_buf_free(&m);
	lpi_buf_free(&ev);
}

static void test_parse_acd_events(void)
{
	struct q6apm_lpi_event raw;
	struct lpi_parsed_event ev;

	memset(&raw, 0, sizeof(raw));
	raw.module_iid = 0x4762;
	raw.event_id = AR_EID_ACD_DETECTION;
	raw.payload_size = 24 + 20;
	raw.timestamp_ns = 987654321ULL;
	put_le32(raw.payload + 20, 1);			/* num_contexts = 1 */
	put_le32(raw.payload + 24, AR_ACD_CTX_SPEECH);
	put_le32(raw.payload + 28, 2);			/* detected */
	put_le32(raw.payload + 32, 97);			/* confidence 97% */
	put_le32(raw.payload + 36, 0x11223344);
	put_le32(raw.payload + 40, 0x00000001);

	lpi_parse_event(&raw, &ev);
	assert(ev.is_acd);
	assert(ev.num_contexts == 1);
	assert(ev.contexts[0].context_id == AR_ACD_CTX_SPEECH);
	assert(ev.contexts[0].event_type == 2);
	assert(ev.contexts[0].confidence == 97);
	assert(ev.contexts[0].detect_ts == 0x0000000111223344ULL);
	assert(strcmp(lpi_acd_ctx_name(ev.contexts[0].context_id), "speech") == 0);
	assert(strcmp(lpi_acd_state_name(ev.contexts[0].event_type), "detected") == 0);

	/* Truncated payload must not read out of bounds */
	raw.payload_size = 28;
	lpi_parse_event(&raw, &ev);
	assert(ev.is_acd);
	assert(ev.num_contexts == 0);
}

static void test_config_parser(void)
{
	struct lpi_config cfg;

	lpi_config_init(&cfg);
	assert(lpi_config_parse_line(&cfg, "# comment") == 0);
	assert(lpi_config_parse_line(&cfg, "capture_pcm = plughw:0,4") == 0);
	assert(strcmp(cfg.capture_pcm, "plughw:0,4") == 0);
	assert(lpi_config_parse_line(&cfg, "subgraphs = 0xb0000113, 0xb000007f") == 0);
	assert(cfg.num_subgraphs == 2 && cfg.subgraphs[1] == 0xb000007fu);
	assert(lpi_config_parse_line(&cfg, "mixer = TX3 MODE = ADC_LP") == 0);
	assert(lpi_config_parse_line(&cfg, "mixer = ADC4 Volume = 10") == 0);
	assert(cfg.num_mixers == 2);
	assert(strcmp(cfg.mixers[0].name, "TX3 MODE") == 0);
	assert(strcmp(cfg.mixers[0].value, "ADC_LP") == 0);
	assert(strcmp(cfg.mixers[1].name, "ADC4 Volume") == 0);
	assert(strcmp(cfg.mixers[1].value, "10") == 0);
	assert(lpi_config_parse_line(&cfg, "strip_hwaad = false") == 0);
	assert(!cfg.strip_hwaad);
	assert(lpi_config_parse_line(&cfg, "engine = pdk") == 0);
	assert(cfg.engine == LPI_ENGINE_PDK);
	assert(lpi_config_parse_line(&cfg, "pdk_miid = 0x4b26") == 0);
	assert(cfg.acd_miid == 0x4b26u);
	assert(lpi_config_parse_line(&cfg, "engine = invalid") < 0);
	assert(lpi_config_parse_line(&cfg, "unknown_key = 1") < 0);
}

static void test_pdk_mode(void)
{
	struct lpi_buf p = {0}, evcfg = {0};
	struct q6apm_lpi_event raw;
	struct lpi_parsed_event ev;

	assert(lpi_build_pdk_params(&p, 0x4b26, 1, 50) == 0);
	assert((p.len % 8) == 0);
	assert(get_le32(p.data + 0) == 0x4b26u);
	assert(get_le32(p.data + 4) == AR_PID_DE_MULTI_MODEL_BUF_CFG);

	assert(lpi_build_pdk_event_cfg(&evcfg, 0) == 0);
	assert(evcfg.len == 4);

	memset(&raw, 0, sizeof(raw));
	raw.module_iid = 0x4b26;
	raw.event_id = AR_EID_DE_GENERIC_INFO;
	raw.payload_size = 8;
	raw.timestamp_ns = 12345ULL;
	lpi_parse_event(&raw, &ev);
	assert(ev.is_pdk && ev.pdk_status == 0);

	lpi_buf_free(&p);
	lpi_buf_free(&evcfg);
}

int main(void)
{
	test_filter_acd_cfg_strips_hwaad_and_overrides_ep();
	test_model_and_event_cfg();
	test_parse_acd_events();
	test_config_parser();
	test_pdk_mode();
	puts("test_lpi_gate: all tests passed");
	return 0;
}
