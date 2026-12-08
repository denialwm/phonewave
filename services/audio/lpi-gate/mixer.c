/* SPDX-License-Identifier: MIT */
#include "mixer.h"

#include <alsa/asoundlib.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int set_one_ctl(snd_ctl_t *ctl, const char *name, const char *val_str)
{
	snd_ctl_elem_id_t *id;
	snd_ctl_elem_info_t *info;
	snd_ctl_elem_value_t *val;
	snd_ctl_elem_type_t type;
	unsigned int count, i;
	int ret;

	snd_ctl_elem_id_alloca(&id);
	snd_ctl_elem_info_alloca(&info);
	snd_ctl_elem_value_alloca(&val);

	snd_ctl_elem_id_set_interface(id, SND_CTL_ELEM_IFACE_MIXER);
	snd_ctl_elem_id_set_name(id, name);
	snd_ctl_elem_info_set_id(info, id);

	ret = snd_ctl_elem_info(ctl, info);
	if (ret < 0) {
		fprintf(stderr, "lpi-gate: mixer control '%s' not found: %s\n",
			name, snd_strerror(ret));
		return ret;
	}

	snd_ctl_elem_value_set_id(val, id);
	type = snd_ctl_elem_info_get_type(info);
	count = snd_ctl_elem_info_get_count(info);

	if (type == SND_CTL_ELEM_TYPE_ENUMERATED) {
		unsigned int items = snd_ctl_elem_info_get_items(info);
		unsigned int idx;
		bool matched = false;

		for (idx = 0; idx < items; idx++) {
			snd_ctl_elem_info_set_item(info, idx);
			if (snd_ctl_elem_info(ctl, info) < 0)
				continue;
			if (!strcmp(snd_ctl_elem_info_get_item_name(info), val_str)) {
				for (i = 0; i < count; i++)
					snd_ctl_elem_value_set_enumerated(val, i, idx);
				matched = true;
				break;
			}
		}
		if (!matched) {
			fprintf(stderr, "lpi-gate: mixer '%s' has no enum item '%s'\n",
				name, val_str);
			return -EINVAL;
		}
	} else if (type == SND_CTL_ELEM_TYPE_BOOLEAN) {
		long b = (!strcmp(val_str, "1") || !strcmp(val_str, "on") ||
			  !strcmp(val_str, "true")) ? 1 : 0;
		for (i = 0; i < count; i++)
			snd_ctl_elem_value_set_boolean(val, i, b);
	} else if (type == SND_CTL_ELEM_TYPE_INTEGER) {
		char *end = NULL;
		long v = strtol(val_str, &end, 0);

		if (!end || *end != '\0') {
			fprintf(stderr, "lpi-gate: invalid integer '%s' for '%s'\n",
				val_str, name);
			return -EINVAL;
		}
		for (i = 0; i < count; i++)
			snd_ctl_elem_value_set_integer(val, i, v);
	} else {
		fprintf(stderr, "lpi-gate: unsupported mixer type for '%s'\n", name);
		return -ENOTSUP;
	}

	ret = snd_ctl_elem_write(ctl, val);
	if (ret < 0)
		fprintf(stderr, "lpi-gate: failed to write mixer '%s'='%s': %s\n",
			name, val_str, snd_strerror(ret));
	return ret;
}

int lpi_mixer_apply(const struct lpi_config *cfg)
{
	snd_ctl_t *ctl = NULL;
	size_t i;
	int ret;

	if (!cfg->num_mixers)
		return 0;

	ret = snd_ctl_open(&ctl, cfg->card, 0);
	if (ret < 0) {
		fprintf(stderr, "lpi-gate: snd_ctl_open(%s) failed: %s\n",
			cfg->card, snd_strerror(ret));
		return ret;
	}

	for (i = 0; i < cfg->num_mixers; i++) {
		ret = set_one_ctl(ctl, cfg->mixers[i].name, cfg->mixers[i].value);
		if (ret < 0)
			break;
	}

	snd_ctl_close(ctl);
	return ret;
}
