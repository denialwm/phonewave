/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Minimal isolated-UID Gatekeeper helper used only by keymint-selftest so
 * tests never touch the user's real GATEKEEPER_NATIVE_UID (941003) credential
 * or failure counter. */
#ifndef PHONEWAVE_KEYMINT_SELFTEST_GK_H
#define PHONEWAVE_KEYMINT_SELFTEST_GK_H

#include "keymint-backend.h"
#include <stddef.h>
#include <stdint.h>

#define SELFTEST_GK_HANDLE_MAX	4096u

struct selftest_gk;

int selftest_gk_open(struct selftest_gk **gk);
void selftest_gk_close(struct selftest_gk *gk);

int selftest_gk_enroll(struct selftest_gk *gk, uint32_t uid, const char *pin,
	uint8_t handle[SELFTEST_GK_HANDLE_MAX], size_t *handle_size,
	uint64_t *sid);

int selftest_gk_verify(struct selftest_gk *gk, uint32_t uid,
	const uint8_t *handle, size_t handle_size, uint64_t challenge,
	const char *pin, uint8_t token[KEYMINT_HAT_SIZE], uint32_t *retry_ms);

#endif
