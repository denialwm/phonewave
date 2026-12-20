/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm OneKeyMint (SM8850 keymaster64) disk-key subset in AOSP kmr-wire
 * CBOR (system/keymint/wire): a request is [opcode, [fields...]], a reply is
 * [error_code, [[opcode, [fields...]]]] (or [error_code, []] on error), an
 * Option<T> is [] or [t], and a KeyParam is [tag as i32, value].
 *
 * Only the operations below are encoded. Destructive, provisioning, boot and
 * HAL-info operations are never produced: SetHalInfo stays Droidloom's, so
 * the disk key never changes the OS and patch levels Android's keys check. */
#ifndef PHONEWAVE_KM_ONEKM_MESSAGES_H
#define PHONEWAVE_KM_ONEKM_MESSAGES_H

#include "keymint-backend.h"
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define ONEKM_OP_GET_HARDWARE_INFO	0x11u
#define ONEKM_OP_GENERATE_KEY		0x13u
#define ONEKM_OP_UPGRADE_KEY		0x16u
#define ONEKM_OP_DELETE_KEY		0x17u
#define ONEKM_OP_BEGIN			0x1au
#define ONEKM_OP_UPDATE_AAD		0x31u
#define ONEKM_OP_UPDATE			0x32u
#define ONEKM_OP_FINISH			0x33u
#define ONEKM_OP_ABORT			0x34u

/* 0x0000dead, little endian, before every request's CBOR. */
#define ONEKM_REQUEST_MAGIC		0x0000deadu
#define ONEKM_MAX_MSG_SIZE		32768u

bool km_onekm_op_allowed(uint32_t op);

int km_onekm_encode_get_hardware_info(uint8_t *buf, size_t cap,
	size_t *out_len);
int km_onekm_decode_get_hardware_info(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_hw_info *info);

int km_onekm_encode_generate_disk_key(uint8_t *buf, size_t cap,
	uint64_t secure_user_id, size_t *out_len);
int km_onekm_decode_generate_key(const uint8_t *buf, size_t len,
	int32_t *km_error, struct keymint_key_blob *key_out);

int km_onekm_encode_begin_gcm(uint8_t *buf, size_t cap,
	enum keymint_purpose purpose, const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE], size_t *out_len);
int km_onekm_decode_begin_gcm(const uint8_t *buf, size_t len,
	enum keymint_purpose purpose, int32_t *km_error, uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE]);

/* op is ONEKM_OP_UPDATE_AAD or ONEKM_OP_UPDATE. */
int km_onekm_encode_update(uint8_t *buf, size_t cap, uint32_t op,
	uint64_t op_handle, const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_onekm_encode_finish(uint8_t *buf, size_t cap, uint64_t op_handle,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE], size_t *out_len);
int km_onekm_encode_abort(uint8_t *buf, size_t cap, uint64_t op_handle,
	size_t *out_len);
int km_onekm_encode_upgrade_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);
int km_onekm_encode_delete_key(uint8_t *buf, size_t cap,
	const struct keymint_key_blob *key, size_t *out_len);

/* Replies whose struct is [bytes] (Update, UpdateAad's [], Finish,
 * UpgradeKey) or [] (Abort, DeleteKey, UpdateAad). With output NULL the
 * reply must carry no bytes field. */
int km_onekm_decode_bytes(const uint8_t *buf, size_t len, uint32_t op,
	int32_t *km_error, uint8_t *output, size_t output_cap,
	size_t *output_size);
int km_onekm_decode_empty(const uint8_t *buf, size_t len, uint32_t op,
	int32_t *km_error);

#endif
