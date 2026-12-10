/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Strict kmr-wire CBOR allowlist and dual-boot safety filter for KeyMint.
 * Runs before any request reaches QTEE keymaster64. */
#include "keymint-filter.h"
#include "qcbor/qcbor_decode.h"
#include "qcbor/qcbor_encode.h"
#include <string.h>

/* kmr-wire KeyMintOperation opcodes (system/keymint/wire/src/types.rs). */
enum {
    OP_GET_HARDWARE_INFO              = 0x11,
    OP_ADD_RNG_ENTROPY                = 0x12,
    OP_GENERATE_KEY                   = 0x13,
    OP_IMPORT_KEY                     = 0x14,
    OP_IMPORT_WRAPPED_KEY             = 0x15,
    OP_UPGRADE_KEY                    = 0x16,
    OP_DELETE_KEY                     = 0x17,
    OP_DELETE_ALL_KEYS                = 0x18,
    OP_DESTROY_ATTESTATION_IDS        = 0x19,
    OP_BEGIN                          = 0x1a,
    OP_EARLY_BOOT_ENDED               = 0x1c,
    OP_CONVERT_STORAGE_KEY            = 0x1d,
    OP_GET_KEY_CHARACTERISTICS        = 0x1e,
    OP_UPDATE_AAD                     = 0x31,
    OP_UPDATE                         = 0x32,
    OP_FINISH                         = 0x33,
    OP_ABORT                          = 0x34,
    OP_RPC_GET_HARDWARE_INFO          = 0x41,
    OP_RPC_GENERATE_KEYPAIR           = 0x42,
    OP_RPC_GENERATE_CERT_REQ          = 0x43,
    OP_RPC_GENERATE_CERT_REQ_V2       = 0x44,
    OP_SHARED_SECRET_GET_PARAMS       = 0x51,
    OP_SHARED_SECRET_COMPUTE          = 0x52,
    OP_SECURE_CLOCK_TIMESTAMP         = 0x61,
    OP_GET_ROOT_OF_TRUST_CHALLENGE    = 0x71,
    OP_GET_ROOT_OF_TRUST              = 0x72,
    OP_SEND_ROOT_OF_TRUST             = 0x73,
    OP_SET_HAL_INFO                   = 0x81,
    OP_SET_BOOT_INFO                  = 0x82,
    OP_SET_ATTESTATION_IDS            = 0x83,
    OP_SET_HAL_VERSION                = 0x84,
    OP_SET_ADDITIONAL_ATTEST_INFO     = 0x91,
};

/* Forbidden KeyMint tags (system/keymint/wire/src/keymint.rs). */
enum {
    TAG_BOOTLOADER_ONLY     = 1879048494,
    TAG_ROLLBACK_RESISTANCE = 1879048495,
    TAG_EARLY_BOOT_ONLY     = 1879048497,
    TAG_STORAGE_KEY         = 1879048914,
};

static struct km_filter_decision reject(uint8_t op, int32_t err, const char *reason)
{
    return (struct km_filter_decision){
        .action = KM_FILTER_REJECT,
        .opcode = op,
        .error_code = err,
        .reason = reason,
    };
}

static struct km_filter_decision allow(uint8_t op)
{
    return (struct km_filter_decision){
        .action = KM_FILTER_FORWARD,
        .opcode = op,
        .error_code = 0,
        .reason = "allowed",
    };
}

static struct km_filter_decision synth_ok(uint8_t op, const char *reason)
{
    return (struct km_filter_decision){
        .action = KM_FILTER_SYNTHETIC_OK,
        .opcode = op,
        .error_code = 0,
        .reason = reason,
    };
}

/* Skip one complete CBOR item (including nested containers) while rejecting
 * indefinite-length items and malformed encodings. */
static bool skip_item(QCBORDecodeContext *ctx, const QCBORItem *item)
{
    if (item->uDataType == QCBOR_TYPE_ARRAY || item->uDataType == QCBOR_TYPE_MAP) {
        if (item->val.uCount == QCBOR_COUNT_INDICATES_INDEFINITE_LENGTH) {
            return false;
        }
        uint16_t count = item->val.uCount;
        uint32_t elems = (item->uDataType == QCBOR_TYPE_MAP) ? (uint32_t)count * 2u : (uint32_t)count;
        for (uint32_t i = 0; i < elems; i++) {
            QCBORItem child;
            if (QCBORDecode_GetNext(ctx, &child) != QCBOR_SUCCESS) {
                return false;
            }
            if (!skip_item(ctx, &child)) {
                return false;
            }
        }
        return true;
    }
    if (item->uDataType == QCBOR_TYPE_BYTE_STRING || item->uDataType == QCBOR_TYPE_TEXT_STRING) {
        return item->val.string.ptr != NULL || item->val.string.len == 0;
    }
    return true;
}

/* Inspect a Vec<KeyParam> array: each entry is a 2-element CBOR array [tag_i32, value]. */
static struct km_filter_decision inspect_key_params(uint8_t op, QCBORDecodeContext *ctx,
                                                    const QCBORItem *params_arr)
{
    if (params_arr->uDataType != QCBOR_TYPE_ARRAY ||
        params_arr->val.uCount == QCBOR_COUNT_INDICATES_INDEFINITE_LENGTH) {
        return reject(op, KM_ERR_INVALID_ARGUMENT, "key_params not a definite array");
    }
    uint16_t n = params_arr->val.uCount;
    for (uint16_t i = 0; i < n; i++) {
        QCBORItem entry, tag_item, val_item;
        if (QCBORDecode_GetNext(ctx, &entry) != QCBOR_SUCCESS ||
            entry.uDataType != QCBOR_TYPE_ARRAY ||
            entry.val.uCount != 2) {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "key_param entry not array(2)");
        }
        if (QCBORDecode_GetNext(ctx, &tag_item) != QCBOR_SUCCESS) {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "missing key_param tag");
        }
        int64_t tag = 0;
        if (tag_item.uDataType == QCBOR_TYPE_INT64) {
            tag = tag_item.val.int64;
        } else if (tag_item.uDataType == QCBOR_TYPE_UINT64 && tag_item.val.uint64 <= INT32_MAX) {
            tag = (int64_t)tag_item.val.uint64;
        } else {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "key_param tag out of i32 range");
        }
        if (tag < INT32_MIN || tag > INT32_MAX) {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "key_param tag out of i32 range");
        }
        if (QCBORDecode_GetNext(ctx, &val_item) != QCBOR_SUCCESS || !skip_item(ctx, &val_item)) {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "malformed key_param value");
        }
        if (tag == TAG_ROLLBACK_RESISTANCE) {
            return reject(op, KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE, "Tag::RollbackResistance blocked");
        }
        if (tag == TAG_STORAGE_KEY) {
            return reject(op, KM_ERR_STORAGE_KEY_UNSUPPORTED, "Tag::StorageKey blocked");
        }
        if (tag == TAG_BOOTLOADER_ONLY) {
            return reject(op, KM_ERR_UNSUPPORTED_TAG, "Tag::BootloaderOnly blocked");
        }
        if (tag == TAG_EARLY_BOOT_ONLY) {
            return reject(op, KM_ERR_UNSUPPORTED_TAG, "Tag::EarlyBootOnly blocked");
        }
    }
    return allow(op);
}

/* Validate the args array for an op that carries a Vec<KeyParam> at params_index. */
static struct km_filter_decision inspect_op_with_params(uint8_t op, QCBORDecodeContext *ctx,
                                                        uint16_t expected_args, uint16_t params_index,
                                                        uint16_t actual_args)
{
    if (actual_args != expected_args) {
        return reject(op, KM_ERR_INVALID_ARGUMENT, "unexpected arg count");
    }
    for (uint16_t i = 0; i < expected_args; i++) {
        QCBORItem arg;
        if (QCBORDecode_GetNext(ctx, &arg) != QCBOR_SUCCESS) {
            return reject(op, KM_ERR_INVALID_ARGUMENT, "truncated args");
        }
        if (i == params_index) {
            struct km_filter_decision d = inspect_key_params(op, ctx, &arg);
            if (d.action != KM_FILTER_FORWARD) {
                return d;
            }
        } else {
            if (!skip_item(ctx, &arg)) {
                return reject(op, KM_ERR_INVALID_ARGUMENT, "malformed arg");
            }
        }
    }
    return allow(op);
}

struct km_filter_decision km_filter_request(const struct km_filter_state *state,
                                            const uint8_t *cbor, size_t len)
{
    if (!cbor || len == 0 || len > KM_MAX_REQUEST_SIZE) {
        return reject(0, KM_ERR_INVALID_ARGUMENT, "invalid request length");
    }

    QCBORDecodeContext ctx;
    QCBORDecode_Init(&ctx, (UsefulBufC){cbor, len}, QCBOR_DECODE_MODE_NORMAL);

    QCBORItem top, op_item, args_item;
    if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
        top.uDataType != QCBOR_TYPE_ARRAY ||
        top.val.uCount != 2) {
        return reject(0, KM_ERR_INVALID_ARGUMENT, "request not array(2)");
    }

    if (QCBORDecode_GetNext(&ctx, &op_item) != QCBOR_SUCCESS) {
        return reject(0, KM_ERR_INVALID_ARGUMENT, "missing opcode");
    }
    uint64_t op_val = 0;
    if (op_item.uDataType == QCBOR_TYPE_INT64 && op_item.val.int64 >= 0 && op_item.val.int64 <= 255) {
        op_val = (uint64_t)op_item.val.int64;
    } else if (op_item.uDataType == QCBOR_TYPE_UINT64 && op_item.val.uint64 <= 255) {
        op_val = op_item.val.uint64;
    } else {
        return reject(0, KM_ERR_INVALID_ARGUMENT, "invalid opcode type");
    }
    uint8_t op = (uint8_t)op_val;

    if (QCBORDecode_GetNext(&ctx, &args_item) != QCBOR_SUCCESS ||
        args_item.uDataType != QCBOR_TYPE_ARRAY ||
        args_item.val.uCount == QCBOR_COUNT_INDICATES_INDEFINITE_LENGTH) {
        return reject(op, KM_ERR_INVALID_ARGUMENT, "args not a definite array");
    }
    uint16_t argc = args_item.val.uCount;

    struct km_filter_decision decision;
    switch (op) {
    /* Strictly blocked destructive / provisioning / shared-secret mutation ops. */
    case OP_DELETE_ALL_KEYS:
        return reject(op, KM_ERR_UNIMPLEMENTED, "DeleteAllKeys blocked");
    case OP_DESTROY_ATTESTATION_IDS:
        return reject(op, KM_ERR_UNIMPLEMENTED, "DestroyAttestationIds blocked");
    case OP_CONVERT_STORAGE_KEY:
        return reject(op, KM_ERR_STORAGE_KEY_UNSUPPORTED, "ConvertStorageKeyToEphemeral blocked");
    case OP_SHARED_SECRET_COMPUTE:
        return reject(op, KM_ERR_UNIMPLEMENTED, "ComputeSharedSecret managed by host");
    case OP_SEND_ROOT_OF_TRUST:
    case OP_SET_BOOT_INFO:
    case OP_SET_ATTESTATION_IDS:
        return reject(op, KM_ERR_UNIMPLEMENTED, "boot/provisioning op blocked");

    /* Idempotent lifecycle ops. */
    case OP_EARLY_BOOT_ENDED:
        if (argc != 0) return reject(op, KM_ERR_INVALID_ARGUMENT, "EarlyBootEnded expects 0 args");
        decision = synth_ok(op, "EarlyBootEnded handled synthetically");
        break;

    case OP_SET_HAL_INFO:
        if (argc != 3) return reject(op, KM_ERR_INVALID_ARGUMENT, "SetHalInfo expects 3 args");
        for (uint16_t i = 0; i < 3; i++) {
            QCBORItem arg;
            if (QCBORDecode_GetNext(&ctx, &arg) != QCBOR_SUCCESS ||
                (arg.uDataType != QCBOR_TYPE_INT64 && arg.uDataType != QCBOR_TYPE_UINT64)) {
                return reject(op, KM_ERR_INVALID_ARGUMENT, "SetHalInfo arg not integer");
            }
        }
        if (state && state->hal_info_set) {
            decision = synth_ok(op, "SetHalInfo already configured for this boot");
        } else {
            decision = allow(op);
        }
        break;

    case OP_SET_HAL_VERSION:
        if (argc != 1) return reject(op, KM_ERR_INVALID_ARGUMENT, "SetHalVersion expects 1 arg");
        {
            QCBORItem v;
            if (QCBORDecode_GetNext(&ctx, &v) != QCBOR_SUCCESS) {
                return reject(op, KM_ERR_INVALID_ARGUMENT, "SetHalVersion missing arg");
            }
            int64_t ver = (v.uDataType == QCBOR_TYPE_INT64) ? v.val.int64 :
                          (v.uDataType == QCBOR_TYPE_UINT64 && v.val.uint64 <= INT32_MAX) ? (int64_t)v.val.uint64 : -1;
            if (ver != 100 && ver != 200 && ver != 300 && ver != 400 && ver != 500) {
                return reject(op, KM_ERR_INVALID_ARGUMENT, "unsupported HAL version");
            }
        }
        decision = allow(op);
        break;

    /* Key-creation / import / upgrade ops: inspect key_params for forbidden tags. */
    case OP_GENERATE_KEY:
        decision = inspect_op_with_params(op, &ctx, 2, 0, argc);
        break;
    case OP_IMPORT_KEY:
        decision = inspect_op_with_params(op, &ctx, 4, 0, argc);
        break;
    case OP_IMPORT_WRAPPED_KEY:
        decision = inspect_op_with_params(op, &ctx, 6, 3, argc);
        break;
    case OP_UPGRADE_KEY:
        decision = inspect_op_with_params(op, &ctx, 2, 1, argc);
        break;

    /* Standard allowed KeyMint + RKP + read-only ops: validate CBOR structure completely. */
    case OP_GET_HARDWARE_INFO:
    case OP_ADD_RNG_ENTROPY:
    case OP_DELETE_KEY:
    case OP_BEGIN:
    case OP_GET_KEY_CHARACTERISTICS:
    case OP_UPDATE_AAD:
    case OP_UPDATE:
    case OP_FINISH:
    case OP_ABORT:
    case OP_RPC_GET_HARDWARE_INFO:
    case OP_RPC_GENERATE_KEYPAIR:
    case OP_RPC_GENERATE_CERT_REQ:
    case OP_RPC_GENERATE_CERT_REQ_V2:
    case OP_SHARED_SECRET_GET_PARAMS:
    case OP_SECURE_CLOCK_TIMESTAMP:
    case OP_GET_ROOT_OF_TRUST_CHALLENGE:
    case OP_GET_ROOT_OF_TRUST:
    case OP_SET_ADDITIONAL_ATTEST_INFO:
        for (uint16_t i = 0; i < argc; i++) {
            QCBORItem arg;
            if (QCBORDecode_GetNext(&ctx, &arg) != QCBOR_SUCCESS || !skip_item(&ctx, &arg)) {
                return reject(op, KM_ERR_INVALID_ARGUMENT, "malformed op arg");
            }
        }
        decision = allow(op);
        break;

    default:
        return reject(op, KM_ERR_UNIMPLEMENTED, "unknown opcode blocked");
    }

    if (decision.action == KM_FILTER_REJECT) {
        return decision;
    }

    /* Reject trailing bytes or unclosed containers. */
    if (QCBORDecode_Finish(&ctx) != QCBOR_SUCCESS) {
        return reject(op, KM_ERR_INVALID_ARGUMENT, "trailing or malformed CBOR");
    }
    return decision;
}

void km_filter_note_forwarded(struct km_filter_state *state, uint8_t opcode)
{
    if (!state) return;
    if (opcode == OP_SET_HAL_INFO) {
        state->hal_info_set = true;
    }
}

int km_encode_error_rsp(int32_t error_code, uint8_t *out, size_t cap, size_t *out_len)
{
    if (!out || !out_len) return -1;
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){out, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddInt64(&ctx, error_code);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC encoded;
    if (QCBOREncode_Finish(&ctx, &encoded) != QCBOR_SUCCESS) {
        return -1;
    }
    *out_len = encoded.len;
    return 0;
}

int km_encode_empty_ok_rsp(uint8_t opcode, uint8_t *out, size_t cap, size_t *out_len)
{
    if (!out || !out_len) return -1;
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){out, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddInt64(&ctx, 0);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, opcode);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC encoded;
    if (QCBOREncode_Finish(&ctx, &encoded) != QCBOR_SUCCESS) {
        return -1;
    }
    *out_len = encoded.len;
    return 0;
}

bool km_response_is_ok(const uint8_t *cbor, size_t len)
{
    if (!cbor || len < 3) return false;
    QCBORDecodeContext ctx;
    QCBORDecode_Init(&ctx, (UsefulBufC){cbor, len}, QCBOR_DECODE_MODE_NORMAL);
    QCBORItem top, err;
    if (QCBORDecode_GetNext(&ctx, &top) != QCBOR_SUCCESS ||
        top.uDataType != QCBOR_TYPE_ARRAY || top.val.uCount != 2) {
        return false;
    }
    if (QCBORDecode_GetNext(&ctx, &err) != QCBOR_SUCCESS) {
        return false;
    }
    if (err.uDataType == QCBOR_TYPE_INT64) return err.val.int64 == 0;
    if (err.uDataType == QCBOR_TYPE_UINT64) return err.val.uint64 == 0;
    return false;
}
