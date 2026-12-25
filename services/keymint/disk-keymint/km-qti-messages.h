/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm numbered-CBOR dialect codec (SM8550 keymaster64 / libqtikeymint)
 * and strict allowlist for the disk-key subset of KeyMint.
 *
 * Wire framing:
 *   Request:  uint32_le command_id + CBOR map with signed integer keys
 *   Response: int32_le status + uint32_le payload_len + payload
 *
 * Parameter encoding matches KeymasterSerialize::addParams():
 *   - Map key for a Keymaster tag is (int64_t)(int32_t)tag (so tags with
 *     bit 31 set, such as KM_TAG_USER_SECURE_ID / NONCE / AAD / AUTH_TOKEN,
 *     encode as CBOR negative integers).
 *   - ENUM/UINT values encode as positive int64; ULONG/DATE/ULONG_REP encode
 *     as signed int64; BOOL encodes as CBOR simple true; BYTES/BIGNUM as bstr.
 *   - Parameter list count precedes the parameters at map key 22 (0x16). */
#ifndef PHONEWAVE_KM_QTI_MESSAGES_H
#define PHONEWAVE_KM_QTI_MESSAGES_H

#include "keymint-backend.h"
#include "km-messages.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Strictly allowlisted Qualcomm keymaster64 TEE command IDs. */
#ifdef KEYMINT_QTI_KM41
/* Keymaster 4.1, as libqtikeymaster4 sends them: the fields are KeyMint 2's,
 * but AAD goes in UPDATE's parameters, there is no attestation key in
 * GENERATE_KEY, absent fields are left out, and GENERATE_KEY and UPGRADE_KEY
 * answer with the bare key blob. */
#define QTI_KM_CMD_GET_DATE_SUPPORT		0x0215u
#define QTI_KM_CMD_GENERATE_KEY			0x2108u
#define QTI_KM_CMD_DELETE_KEY			0x210du
#define QTI_KM_CMD_BEGIN			0x210fu
#define QTI_KM_CMD_UPDATE			0x2111u
#define QTI_KM_CMD_UPDATE_AAD			QTI_KM_CMD_UPDATE
#define QTI_KM_CMD_FINISH			0x2112u
#define QTI_KM_CMD_ABORT			0x2113u
#define QTI_KM_CMD_UPGRADE_KEY			0x2114u
#define QTI_KM_CMD_CONFIGURE			0x2116u
#define QTI_KM_CMD_GENERATE_TIMESTAMP		0x2118u	/* VERIFY_AUTHORIZATION */
#define QTI_KM_CMD_GET_HMAC_SHARING_PARAMETERS	0x220eu
#define QTI_KM_CMD_COMPUTE_SHARED_HMAC		0x220fu

#define QTI_KM_VERSION				41u
#else
#define QTI_KM_CMD_GET_DATE_SUPPORT		0x0215u
#define QTI_KM_CMD_DELETE_KEY			0x210du
#define QTI_KM_CMD_ABORT			0x2113u
#define QTI_KM_CMD_UPGRADE_KEY			0x2114u
#define QTI_KM_CMD_CONFIGURE			0x2116u
#define QTI_KM_CMD_GET_HMAC_SHARING_PARAMETERS	0x220eu
#define QTI_KM_CMD_COMPUTE_SHARED_HMAC		0x220fu
#define QTI_KM_CMD_GENERATE_KEY			0x3108u
#define QTI_KM_CMD_BEGIN			0x310fu
#define QTI_KM_CMD_UPDATE			0x3111u
#define QTI_KM_CMD_FINISH			0x3112u
#define QTI_KM_CMD_UPDATE_AAD			0x311bu
#define QTI_KM_CMD_GENERATE_TIMESTAMP		0x311cu
#define QTI_KM_CMD_SET_VERSION			0x3121u

#define QTI_KM_VERSION				200u
#endif
#define QTI_KM_MAX_MSG_SIZE			40960u

bool km_qti_command_allowed(uint32_t cmd);

int km_qti_encode_set_version(uint8_t *buf, size_t cap, uint64_t version,
	size_t *out_len);
int km_qti_encode_configure(uint8_t *buf, size_t cap, uint32_t os_version,
	uint32_t os_patchlevel, uint32_t vendor_patchlevel, size_t *out_len);
int km_qti_encode_empty_map(uint8_t *buf, size_t cap, size_t *out_len);

int km_qti_decode_hmac_params(const uint8_t *buf, size_t len,
	struct km_hmac_params *out);
int km_qti_encode_compute_hmac(uint8_t *buf, size_t cap,
	const struct km_hmac_params *params, size_t *out_len);
int km_qti_decode_compute_hmac(const uint8_t *buf, size_t len);

int km_qti_encode_timestamp(uint8_t *buf, size_t cap, uint64_t challenge,
	size_t *out_len);
int km_qti_decode_timestamp(const uint8_t *buf, size_t len,
	struct km_timestamp_token *out);

int km_qti_encode_generate_disk_key(uint8_t *buf, size_t cap,
	uint64_t secure_user_id, uint64_t creation_time_ms, size_t *out_len);
int km_qti_decode_generate_key(const uint8_t *buf, size_t len,
	struct keymint_key_blob *key_out);

int km_qti_encode_begin_gcm(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len);
int km_qti_decode_begin_gcm(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE]);

int km_qti_encode_update_aad(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);

int km_qti_encode_update(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_qti_decode_update(const uint8_t *buf, size_t len, size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size);

int km_qti_encode_finish(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_qti_decode_finish(const uint8_t *buf, size_t len,
	uint8_t *output, size_t output_cap, size_t *output_size);

int km_qti_encode_abort(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len);

int km_qti_encode_upgrade_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);
int km_qti_decode_upgrade_key(const uint8_t *buf, size_t len,
	struct keymint_key_blob *upgraded_out);

int km_qti_encode_delete_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);

#endif
