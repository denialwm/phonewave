/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Oneshot boot setup for a KeyMint backend (keymint-backend.h).
 * Configures OS/patch levels from the tail's keymint.conf or stock vendor
 * build.prop (except where KEYMINT_NO_BOOT_CONFIG: the backend leaves them
 * to Android), queries HAL info, and ensures the shared auth-token HMAC key
 * is ready. Idempotent across restarts. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "keymint-config.h"

#include <stdio.h>
#include <string.h>

int main(void)
{
	struct keymint_boot_config cfg = { 0 };
	int ret = 0;
#ifndef KEYMINT_NO_BOOT_CONFIG
	ret = keymint_config_load(&cfg);
	if (ret) {
		fprintf(stderr, "keymint-setup: failed to load boot config: %s\n",
			strerror(-ret));
		return 1;
	}
#endif

	struct keymint_backend *km = NULL;
	ret = keymint_backend_open(&km);
	if (ret) {
		fprintf(stderr, "keymint-setup: open backend failed: %s\n",
			strerror(-ret));
		return 1;
	}

	struct keymint_hw_info info = { 0 };
	struct keymint_result res = { 0 };
	ret = keymint_backend_setup(km, &cfg, &info, &res);
	keymint_backend_close(km);
	if (ret) {
		fprintf(stderr,
			"keymint-setup: setup failed at '%s': %s (exchange=%d, km=%d)\n",
			res.stage ? res.stage : "?", strerror(-ret),
			res.exchange_status, res.km_error);
		return 1;
	}

#ifdef KEYMINT_NO_BOOT_CONFIG
	printf("KeyMint v%u (%s / %s): shared HMAC ready; OS levels left to Android\n",
	       info.version,
	       info.author[0] ? info.author : "unknown",
	       info.name[0] ? info.name : "unknown");
#else
	printf("KeyMint v%u (%s / %s): configured OS %u, patch %u, vendor %u, boot %u; shared HMAC ready\n",
	       info.version,
	       info.author[0] ? info.author : "unknown",
	       info.name[0] ? info.name : "unknown",
	       cfg.os_version, cfg.os_patchlevel,
	       cfg.vendor_patchlevel, cfg.boot_patchlevel);
#endif
	return 0;
}
