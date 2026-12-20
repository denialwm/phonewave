/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* What the Gatekeeper worker needs from a TEE's Gatekeeper. One backend is
 * linked into each worker: goodix/gatekeeper-qcomtee.c for the Qualcomm TEE,
 * gatekeeper-trusty.c for Trusty. */
#ifndef PHONEWAVE_GATEKEEPER_BACKEND_H
#define PHONEWAVE_GATEKEEPER_BACKEND_H

#include <stddef.h>
#include <stdint.h>

#define GATEKEEPER_NATIVE_UID 941003u
#define GATEKEEPER_PASSWORD_MAX 1024u
#define GATEKEEPER_HANDLE_MAX 4096u
#define GATEKEEPER_HAT_SIZE 69u
#define GATEKEEPER_REQUEST_MAX 16384u

/* The Android user identifier below is a credential namespace, NOT a caller
 * UID or a secure user ID. Keep this native namespace separate from Android.
 * Persist uid, secure_user_id and the exact handle together; never the PIN.
 * All sizes are byte counts. Passwords are opaque bytes without a terminator;
 * PIN policy/derivation belongs to the caller and must be stable across calls. */
struct gatekeeper_credential {
    uint32_t uid;
    uint64_t secure_user_id;
    size_t handle_size;
    uint8_t handle[GATEKEEPER_HANDLE_MAX];
};

struct gatekeeper_result {
    int exchange_status;
    int32_t service_status;
    uint32_t retry_ms;
    /* Non-secret decoder diagnostics: locations/types only, never values. */
    const char *stage;
    size_t reply_size, parse_offset;
    unsigned parse_major;
};

static inline void gatekeeper_clear(void *memory, size_t size)
{
    volatile uint8_t *p = (volatile uint8_t *)memory;
    while (size--) *p++ = 0;
}

struct gatekeeper_backend;

/* Reach the TEE's Gatekeeper, ready to sign tokens: on success *backend is
 * set, otherwise it is NULL and a negative errno is returned. layout names
 * the backend's wire layout, or NULL for its default. */
int gatekeeper_backend_open(struct gatekeeper_backend **backend, const char *layout);
/* Accepts NULL. */
void gatekeeper_backend_close(struct gatekeeper_backend *backend);

/* Serialize credential changes and durably save a successful replacement
 * handle before reporting success to the user. No delete/reset/empty-password
 * operation is exposed.
 *
 * First enrollment: current=NULL, password=NULL, password_size=0; caller must
 * establish that this is a new native identity, never reset an existing one.
 * PIN change: current plus its current password are mandatory; the secure
 * user ID stays. A failed change leaves current untouched. Output must not
 * alias current. On failure output is cleared (except an invalid aliased
 * output, which preserves current).
 *
 * Return 0 on success; -EAGAIN with retry_ms for secure throttling, -EACCES for
 * rejected credentials, otherwise a negative errno. Never retry automatically.
 * No buffers are logged. Caller owns and must erase its own password copies. */
int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
    const struct gatekeeper_credential *current,
    const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result);

/* challenge may be zero for PIN-only verification. Success returns the 69-byte
 * signed token in its signed wire form. Its version, challenge, secure user
 * ID, password authenticator type and MAC presence are checked; only the
 * trusted consumer can validate its MAC. Any failure clears all token bytes. */
int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result);

#endif
