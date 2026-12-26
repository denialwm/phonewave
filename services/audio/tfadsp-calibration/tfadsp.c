/* SPDX-License-Identifier: MIT */
#include "tfadsp.h"

#include <ctype.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>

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

static int parse_uint(const char *s, unsigned long max, unsigned long *out)
{
	char *end = NULL;
	unsigned long v;

	if (!*s || *s == '-')
		return -EINVAL;
	errno = 0;
	v = strtoul(s, &end, 0);
	if (errno || *end || v > max)
		return -EINVAL;
	*out = v;
	return 0;
}

static int set_str(char *dst, size_t cap, const char *val)
{
	if (!*val || strlen(val) >= cap)
		return -EINVAL;
	strcpy(dst, val);
	return 0;
}

int tfadsp_conf_parse(struct tfadsp_conf *conf, FILE *f)
{
	char line[512];
	int n = 0;

	memset(conf, 0, sizeof(*conf));
	while (fgets(line, sizeof(line), f)) {
		char *key, *val, *eq;
		unsigned long v;
		int rc;

		n++;
		key = trim(line);
		if (!*key || *key == '#')
			continue;
		eq = strchr(key, '=');
		if (!eq)
			return n;
		*eq = '\0';
		key = trim(key);
		val = trim(eq + 1);

		if (!strcmp(key, "card")) {
			rc = set_str(conf->card, sizeof(conf->card), val);
		} else if (!strcmp(key, "control")) {
			rc = set_str(conf->control, sizeof(conf->control), val);
		} else if (!strcmp(key, "calibration")) {
			rc = set_str(conf->calibration, sizeof(conf->calibration), val);
		} else if (!strcmp(key, "calibration_file")) {
			rc = *val == '/' ? set_str(conf->calibration_file,
						   sizeof(conf->calibration_file), val) : -EINVAL;
		} else if (!strcmp(key, "instance")) {
			rc = parse_uint(val, UINT32_MAX, &v);
			conf->instance = v;
		} else if (!strcmp(key, "channels")) {
			rc = parse_uint(val, TFADSP_MAX_CHANNELS, &v);
			conf->channels = v;
			if (!rc && !v)
				rc = -EINVAL;
		} else if (!strcmp(key, "min_mohm")) {
			rc = parse_uint(val, 100000, &v);
			conf->min_mohm = v;
		} else if (!strcmp(key, "max_mohm")) {
			rc = parse_uint(val, 100000, &v);
			conf->max_mohm = v;
		} else {
			rc = -EINVAL;
		}
		if (rc)
			return n;
	}

	if (!*conf->card || !*conf->control || !conf->instance || !*conf->calibration ||
	    !*conf->calibration_file || !conf->channels || !conf->max_mohm ||
	    conf->min_mohm > conf->max_mohm)
		return -1;
	return 0;
}

/*
 * oplus: OPLUS's media/tfa_cali.bin on persist, a right-aligned decimal field
 * of ten characters per channel, in milliohm.
 */
static int parse_oplus(const char *buf, size_t len, unsigned int channels, unsigned int *mohm)
{
	unsigned int i;

	if (len != 10 * channels)
		return -EINVAL;
	for (i = 0; i < channels; i++) {
		char field[11], *s;
		size_t n;

		memcpy(field, buf + 10 * i, 10);
		field[10] = '\0';
		s = trim(field);
		n = strlen(s);
		if (!n || n > 6 || strspn(s, "0123456789") != n)
			return -EINVAL;
		mohm[i] = strtoul(s, NULL, 10);
	}
	return 0;
}

int tfadsp_calibration_parse(const char *format, const char *buf, size_t len,
			     unsigned int channels, unsigned int *mohm)
{
	if (!channels || channels > TFADSP_MAX_CHANNELS)
		return -EINVAL;
	if (!strcmp(format, "oplus"))
		return parse_oplus(buf, len, channels, mohm);
	return -EINVAL;
}

static void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = v;
	p[1] = v >> 8;
	p[2] = v >> 16;
	p[3] = v >> 24;
}

size_t tfadsp_re25_params(uint8_t *out, size_t cap, uint32_t iid,
			  const unsigned int *mohm, unsigned int channels)
{
	/* SET_RE25C: 00 81 05, then each channel's ohm in Q8.16, big endian */
	size_t msg = 3 + 3 * channels;
	size_t size = (msg + 3) & ~(size_t)3;
	size_t total = 16 + ((size + 7) & ~(size_t)7);
	uint8_t *d = out + 16;
	unsigned int i;

	if (!channels || channels > TFADSP_MAX_CHANNELS || cap < total)
		return 0;

	memset(out, 0, total);
	put_le32(out, iid);
	put_le32(out + 4, TFADSP_PID_COMMAND);
	put_le32(out + 8, size);
	d[0] = 0x00;
	d[1] = 0x81;
	d[2] = 0x05;
	for (i = 0; i < channels; i++) {
		uint32_t q = (uint32_t)(((uint64_t)mohm[i] << 16) / 1000);

		d[3 + 3 * i] = q >> 16;
		d[4 + 3 * i] = q >> 8;
		d[5 + 3 * i] = q;
	}
	return total;
}
