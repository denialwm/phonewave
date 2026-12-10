/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host unit tests for keymint-filter.c (no TEE device needed). */
#include "keymint-filter.h"
#include "qcbor/qcbor_encode.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static size_t encode_simple_op(uint8_t *buf, size_t cap, uint8_t op, unsigned n_zero_args)
{
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){buf, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, op);
    QCBOREncode_OpenArray(&ctx);
    for (unsigned i = 0; i < n_zero_args; i++) {
        QCBOREncode_AddUInt64(&ctx, 0);
    }
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC out;
    assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
    return out.len;
}

static size_t encode_generate_key(uint8_t *buf, size_t cap, const int32_t *tags, size_t ntags)
{
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){buf, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, 0x13);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_OpenArray(&ctx); /* key_params */
    for (size_t i = 0; i < ntags; i++) {
        QCBOREncode_OpenArray(&ctx);
        QCBOREncode_AddInt64(&ctx, tags[i]);
        QCBOREncode_AddBool(&ctx, true);
        QCBOREncode_CloseArray(&ctx);
    }
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_OpenArray(&ctx); /* attestation_key = None */
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC out;
    assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
    return out.len;
}

static size_t encode_import_key(uint8_t *buf, size_t cap, int32_t extra_tag)
{
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){buf, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, 0x14);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_OpenArray(&ctx); /* key_params */
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddInt64(&ctx, extra_tag);
    QCBOREncode_AddBool(&ctx, true);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, 1); /* key_format */
    QCBOREncode_AddBytes(&ctx, (UsefulBufC){"abc", 3}); /* key_data */
    QCBOREncode_OpenArray(&ctx); /* attestation_key = None */
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC out;
    assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
    return out.len;
}

static size_t encode_import_wrapped_key(uint8_t *buf, size_t cap, int32_t extra_tag)
{
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){buf, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, 0x15);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddBytes(&ctx, (UsefulBufC){"w", 1});
    QCBOREncode_AddBytes(&ctx, (UsefulBufC){"k", 1});
    QCBOREncode_AddBytes(&ctx, (UsefulBufC){"m", 1});
    QCBOREncode_OpenArray(&ctx); /* unwrapping_params (index 3) */
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddInt64(&ctx, extra_tag);
    QCBOREncode_AddBool(&ctx, true);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_AddInt64(&ctx, 0);
    QCBOREncode_AddInt64(&ctx, 0);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC out;
    assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
    return out.len;
}

static size_t encode_upgrade_key(uint8_t *buf, size_t cap, int32_t extra_tag)
{
    QCBOREncodeContext ctx;
    QCBOREncode_Init(&ctx, (UsefulBuf){buf, cap});
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddUInt64(&ctx, 0x16);
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddBytes(&ctx, (UsefulBufC){"blob", 4});
    QCBOREncode_OpenArray(&ctx); /* upgrade_params (index 1) */
    QCBOREncode_OpenArray(&ctx);
    QCBOREncode_AddInt64(&ctx, extra_tag);
    QCBOREncode_AddBool(&ctx, true);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    QCBOREncode_CloseArray(&ctx);
    UsefulBufC out;
    assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
    return out.len;
}

int main(void)
{
    struct km_filter_state st = {0};
    uint8_t buf[512];
    size_t n;
    struct km_filter_decision d;

    /* 1. Allowed standard ops */
    const uint8_t allowed_ops[] = {
        0x11, 0x12, 0x17, 0x1a, 0x1e, 0x31, 0x32, 0x33, 0x34,
        0x41, 0x42, 0x43, 0x44, 0x51, 0x61, 0x71, 0x72, 0x91
    };
    for (size_t i = 0; i < sizeof(allowed_ops); i++) {
        n = encode_simple_op(buf, sizeof(buf), allowed_ops[i], 0);
        d = km_filter_request(&st, buf, n);
        assert(d.action == KM_FILTER_FORWARD && d.opcode == allowed_ops[i]);
    }
    puts("PASS: standard KeyMint and RKP ops allowed");

    /* 2. Forbidden destructive / provisioning / shared-secret ops */
    const struct { uint8_t op; int32_t err; } blocked[] = {
        {0x18, KM_ERR_UNIMPLEMENTED},            /* DeleteAllKeys */
        {0x19, KM_ERR_UNIMPLEMENTED},            /* DestroyAttestationIds */
        {0x1d, KM_ERR_STORAGE_KEY_UNSUPPORTED},  /* ConvertStorageKeyToEphemeral */
        {0x52, KM_ERR_UNIMPLEMENTED},            /* SharedSecretComputeSharedSecret */
        {0x73, KM_ERR_UNIMPLEMENTED},            /* SendRootOfTrust */
        {0x82, KM_ERR_UNIMPLEMENTED},            /* SetBootInfo */
        {0x83, KM_ERR_UNIMPLEMENTED},            /* SetAttestationIds */
        {0xff, KM_ERR_UNIMPLEMENTED},            /* Unknown */
    };
    for (size_t i = 0; i < sizeof(blocked) / sizeof(*blocked); i++) {
        n = encode_simple_op(buf, sizeof(buf), blocked[i].op, 0);
        d = km_filter_request(&st, buf, n);
        assert(d.action == KM_FILTER_REJECT && d.error_code == blocked[i].err);
    }
    puts("PASS: destructive, provisioning, and unknown ops blocked");

    /* 3. KeyParam filtering across GenerateKey, ImportKey, ImportWrappedKey, UpgradeKey */
    const int32_t safe_tags[] = {536870913, 268435458, 1879048695}; /* Purpose, Algorithm, NoAuthRequired */
    n = encode_generate_key(buf, sizeof(buf), safe_tags, 3);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_FORWARD);

    const int32_t rr_tags[] = {536870913, 1879048495}; /* RollbackResistance */
    n = encode_generate_key(buf, sizeof(buf), rr_tags, 2);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_REJECT && d.error_code == KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE);

    const int32_t sk_tags[] = {1879048914}; /* StorageKey */
    n = encode_generate_key(buf, sizeof(buf), sk_tags, 1);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_REJECT && d.error_code == KM_ERR_STORAGE_KEY_UNSUPPORTED);

    const int32_t bl_tags[] = {1879048494}; /* BootloaderOnly */
    n = encode_generate_key(buf, sizeof(buf), bl_tags, 1);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_REJECT && d.error_code == KM_ERR_UNSUPPORTED_TAG);

    const int32_t eb_tags[] = {1879048497}; /* EarlyBootOnly */
    n = encode_generate_key(buf, sizeof(buf), eb_tags, 1);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_REJECT && d.error_code == KM_ERR_UNSUPPORTED_TAG);

    n = encode_import_key(buf, sizeof(buf), 1879048495);
    assert(km_filter_request(&st, buf, n).error_code == KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE);
    n = encode_import_key(buf, sizeof(buf), 1879048695);
    assert(km_filter_request(&st, buf, n).action == KM_FILTER_FORWARD);

    n = encode_import_wrapped_key(buf, sizeof(buf), 1879048495);
    assert(km_filter_request(&st, buf, n).error_code == KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE);
    n = encode_import_wrapped_key(buf, sizeof(buf), 1879048695);
    assert(km_filter_request(&st, buf, n).action == KM_FILTER_FORWARD);

    n = encode_upgrade_key(buf, sizeof(buf), 1879048495);
    assert(km_filter_request(&st, buf, n).error_code == KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE);
    n = encode_upgrade_key(buf, sizeof(buf), 1879048695);
    assert(km_filter_request(&st, buf, n).action == KM_FILTER_FORWARD);
    puts("PASS: RollbackResistance, StorageKey, BootloaderOnly, EarlyBootOnly blocked across all key ops");

    /* 4. Idempotent SetHalInfo and synthetic EarlyBootEnded */
    n = encode_simple_op(buf, sizeof(buf), 0x1c, 0);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_SYNTHETIC_OK && d.opcode == 0x1c);

    n = encode_simple_op(buf, sizeof(buf), 0x81, 3);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_FORWARD && d.opcode == 0x81);
    km_filter_note_forwarded(&st, 0x81);
    d = km_filter_request(&st, buf, n);
    assert(d.action == KM_FILTER_SYNTHETIC_OK && d.opcode == 0x81);

    /* SetHalVersion validation */
    {
        QCBOREncodeContext ctx;
        QCBOREncode_Init(&ctx, (UsefulBuf){buf, sizeof(buf)});
        QCBOREncode_OpenArray(&ctx);
        QCBOREncode_AddUInt64(&ctx, 0x84);
        QCBOREncode_OpenArray(&ctx);
        QCBOREncode_AddUInt64(&ctx, 400);
        QCBOREncode_CloseArray(&ctx);
        QCBOREncode_CloseArray(&ctx);
        UsefulBufC out;
        assert(QCBOREncode_Finish(&ctx, &out) == QCBOR_SUCCESS);
        assert(km_filter_request(&st, buf, out.len).action == KM_FILTER_FORWARD);
    }
    n = encode_simple_op(buf, sizeof(buf), 0x84, 1); /* version=0 -> invalid */
    assert(km_filter_request(&st, buf, n).action == KM_FILTER_REJECT);
    puts("PASS: SetHalInfo idempotence, EarlyBootEnded synthesis, SetHalVersion validation");

    /* 5. Malformed CBOR, indefinite-length arrays, trailing bytes */
    assert(km_filter_request(&st, NULL, 0).action == KM_FILTER_REJECT);
    assert(km_filter_request(&st, buf, 0).action == KM_FILTER_REJECT);
    n = encode_simple_op(buf, sizeof(buf), 0x11, 0);
    buf[n] = 0x00; /* trailing garbage */
    assert(km_filter_request(&st, buf, n + 1).action == KM_FILTER_REJECT);
    const uint8_t indef[] = {0x82, 0x11, 0x9f, 0xff}; /* [0x11, [_ ]] */
    assert(km_filter_request(&st, indef, sizeof(indef)).action == KM_FILTER_REJECT);
    puts("PASS: malformed, truncated, indefinite-length, and trailing-byte CBOR rejected");

    /* 6. Response helpers */
    uint8_t rsp[32];
    size_t rlen = 0;
    assert(km_encode_error_rsp(KM_ERR_ROLLBACK_RESISTANCE_UNAVAILABLE, rsp, sizeof(rsp), &rlen) == 0);
    assert(rlen == 4 && rsp[0] == 0x82 && rsp[1] == 0x38 && rsp[2] == 66 && rsp[3] == 0x80);
    assert(!km_response_is_ok(rsp, rlen));
    assert(km_encode_empty_ok_rsp(0x1c, rsp, sizeof(rsp), &rlen) == 0);
    assert(km_response_is_ok(rsp, rlen));
    puts("PASS: kmr-wire error and empty-Ok response encoding");
    return 0;
}
