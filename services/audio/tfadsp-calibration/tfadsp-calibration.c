/* SPDX-License-Identifier: MIT */
/*
 * Hands the speaker protection a TFA DSP module runs on the ADSP, through
 * AudioReach, the speakers' factory resistance (Re25), as stock does when it
 * opens the speaker.
 *
 *   tfadsp-calibration [--root DIR] controlCN
 *
 * runs for the sound card whose control device that is, when it is the card
 * the boot tail's tfadsp-calibration.conf names; any other card is left
 * alone. Without the calibration, or on a kernel that drops what the control
 * sets while no graph is open, the module keeps its topology's Re25.
 */
#include "tfadsp.h"

#include <alsa/asoundlib.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>

static const char *root = "";

static int read_file(const char *p, char *buf, size_t cap, size_t *len)
{
	FILE *f = fopen(p, "rb");

	if (!f)
		return -errno;
	*len = fread(buf, 1, cap, f);
	if (ferror(f) || !feof(f)) {
		fclose(f);
		return -EINVAL;
	}
	fclose(f);
	return 0;
}

static int write_params(const char *card, const char *control, const uint8_t *params,
			size_t len)
{
	snd_ctl_elem_id_t *id;
	snd_ctl_t *ctl;
	unsigned int *tlv;
	char dev[64];
	int rc;

	snprintf(dev, sizeof(dev), "hw:%s", card);
	rc = snd_ctl_open(&ctl, dev, 0);
	if (rc < 0)
		return rc;

	/* The TLV: the opcode as its numid, the parameter list as its data. */
	tlv = calloc(1, 8 + len);
	if (!tlv) {
		snd_ctl_close(ctl);
		return -ENOMEM;
	}
	tlv[0] = APM_CMD_SET_CFG;
	tlv[1] = len;
	memcpy(tlv + 2, params, len);

	snd_ctl_elem_id_alloca(&id);
	snd_ctl_elem_id_set_interface(id, SND_CTL_ELEM_IFACE_MIXER);
	snd_ctl_elem_id_set_name(id, control);
	rc = snd_ctl_elem_tlv_write(ctl, id, tlv);

	free(tlv);
	snd_ctl_close(ctl);
	return rc < 0 ? rc : 0;
}

int main(int argc, char **argv)
{
	char p[PATH_MAX], id[64], buf[64];
	unsigned int mohm[TFADSP_MAX_CHANNELS], i;
	uint8_t params[64];
	struct tfadsp_conf conf;
	struct utsname u;
	size_t len, n;
	unsigned int card;
	char end;
	FILE *f;
	int rc;

	if (argc == 4 && !strcmp(argv[1], "--root")) {
		root = argv[2];
		argv += 2;
		argc -= 2;
	}
	if (argc != 2 || sscanf(argv[1], "controlC%u%c", &card, &end) != 1) {
		fprintf(stderr, "usage: tfadsp-calibration [--root DIR] controlCN\n");
		return 2;
	}

	uname(&u);
	snprintf(p, sizeof(p), "%s/usr/lib/modules/%s/tfadsp-calibration.conf", root, u.release);
	f = fopen(p, "r");
	if (!f)
		return 0;
	rc = tfadsp_conf_parse(&conf, f);
	fclose(f);
	if (rc) {
		if (rc > 0)
			fprintf(stderr, "%s: line %d is wrong\n", p, rc);
		else
			fprintf(stderr, "%s: a key is missing\n", p);
		return 1;
	}

	snprintf(p, sizeof(p), "%s/proc/asound/card%u/id", root, card);
	if (read_file(p, id, sizeof(id) - 1, &len))
		return 0;
	id[len] = '\0';
	id[strcspn(id, "\n")] = '\0';
	if (strcmp(id, conf.card))
		return 0;

	snprintf(p, sizeof(p), "%s%s", root, conf.calibration_file);
	rc = read_file(p, buf, sizeof(buf), &len);
	if (rc) {
		fprintf(stderr, "no factory calibration at %s (%s): the topology's Re25 stays\n",
			p, strerror(-rc));
		return 1;
	}
	if (tfadsp_calibration_parse(conf.calibration, buf, len, conf.channels, mohm)) {
		fprintf(stderr, "%s is not %u channels' %s calibration: the topology's Re25 stays\n",
			p, conf.channels, conf.calibration);
		return 1;
	}
	for (i = 0; i < conf.channels; i++) {
		if (mohm[i] < conf.min_mohm || mohm[i] > conf.max_mohm) {
			fprintf(stderr, "channel %u: Re25 %u mohm is out of %u-%u: the topology's Re25 stays\n",
				i, mohm[i], conf.min_mohm, conf.max_mohm);
			return 1;
		}
	}

	n = tfadsp_re25_params(params, sizeof(params), conf.instance, mohm, conf.channels);
	rc = write_params(id, conf.control, params, n);
	if (rc == -ENODEV) {
		fprintf(stderr, "'%s' takes parameters only while the speaker plays on this kernel: the topology's Re25 stays\n",
			conf.control);
		return 1;
	}
	if (rc) {
		fprintf(stderr, "'%s': %s\n", conf.control, snd_strerror(rc));
		return 1;
	}

	printf("Re25");
	for (i = 0; i < conf.channels; i++)
		printf(" %u", mohm[i]);
	printf(" mohm on '%s'\n", conf.control);
	return 0;
}
