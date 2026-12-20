/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef GOODIX_GATEKEEPER_H
#define GOODIX_GATEKEEPER_H

#include "keymaster-shared-secret.h"
#include "../gatekeeper/gatekeeper-backend.h"

/* Borrow keymaster64 using the real caller identity, then complete the native
 * shared-secret setup before calling these operations. Serialize credential
 * changes and durably save a successful replacement handle before reporting
 * success to the user. No delete/reset/empty-password operation is exposed.
 *
 * First enrollment: current=NULL, password=NULL, password_size=0; caller must
 * establish that this is a new native identity, never reset an existing one.
 * PIN change: current plus its current password are mandatory. A failed change
 * leaves current untouched. Output must not alias current. On failure output
 * is cleared (except an invalid aliased output, which preserves current).
 *
 * Return 0 on success; -EAGAIN with retry_ms for secure throttling, -EACCES for
 * rejected credentials, otherwise a negative errno. Never retry automatically.
 * No buffers are logged. Caller owns and must erase its own password copies. */
int gatekeeper_enroll(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const struct gatekeeper_credential *current,
    const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result);

/* challenge may be zero for PIN-only verification. For Goodix, pass the exact
 * fresh challenge while retaining the same fingerprint session. Success returns
 * the unchanged 69-byte signed token. Its version, challenge, secure user ID,
 * password authenticator type and MAC length are checked; only the trusted
 * consumer can validate its MAC. Any failure clears all token bytes. */
int gatekeeper_verify(keymaster_exchange_fn exchange, void *context,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result);

/* Only for keymint-selftest: the same operations on an isolated test uid,
 * never GATEKEEPER_NATIVE_UID, so a test never touches the user's PIN
 * record or its failure counter. */
int gatekeeper_test_enroll(keymaster_exchange_fn exchange, void *context, uint32_t uid,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result);
int gatekeeper_test_verify(keymaster_exchange_fn exchange, void *context,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result);

#endif
