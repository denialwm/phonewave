/* SPDX-License-Identifier: MIT */
#include "config.h"
#include "audioreach.h"

#include <ctype.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void lpi_config_init(struct lpi_config *cfg)
{
	memset(cfg, 0, sizeof(*cfg));
	snprintf(cfg->device, sizeof(cfg->device), "/dev/q6apm-lpi");
	snprintf(cfg->card, sizeof(cfg->card), "hw:0");
	snprintf(cfg->socket_path, sizeof(cfg->socket_path),
		 "/run/lpi-gate/control.sock");
	cfg->sample_rate = 16000;
	cfg->channels = 1;
	cfg->model_id = AR_ACD_MODEL_ID_SPEECH;
	cfg->context_id = AR_ACD_CTX_SPEECH;
	cfg->confidence = 50;
	cfg->step = 10;
	cfg->strip_hwaad = true;
}

static char *trim(char *s)
{
	char *end;

	while (*s && isspace((unsigned char)*s))
		s++;
	end = s + strlen(s);
	while (end > s && isspace((unsigned char)end[-1]))
		*--end = '\0';
	return s;
}

static int parse_u32(const char *s, uint32_t *out)
{
	char *end = NULL;
	unsigned long v;

	if (!*s)
		return -EINVAL;
	errno = 0;
	v = strtoul(s, &end, 0);
	if (errno || !end || *end != '\0' || v > UINT32_MAX)
		return -EINVAL;
	*out = (uint32_t)v;
	return 0;
}

static int parse_bool(const char *s, bool *out)
{
	if (!strcmp(s, "1") || !strcmp(s, "true") || !strcmp(s, "yes")) {
		*out = true;
		return 0;
	}
	if (!strcmp(s, "0") || !strcmp(s, "false") || !strcmp(s, "no")) {
		*out = false;
		return 0;
	}
	return -EINVAL;
}

static int parse_subgraphs(struct lpi_config *cfg, const char *val)
{
	char buf[256];
	char *p, *tok;
	uint32_t n = 0;

	if (strlen(val) >= sizeof(buf))
		return -EINVAL;
	strcpy(buf, val);

	p = buf;
	while ((tok = strsep(&p, ",")) != NULL) {
		uint32_t id;

		tok = trim(tok);
		if (!*tok)
			continue;
		if (n >= Q6APM_LPI_MAX_SUBGRAPHS)
			return -E2BIG;
		if (parse_u32(tok, &id) || !id)
			return -EINVAL;
		cfg->subgraphs[n++] = id;
	}
	if (!n)
		return -EINVAL;
	cfg->num_subgraphs = n;
	return 0;
}

static int copy_str(char *dst, size_t dst_sz, const char *src)
{
	if (strlen(src) >= dst_sz)
		return -ENAMETOOLONG;
	strcpy(dst, src);
	return 0;
}

int lpi_config_parse_line(struct lpi_config *cfg, const char *line)
{
	char buf[512];
	char *s, *eq, *k, *v;

	if (strlen(line) >= sizeof(buf))
		return -ENAMETOOLONG;
	strcpy(buf, line);

	s = trim(buf);
	if (!*s || *s == '#' || *s == ';')
		return 0;

	eq = strchr(s, '=');
	if (!eq)
		return -EINVAL;
	*eq = '\0';
	k = trim(s);
	v = trim(eq + 1);

	if (!strcmp(k, "engine")) {
		if (!strcmp(v, "acd")) {
			cfg->engine = LPI_ENGINE_ACD;
			return 0;
		}
		if (!strcmp(v, "pdk")) {
			cfg->engine = LPI_ENGINE_PDK;
			return 0;
		}
		return -EINVAL;
	}
	if (!strcmp(k, "device"))
		return copy_str(cfg->device, sizeof(cfg->device), v);
	if (!strcmp(k, "card"))
		return copy_str(cfg->card, sizeof(cfg->card), v);
	if (!strcmp(k, "capture_pcm"))
		return copy_str(cfg->capture_pcm, sizeof(cfg->capture_pcm), v);
	if (!strcmp(k, "socket"))
		return copy_str(cfg->socket_path, sizeof(cfg->socket_path), v);
	if (!strcmp(k, "graph_open"))
		return copy_str(cfg->graph_open_path, sizeof(cfg->graph_open_path), v);
	if (!strcmp(k, "graph_cfg"))
		return copy_str(cfg->graph_cfg_path, sizeof(cfg->graph_cfg_path), v);
	if (!strcmp(k, "model"))
		return copy_str(cfg->model_path, sizeof(cfg->model_path), v);
	if (!strcmp(k, "on_trigger"))
		return copy_str(cfg->on_trigger, sizeof(cfg->on_trigger), v);
	if (!strcmp(k, "sample_rate"))
		return parse_u32(v, &cfg->sample_rate);
	if (!strcmp(k, "channels"))
		return parse_u32(v, &cfg->channels);
	if (!strcmp(k, "subgraphs"))
		return parse_subgraphs(cfg, v);
	if (!strcmp(k, "codec_dma_miid"))
		return parse_u32(v, &cfg->codec_dma_miid);
	if (!strcmp(k, "acd_miid") || !strcmp(k, "pdk_miid"))
		return parse_u32(v, &cfg->acd_miid);
	if (!strcmp(k, "model_id"))
		return parse_u32(v, &cfg->model_id);
	if (!strcmp(k, "context_id"))
		return parse_u32(v, &cfg->context_id);
	if (!strcmp(k, "confidence"))
		return parse_u32(v, &cfg->confidence);
	if (!strcmp(k, "step"))
		return parse_u32(v, &cfg->step);
	if (!strcmp(k, "strip_hwaad"))
		return parse_bool(v, &cfg->strip_hwaad);
	if (!strcmp(k, "mixer")) {
		char *meq = strchr(v, '=');
		char *mn, *mv;
		struct lpi_mixer_kv *kv;

		if (!meq)
			return -EINVAL;
		if (cfg->num_mixers >= LPI_MAX_MIXERS)
			return -E2BIG;
		*meq = '\0';
		mn = trim(v);
		mv = trim(meq + 1);
		if (!*mn || !*mv)
			return -EINVAL;
		kv = &cfg->mixers[cfg->num_mixers];
		if (copy_str(kv->name, sizeof(kv->name), mn) ||
		    copy_str(kv->value, sizeof(kv->value), mv))
			return -ENAMETOOLONG;
		cfg->num_mixers++;
		return 0;
	}
	return -EINVAL;
}

int lpi_config_load_file(struct lpi_config *cfg, const char *path)
{
	FILE *f;
	char line[512];
	int lineno = 0;

	f = fopen(path, "r");
	if (!f)
		return -errno;

	while (fgets(line, sizeof(line), f)) {
		int ret;

		lineno++;
		ret = lpi_config_parse_line(cfg, line);
		if (ret) {
			fprintf(stderr, "lpi-gate: %s:%d: invalid config line (%d)\n",
				path, lineno, ret);
			fclose(f);
			return ret;
		}
	}
	fclose(f);
	return 0;
}
