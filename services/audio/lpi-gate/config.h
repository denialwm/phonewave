/* SPDX-License-Identifier: MIT */
#ifndef LPI_GATE_CONFIG_H
#define LPI_GATE_CONFIG_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sound/q6apm-lpi.h>

#define LPI_MAX_MIXERS 32

struct lpi_mixer_kv {
	char name[96];
	char value[64];
};

enum lpi_engine_mode {
	LPI_ENGINE_ACD = 0,
	LPI_ENGINE_PDK = 1,
};

struct lpi_config {
	enum lpi_engine_mode engine;
	char device[128];
	char card[64];
	char capture_pcm[64];
	char socket_path[128];
	char graph_open_path[256];
	char graph_cfg_path[256];
	char model_path[256];
	char on_trigger[256];
	uint32_t sample_rate;
	uint32_t channels;
	uint32_t subgraphs[Q6APM_LPI_MAX_SUBGRAPHS];
	uint32_t num_subgraphs;
	uint32_t codec_dma_miid;
	uint32_t acd_miid;
	uint32_t model_id;
	uint32_t context_id;
	uint32_t confidence;
	uint32_t step;
	bool strip_hwaad;
	struct lpi_mixer_kv mixers[LPI_MAX_MIXERS];
	size_t num_mixers;
};

void lpi_config_init(struct lpi_config *cfg);
int lpi_config_parse_line(struct lpi_config *cfg, const char *line);
int lpi_config_load_file(struct lpi_config *cfg, const char *path);

#endif /* LPI_GATE_CONFIG_H */
