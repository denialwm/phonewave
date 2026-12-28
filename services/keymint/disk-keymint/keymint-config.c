/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Boot version and device identity loader for KeyMint backends. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-config.h"

#include <ctype.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>

static int parse_u32(const char *s, uint32_t *out)
{
	if (!s || !*s)
		return -EINVAL;
	for (const char *p = s; *p; p++) {
		if (!isdigit((unsigned char)*p))
			return -EINVAL;
	}
	errno = 0;
	char *end = NULL;
	unsigned long v = strtoul(s, &end, 10);
	if (errno || !end || *end || v > UINT32_MAX)
		return -EINVAL;
	*out = (uint32_t)v;
	return 0;
}

static void copy_prop(char dst[KEYMINT_PROP_MAX + 1], const char *src)
{
	size_t n = strnlen(src, KEYMINT_PROP_MAX);
	memcpy(dst, src, n);
	dst[n] = '\0';
}

/* Android ro.vendor.build.version.release (e.g. "14" or "14.1.2") -> AABBCC. */
static int parse_os_release(const char *s, uint32_t *out)
{
	unsigned int parts[3] = { 0, 0, 0 };
	size_t idx = 0;
	const char *p = s;

	if (!s || !isdigit((unsigned char)*s))
		return -EINVAL;

	while (*p && idx < 3) {
		if (!isdigit((unsigned char)*p))
			return -EINVAL;
		unsigned long v = 0;
		while (isdigit((unsigned char)*p)) {
			v = v * 10u + (unsigned long)(*p - '0');
			if (v > 99u)
				return -EINVAL;
			p++;
		}
		parts[idx++] = (unsigned int)v;
		if (*p == '.') {
			p++;
			if (!*p)
				return -EINVAL;
		} else if (*p) {
			return -EINVAL;
		}
	}
	if (*p)
		return -EINVAL;

	*out = parts[0] * 10000u + parts[1] * 100u + parts[2];
	return *out ? 0 : -EINVAL;
}

/* Android YYYY-MM-DD security patch -> YYYYMM and YYYYMMDD. */
static int parse_patch_date(const char *s, uint32_t *yyyymm, uint32_t *yyyymmdd)
{
	if (!s || strlen(s) != 10 || s[4] != '-' || s[7] != '-')
		return -EINVAL;
	for (size_t i = 0; i < 10; i++) {
		if (i == 4 || i == 7)
			continue;
		if (!isdigit((unsigned char)s[i]))
			return -EINVAL;
	}
	uint32_t y = (uint32_t)(s[0] - '0') * 1000u + (uint32_t)(s[1] - '0') * 100u +
		     (uint32_t)(s[2] - '0') * 10u + (uint32_t)(s[3] - '0');
	uint32_t m = (uint32_t)(s[5] - '0') * 10u + (uint32_t)(s[6] - '0');
	uint32_t d = (uint32_t)(s[8] - '0') * 10u + (uint32_t)(s[9] - '0');
	if (y < 2015u || y > 2099u || m < 1u || m > 12u || d < 1u || d > 31u)
		return -EINVAL;
	*yyyymm = y * 100u + m;
	*yyyymmdd = y * 10000u + m * 100u + d;
	return 0;
}

static char *trim_ws(char *s)
{
	while (*s == ' ' || *s == '\t' || *s == '\r')
		s++;
	size_t n = strlen(s);
	while (n && (s[n - 1] == ' ' || s[n - 1] == '\t' || s[n - 1] == '\r'))
		s[--n] = '\0';
	return s;
}

int keymint_config_parse_conf(const char *text, struct keymint_boot_config *cfg)
{
	if (!text || !cfg)
		return -EINVAL;

	const char *cur = text;
	while (*cur) {
		const char *nl = strchr(cur, '\n');
		size_t len = nl ? (size_t)(nl - cur) : strlen(cur);
		char line[256];
		if (len >= sizeof(line))
			return -EINVAL;
		memcpy(line, cur, len);
		line[len] = '\0';
		cur = nl ? nl + 1 : cur + len;

		char *hash = strchr(line, '#');
		if (hash)
			*hash = '\0';
		char *k = trim_ws(line);
		if (!*k)
			continue;
		char *eq = strchr(k, '=');
		if (!eq)
			return -EINVAL;
		*eq = '\0';
		k = trim_ws(k);
		char *v = trim_ws(eq + 1);

		if (!strcmp(k, "os_version")) {
			if (parse_u32(v, &cfg->os_version))
				return -EINVAL;
		} else if (!strcmp(k, "os_patchlevel")) {
			if (parse_u32(v, &cfg->os_patchlevel))
				return -EINVAL;
		} else if (!strcmp(k, "vendor_patchlevel")) {
			if (parse_u32(v, &cfg->vendor_patchlevel))
				return -EINVAL;
		} else if (!strcmp(k, "boot_patchlevel")) {
			if (parse_u32(v, &cfg->boot_patchlevel))
				return -EINVAL;
		} else if (!strcmp(k, "os_patchlevel_yyyymm")) {
			uint32_t on = 0;
			if (parse_u32(v, &on) || on > 1u)
				return -EINVAL;
			cfg->os_patchlevel_yyyymm = on;
		} else if (!strcmp(k, "brand")) {
			copy_prop(cfg->brand, v);
		} else if (!strcmp(k, "manufacturer")) {
			copy_prop(cfg->manufacturer, v);
		} else if (!strcmp(k, "model")) {
			copy_prop(cfg->model, v);
		} else if (!strcmp(k, "device")) {
			copy_prop(cfg->device, v);
		} else {
			return -EINVAL;
		}
	}
	return 0;
}

int keymint_config_parse_build_prop(const char *text,
	struct keymint_boot_config *cfg)
{
	if (!text || !cfg)
		return -EINVAL;

	/* Last occurrence in build.prop wins, matching Android property loading,
	 * while preserving any field already populated by keymint.conf. */
	struct keymint_boot_config prop = { 0 };
	const char *cur = text;
	while (*cur) {
		const char *nl = strchr(cur, '\n');
		size_t len = nl ? (size_t)(nl - cur) : strlen(cur);
		cur = nl ? nl + 1 : cur + len;
		if (len >= 512)
			continue;

		char line[512];
		memcpy(line, nl ? nl - len : cur - len, len);
		line[len] = '\0';

		char *k = trim_ws(line);
		if (!*k || *k == '#')
			continue;
		char *eq = strchr(k, '=');
		if (!eq)
			continue;
		*eq = '\0';
		k = trim_ws(k);
		char *v = trim_ws(eq + 1);

		if (!strcmp(k, "ro.vendor.build.version.release")) {
			uint32_t ver = 0;
			if (!parse_os_release(v, &ver))
				prop.os_version = ver;
		} else if (!strcmp(k, "ro.vendor.build.security_patch")) {
			uint32_t ym = 0, ymd = 0;
			if (!parse_patch_date(v, &ym, &ymd)) {
				prop.os_patchlevel = ym;
				prop.vendor_patchlevel = ymd;
				prop.boot_patchlevel = (ym * 100u) | 1u;
			}
		} else if (!strcmp(k, "ro.product.vendor.brand")) {
			copy_prop(prop.brand, v);
		} else if (!strcmp(k, "ro.product.vendor.manufacturer")) {
			copy_prop(prop.manufacturer, v);
		} else if (!strcmp(k, "ro.product.vendor.model")) {
			copy_prop(prop.model, v);
		} else if (!strcmp(k, "ro.product.vendor.device")) {
			copy_prop(prop.device, v);
		}
	}

	if (!cfg->os_version)
		cfg->os_version = prop.os_version;
	if (!cfg->os_patchlevel)
		cfg->os_patchlevel = prop.os_patchlevel;
	if (!cfg->vendor_patchlevel)
		cfg->vendor_patchlevel = prop.vendor_patchlevel;
	if (!cfg->boot_patchlevel)
		cfg->boot_patchlevel = prop.boot_patchlevel ?
				       prop.boot_patchlevel :
				       (cfg->os_patchlevel ? (cfg->os_patchlevel * 100u) | 1u : 0u);
	if (!cfg->brand[0])
		copy_prop(cfg->brand, prop.brand);
	if (!cfg->manufacturer[0])
		copy_prop(cfg->manufacturer, prop.manufacturer);
	if (!cfg->model[0])
		copy_prop(cfg->model, prop.model);
	if (!cfg->device[0])
		copy_prop(cfg->device, prop.device);
	return 0;
}

static int read_small_file(const char *path, char **out)
{
	FILE *f = fopen(path, "re");
	if (!f)
		return -errno;
	size_t cap = 4096, len = 0;
	char *buf = malloc(cap);
	if (!buf) {
		fclose(f);
		return -ENOMEM;
	}
	for (;;) {
		if (cap - len < 1024) {
			if (cap >= 256 * 1024) {
				free(buf);
				fclose(f);
				return -EFBIG;
			}
			cap *= 2;
			char *nb = realloc(buf, cap);
			if (!nb) {
				free(buf);
				fclose(f);
				return -ENOMEM;
			}
			buf = nb;
		}
		size_t n = fread(buf + len, 1, cap - len - 1, f);
		len += n;
		if (n == 0) {
			if (ferror(f)) {
				free(buf);
				fclose(f);
				return -EIO;
			}
			break;
		}
	}
	buf[len] = '\0';
	fclose(f);
	*out = buf;
	return 0;
}

int keymint_config_load(struct keymint_boot_config *cfg)
{
	if (!cfg)
		return -EINVAL;
	memset(cfg, 0, sizeof(*cfg));

	struct utsname u;
	if (uname(&u) == 0) {
		char path[512];
		snprintf(path, sizeof(path), "/usr/lib/modules/%s/keymint.conf",
			 u.release);
		char *text = NULL;
		int ret = read_small_file(path, &text);
		if (ret == 0) {
			ret = keymint_config_parse_conf(text, cfg);
			free(text);
			if (ret)
				return ret;
		} else if (ret != -ENOENT) {
			return ret;
		} else {
			ret = read_small_file("/etc/phonewave/keymint.conf", &text);
			if (ret == 0) {
				ret = keymint_config_parse_conf(text, cfg);
				free(text);
				if (ret)
					return ret;
			} else if (ret != -ENOENT) {
				return ret;
			}
		}
	}

	char *prop_text = NULL;
	int ret = read_small_file("/run/stock-firmware/vendor/build.prop", &prop_text);
	if (ret == 0) {
		ret = keymint_config_parse_build_prop(prop_text, cfg);
		free(prop_text);
		if (ret)
			return ret;
	} else if (ret != -ENOENT) {
		return ret;
	}

	if (!cfg->boot_patchlevel && cfg->os_patchlevel)
		cfg->boot_patchlevel = (cfg->os_patchlevel * 100u) | 1u;

	if (!cfg->os_version || !cfg->os_patchlevel || !cfg->vendor_patchlevel)
		return -ENOENT;
	return 0;
}
