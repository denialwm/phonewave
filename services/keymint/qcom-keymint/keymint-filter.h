/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef QCOM_KEYMINT_FILTER_H
#define QCOM_KEYMINT_FILTER_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Maximum CBOR payload sizes for OneKeyMint over qcomtee (32 KB minus 4-byte
 * 0x0000dead prefix for requests, 32 KB total for replies). */
#define KM_MAX_REQUEST_SIZE  32764u
#define KM_MAX_RESPONSE_SIZE 32768u

/* kmr-wire ErrorCode values (system/keymint/wire/src/keymint.rs). */
#define KM_ERR_INVALID_ARGUMENT                 (-38)
#define KM_ERR_UNSUPPORTED_TAG                  (-39)
#define KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE  (-67)
#define KM_ERR_STORAGE_KEY_UNSUPPORTED          (-77)
#define KM_ERR_UNIMPLEMENTED                    (-100)

enum km_filter_action {
    KM_FILTER_FORWARD = 0,
    KM_FILTER_SYNTHETIC_OK = 1,
    KM_FILTER_REJECT = 2,
};

struct km_filter_state {
    bool hal_info_set;
};

struct km_filter_decision {
    enum km_filter_action action;
    uint8_t opcode;
    int32_t error_code;
    const char *reason;
};

/* Inspect a raw kmr-wire PerformOpReq CBOR buffer (without 0x0000dead prefix).
 * Never mutates the input buffer or state; caller calls km_filter_note_forwarded()
 * only after QTEE returns ErrorCode::Ok for the forwarded request. */
struct km_filter_decision km_filter_request(const struct km_filter_state *state,
                                            const uint8_t *cbor, size_t len);

/* Record successful forwarding of a once-per-boot configuration opcode. */
void km_filter_note_forwarded(struct km_filter_state *state, uint8_t opcode);

/* Encode a kmr-wire PerformOpResponse error: [error_code, []]. */
int km_encode_error_rsp(int32_t error_code, uint8_t *out, size_t cap, size_t *out_len);

/* Encode a kmr-wire PerformOpResponse empty Ok: [0, [[opcode, []]]]. */
int km_encode_empty_ok_rsp(uint8_t opcode, uint8_t *out, size_t cap, size_t *out_len);

/* Check whether a raw kmr-wire PerformOpResponse has error_code == 0. */
bool km_response_is_ok(const uint8_t *cbor, size_t len);

#endif
