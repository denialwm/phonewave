/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* AOSP system/keymaster (android_keymaster_messages) wire codec and strict
 * allowlist for the disk-key subset of KeyMint/Keymaster.
 *
 * All integers are little-endian. Blobs are uint32 length followed by bytes.
 * Every response begins with a signed 32-bit Keymaster error code (0 = OK). */
#ifndef PHONEWAVE_KM_MESSAGES_H
#define PHONEWAVE_KM_MESSAGES_H

#include "keymint-backend.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Command IDs from AOSP trusty/app/keymaster/ipc/keymaster_ipc.h (cmd << 2).
 * Only the commands below are permitted by km_command_allowed(). */
#define KM_CMD_GENERATE_KEY			(0u << 2)
#define KM_CMD_BEGIN_OPERATION			(1u << 2)
#define KM_CMD_UPDATE_OPERATION			(2u << 2)
#define KM_CMD_FINISH_OPERATION			(3u << 2)
#define KM_CMD_ABORT_OPERATION			(4u << 2)
#define KM_CMD_UPGRADE_KEY			(17u << 2)
#define KM_CMD_CONFIGURE			(18u << 2)
#define KM_CMD_GET_HMAC_SHARING_PARAMETERS	(19u << 2)
#define KM_CMD_COMPUTE_SHARED_HMAC		(20u << 2)
#define KM_CMD_DELETE_KEY			(22u << 2)
#define KM_CMD_GET_VERSION_2			(28u << 2)
#define KM_CMD_GENERATE_TIMESTAMP_TOKEN		(31u << 2)
#define KM_CMD_CONFIGURE_VENDOR_PATCHLEVEL	(33u << 2)
#define KM_CMD_GET_HW_INFO			(35u << 2)
/* Beanpod KeyMint 3 custom command ID for boot patchlevel. */
#define KM_CMD_BEANPOD_CONFIGURE_BOOT_PATCHLEVEL 0x00340000u

/* Keymaster tag types (top 4 bits of keymaster_tag_t). */
#define KM_TYPE_MASK		0xf0000000u
#define KM_ENUM			(1u << 28)
#define KM_ENUM_REP		(2u << 28)
#define KM_UINT			(3u << 28)
#define KM_UINT_REP		(4u << 28)
#define KM_ULONG		(5u << 28)
#define KM_DATE			(6u << 28)
#define KM_BOOL			(7u << 28)
#define KM_BIGNUM		(8u << 28)
#define KM_BYTES		(9u << 28)
#define KM_ULONG_REP		(10u << 28)

/* Allowed disk-key tags. */
#define KM_TAG_PURPOSE			(KM_ENUM_REP | 1u)
#define KM_TAG_ALGORITHM		(KM_ENUM | 2u)
#define KM_TAG_KEY_SIZE			(KM_UINT | 3u)
#define KM_TAG_BLOCK_MODE		(KM_ENUM_REP | 4u)
#define KM_TAG_PADDING			(KM_ENUM_REP | 6u)
#define KM_TAG_MIN_MAC_LENGTH		(KM_UINT | 8u)
#define KM_TAG_USER_SECURE_ID		(KM_ULONG_REP | 502u)
#define KM_TAG_USER_AUTH_TYPE		(KM_ENUM | 504u)
#define KM_TAG_CREATION_DATETIME	(KM_DATE | 701u)
#define KM_TAG_ORIGIN			(KM_ENUM | 702u)
#define KM_TAG_OS_VERSION		(KM_UINT | 705u)
#define KM_TAG_OS_PATCHLEVEL		(KM_UINT | 706u)
#define KM_TAG_VENDOR_PATCHLEVEL	(KM_UINT | 718u)
#define KM_TAG_BOOT_PATCHLEVEL		(KM_UINT | 719u)
#define KM_TAG_ASSOCIATED_DATA		(KM_BYTES | 1000u)
#define KM_TAG_NONCE			(KM_BYTES | 1001u)
#define KM_TAG_AUTH_TOKEN		(KM_BYTES | 1002u)
#define KM_TAG_MAC_LENGTH		(KM_UINT | 1003u)

/* Forbidden tags (must never be sent to the TEE). */
#define KM_TAG_BOOTLOADER_ONLY		(KM_BOOL | 302u)
#define KM_TAG_ROLLBACK_RESISTANCE	(KM_BOOL | 303u)
#define KM_TAG_EARLY_BOOT_ONLY		(KM_BOOL | 305u)
#define KM_TAG_NO_AUTH_REQUIRED		(KM_BOOL | 503u)
#define KM_TAG_AUTH_TIMEOUT		(KM_UINT | 505u)
#define KM_TAG_ROLLBACK_RESISTANT	(KM_BOOL | 703u)
#define KM_TAG_STORAGE_KEY		(KM_BOOL | 722u)

/* Keymaster enum values used for AES-256-GCM password-bound keys. */
#define KM_ALGORITHM_AES		32u
#define KM_MODE_GCM			32u
#define KM_PAD_NONE			1u
#define KM_HW_AUTH_PASSWORD		1u

#define KM_HMAC_SEED_MAX		64u
#define KM_HMAC_NONCE_SIZE		32u
#define KM_HMAC_MAC_SIZE		32u
#define KM_BEANPOD_CONFIGURE_SIZE	468u

struct km_param {
	uint32_t tag;
	uint64_t u64;
	const uint8_t *bytes;
	size_t bytes_len;
};

struct km_hmac_params {
	uint32_t seed_size;
	uint8_t seed[KM_HMAC_SEED_MAX];
	uint8_t nonce[KM_HMAC_NONCE_SIZE];
};

struct km_timestamp_token {
	uint64_t challenge;
	uint64_t timestamp;
	uint32_t security_level;
	uint8_t mac[KM_HMAC_MAC_SIZE];
};

struct km_version2 {
	uint32_t max_message_version;
	uint32_t km_version;
	uint32_t km_date;
};

/* Strict allowlist checks. */
bool km_command_allowed(uint32_t cmd);
bool km_tag_forbidden(uint32_t tag);

/* Map a Keymaster error code (<= 0) to a Linux negative errno. */
int km_error_to_errno(int32_t km_error);

/* Read the leading int32 error from any KeymasterResponse. */
int km_decode_error_prefix(const uint8_t *buf, size_t len, int32_t *km_error);

/* AuthorizationSet encoder (refuses any forbidden tag). */
int km_encode_authset(uint8_t *buf, size_t cap, const struct km_param *params,
	size_t count, size_t *out_len);

/* Boot setup requests and responses. */
int km_encode_configure_beanpod(uint8_t *buf, size_t cap,
	const struct keymint_boot_config *cfg, size_t *out_len);
int km_encode_configure_std(uint8_t *buf, size_t cap,
	uint32_t os_version, uint32_t os_patchlevel, size_t *out_len);
int km_encode_u32_req(uint8_t *buf, size_t cap, uint32_t value, size_t *out_len);
int km_decode_empty_rsp(const uint8_t *buf, size_t len, int32_t *km_error);

int km_decode_version2_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_version2 *out);

int km_decode_hw_info_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_hw_info *out);

int km_decode_hmac_params_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_hmac_params *out);
int km_encode_compute_shared_hmac_req(uint8_t *buf, size_t cap,
	const struct km_hmac_params *params, size_t *out_len);
int km_decode_compute_shared_hmac_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error);

int km_encode_timestamp_req(uint8_t *buf, size_t cap, uint64_t challenge,
	size_t *out_len);
int km_decode_timestamp_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct km_timestamp_token *out);

/* Disk-key operations (message_version = 3 for Keymaster 4.x, 4 for KeyMint). */
int km_encode_generate_disk_key_req(uint8_t *buf, size_t cap,
	uint32_t message_version, uint64_t secure_user_id,
	uint64_t creation_time_ms, size_t *out_len);
int km_decode_generate_key_rsp(const uint8_t *buf, size_t len,
	uint32_t message_version, uint64_t expected_sid,
	int32_t *km_error, struct keymint_key_blob *key_out);

int km_encode_begin_gcm_req(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len);
int km_decode_begin_gcm_rsp(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, int32_t *km_error,
	uint64_t *op_handle, uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE]);

int km_encode_update_req(uint8_t *buf, size_t cap,
	uint64_t op_handle, const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_decode_update_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size);

int km_encode_finish_req(uint8_t *buf, size_t cap,
	uint32_t message_version, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_decode_finish_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error,
	uint8_t *output, size_t output_cap, size_t *output_size);

int km_encode_abort_req(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len);

int km_encode_upgrade_key_req(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);
int km_decode_upgrade_key_rsp(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_key_blob *upgraded_out);

int km_encode_delete_key_req(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);

#endif
