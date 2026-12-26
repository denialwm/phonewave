/* SPDX-License-Identifier: MIT */
#ifndef TFADSP_H
#define TFADSP_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#define TFADSP_MAX_CHANNELS 4

/* APM_CMD_SET_CFG, the opcode a module parameter control's TLV carries */
#define APM_CMD_SET_CFG 0x01001006
/* The TFA DSP module's command parameter */
#define TFADSP_PID_COMMAND 0x1800B921

struct tfadsp_conf {
	char card[32];		/* the card's id, /proc/asound/cardN/id */
	char control[64];	/* the module parameter control */
	uint32_t instance;	/* the module's instance ID */
	char calibration[16];	/* the calibration file's format */
	char calibration_file[256];
	unsigned int channels;
	unsigned int min_mohm, max_mohm;
};

/*
 * Reads a conf, "key = value" lines, '#' comments. Returns 0, or the number
 * of the line that is wrong, or -1 when a key is missing.
 */
int tfadsp_conf_parse(struct tfadsp_conf *conf, FILE *f);

/*
 * The factory resistance of each channel, in milliohm, from a calibration
 * file of the format @format. Returns 0 or -EINVAL.
 */
int tfadsp_calibration_parse(const char *format, const char *buf, size_t len,
			     unsigned int channels, unsigned int *mohm);

/*
 * The parameter list that hands module instance @iid the factory resistance
 * of each channel: its command parameter carrying SET_RE25C. Returns the
 * bytes written to @out, or 0 when @cap is too small.
 */
size_t tfadsp_re25_params(uint8_t *out, size_t cap, uint32_t iid,
			  const unsigned int *mohm, unsigned int channels);

#endif
