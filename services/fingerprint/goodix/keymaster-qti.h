/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The older Qualcomm keymaster64 dialect, as on the Edge 40 Pro (rtwo):
 * numbered commands with integer-keyed CBOR maps, where the OneKeyMint
 * dialect of keymaster-shared-secret.h and gatekeeper.c is not spoken. */
#ifndef KEYMASTER_QTI_H
#define KEYMASTER_QTI_H
#include "keymaster-shared-secret.h"
#include <stddef.h>
#include <stdint.h>

#define KEYMASTER_QTI_HAT_SIZE 69u

static inline void keymaster_qti_clear(void *memory, size_t size)
{
    volatile uint8_t *p = (volatile uint8_t *)memory;
    while (size--) *p++ = 0;
}

/* The boot-time HMAC agreement with this TEE as the only participant. It
 * keys the authentication tokens: run it before Gatekeeper and before a
 * fingerprint app fetches its token key. Repeating it is harmless. */
int keymaster_qti_shared_secret(keymaster_exchange_fn exchange, void *context);

/* First enrollment: current and password NULL. A change needs both. The
 * handle carries the secure user ID little-endian at bytes 1..8. Returns 0,
 * -EACCES for a rejected password (service status -30), -EAGAIN while the
 * TEE throttles attempts (service status: the milliseconds left), otherwise
 * a negative errno. */
int keymaster_qti_gatekeeper_enroll(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const uint8_t *current, size_t current_size, const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    uint8_t *handle, size_t *handle_size, int32_t *service_status);

/* A signed hw_auth_token_t, in its 69-byte wire form, for the challenge. */
int keymaster_qti_gatekeeper_verify(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const uint8_t *handle, size_t handle_size, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[KEYMASTER_QTI_HAT_SIZE], int32_t *service_status);
#endif
