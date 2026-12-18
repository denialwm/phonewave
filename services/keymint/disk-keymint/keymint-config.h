/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Load KeyMint boot configuration (OS version, patch levels, and optional
 * device identity strings) from the boot tail's keymint.conf, falling back
 * to the read-only stock vendor build.prop when present. */
#ifndef PHONEWAVE_KEYMINT_CONFIG_H
#define PHONEWAVE_KEYMINT_CONFIG_H

#include "keymint-backend.h"

/* Parse key=value lines (# comments) from a tail keymint.conf buffer. */
int keymint_config_parse_conf(const char *text, struct keymint_boot_config *cfg);

/* Fill unset fields of cfg from an Android vendor build.prop buffer. */
int keymint_config_parse_build_prop(const char *text,
	struct keymint_boot_config *cfg);

/* Load cfg from /usr/lib/modules/<uname -r>/keymint.conf (if present) and
 * /run/stock-firmware/vendor/build.prop (if present). Fails if required
 * version fields (os_version, os_patchlevel, vendor_patchlevel) are missing. */
int keymint_config_load(struct keymint_boot_config *cfg);

#endif
