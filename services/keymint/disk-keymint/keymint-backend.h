/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* What the disk-key helper needs from a TEE's KeyMint or Keymaster.
 * One backend is linked into each TEE's binary (keymint-beanpod.c for
 * Microtrust Beanpod iSEE, keymint-trustonic.c for Trustonic Kinibi,
 * or Qualcomm's standard-mode backend).
 *
 * Strictly scoped to auth-bound AES-256-GCM disk-key wrapping: boot
 * setup, GenerateKey, Begin, Update, Finish, Abort, UpgradeKey and
 * DeleteKey. All destructive, provisioning and rollback-resistance
 * operations are refused. */
#ifndef PHONEWAVE_KEYMINT_BACKEND_H
#define PHONEWAVE_KEYMINT_BACKEND_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define KEYMINT_KEY_BLOB_MAX	8192u
#define KEYMINT_HAT_SIZE	69u
#define KEYMINT_GCM_NONCE_SIZE	12u
#define KEYMINT_GCM_TAG_SIZE	16u
#define KEYMINT_GCM_TAG_BITS	128u
#define KEYMINT_DATA_MAX	4096u
#define KEYMINT_AAD_MAX		256u
#define KEYMINT_PROP_MAX	91u

enum keymint_purpose {
	KEYMINT_PURPOSE_ENCRYPT = 0,
	KEYMINT_PURPOSE_DECRYPT = 1,
};

/* Standard Keymaster/KeyMint error codes returned in keymint_result.km_error. */
enum {
	KEYMINT_ERR_OK = 0,
	KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED = -26,
	KEYMINT_ERR_INVALID_OPERATION_HANDLE = -28,
	KEYMINT_ERR_VERIFICATION_FAILED = -30,
	KEYMINT_ERR_INVALID_ARGUMENT = -38,
	KEYMINT_ERR_UNSUPPORTED_TAG = -39,
	KEYMINT_ERR_KEY_REQUIRES_UPGRADE = -62,
	KEYMINT_ERR_KEYMASTER_NOT_CONFIGURED = -64,
	KEYMINT_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE = -67,
	KEYMINT_ERR_HARDWARE_NOT_YET_AVAILABLE = -85,
};

/* Boot configuration passed to keymint_backend_setup(). Patch levels use
 * Android's decimal conventions: os_version = AABBCC (e.g. 140000),
 * os_patchlevel = YYYYMM (e.g. 202410), vendor/boot_patchlevel = YYYYMMDD
 * (e.g. 20241005). Optional device identity strings may be empty. */
struct keymint_boot_config {
	uint32_t os_version;
	uint32_t os_patchlevel;
	uint32_t vendor_patchlevel;
	uint32_t boot_patchlevel;
	bool os_patchlevel_yyyymm;	/* never sent as YYYYMMDD */
	char brand[KEYMINT_PROP_MAX + 1];
	char manufacturer[KEYMINT_PROP_MAX + 1];
	char model[KEYMINT_PROP_MAX + 1];
	char device[KEYMINT_PROP_MAX + 1];
};

struct keymint_hw_info {
	uint32_t version;
	uint32_t security_level;
	char name[64];
	char author[64];
	bool timestamp_token_required;
	bool shared_hmac_agreed;
};

struct keymint_key_blob {
	size_t size;
	uint8_t data[KEYMINT_KEY_BLOB_MAX];
};

struct keymint_result {
	int exchange_status;	/* 0 or negative errno from TEE transport */
	int32_t km_error;	/* KeyMint/Keymaster error code (0 = OK, <0 = error) */
	const char *stage;	/* Non-secret diagnostic stage name */
	size_t reply_size;
};

static inline void keymint_clear(void *memory, size_t size)
{
	volatile uint8_t *p = (volatile uint8_t *)memory;
	while (size--)
		*p++ = 0;
}

struct keymint_backend;

/* Open a session with the TEE's KeyMint/Keymaster TA. On success *backend is
 * set; otherwise *backend is NULL and a negative errno is returned. */
int keymint_backend_open(struct keymint_backend **backend);

/* Accepts NULL. */
void keymint_backend_close(struct keymint_backend *backend);

/* Idempotent boot setup: configures OS and patch levels if the TA is not yet
 * configured, queries HAL hardware info, and checks whether the shared
 * auth-token HMAC key is already ready; if not, runs single-participant
 * shared-secret agreement with KeyMint as the only participant.
 * hw_info is optional (may be NULL). */
int keymint_backend_setup(struct keymint_backend *backend,
	const struct keymint_boot_config *config,
	struct keymint_hw_info *hw_info,
	struct keymint_result *result);

/* Generate an AES-256-GCM key bound to secure_user_id with HW_AUTH_PASSWORD
 * and no auth timeout (requiring a fresh Gatekeeper token bound to the
 * operation handle for every use). Never requests RollbackResistance. */
int keymint_backend_generate_key(struct keymint_backend *backend,
	uint64_t secure_user_id,
	struct keymint_key_blob *key_out,
	struct keymint_result *result);

/* Start an AES-256-GCM encrypt or decrypt operation.
 * - ENCRYPT: nonce_in must be NULL; the TA generates the 12-byte nonce and
 *   returns it in nonce_out (must be non-NULL).
 * - DECRYPT: nonce_in must be non-NULL (the 12-byte nonce from encrypt);
 *   nonce_out may be NULL.
 * On success, *op_handle receives the challenge for Gatekeeper verify.
 * Returns -ESTALE if km_error == KEYMINT_ERR_KEY_REQUIRES_UPGRADE. */
int keymint_backend_begin(struct keymint_backend *backend,
	enum keymint_purpose purpose,
	const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE],
	uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE],
	struct keymint_result *result);

/* Feed input and/or associated data (AAD) and an optional 69-byte Gatekeeper
 * hardware auth token into an open operation.
 * Returns 0 on success (with *consumed and *output_size updated), -EACCES on
 * authentication failure, or a negative errno. Clears output on failure. */
int keymint_backend_update(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result);

/* Finish an open AES-256-GCM operation with optional final AAD, final input
 * and the 69-byte Gatekeeper hardware auth token.
 * On ENCRYPT, output ends with the 16-byte GCM tag.
 * On DECRYPT, output is authenticated plaintext (-EBADMSG on tag mismatch,
 * -EACCES on auth failure). Clears output on any failure. */
int keymint_backend_finish(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result);

/* Abort an open operation handle. */
int keymint_backend_abort(struct keymint_backend *backend,
	uint64_t op_handle,
	struct keymint_result *result);

/* Upgrade a key blob after OS or vendor patch level advances. If the TA
 * reports the blob already matches current versions, upgraded_out->size is 0
 * and the caller keeps key unchanged. */
int keymint_backend_upgrade_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_key_blob *upgraded_out,
	struct keymint_result *result);

/* Delete a single key blob (never DeleteAllKeys). */
int keymint_backend_delete_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_result *result);

#endif
