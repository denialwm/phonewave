/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host unit tests for km-messages.c and keymint-config.c (run under ASan/UBSan). */
#include "keymint-config.h"
#include "km-messages.h"

#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

static uint32_t rd32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static uint64_t rd64(const uint8_t *p)
{
	return rd32(p) | ((uint64_t)rd32(p + 4) << 32);
}

static void put32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static void put64(uint8_t *p, uint64_t v)
{
	put32(p, (uint32_t)v);
	put32(p + 4, (uint32_t)(v >> 32));
}

static void test_command_allowlist(void)
{
	/* Allowed subset only. */
	assert(km_command_allowed(KM_CMD_GENERATE_KEY));
	assert(km_command_allowed(KM_CMD_BEGIN_OPERATION));
	assert(km_command_allowed(KM_CMD_UPDATE_OPERATION));
	assert(km_command_allowed(KM_CMD_FINISH_OPERATION));
	assert(km_command_allowed(KM_CMD_ABORT_OPERATION));
	assert(km_command_allowed(KM_CMD_UPGRADE_KEY));
	assert(km_command_allowed(KM_CMD_CONFIGURE));
	assert(km_command_allowed(KM_CMD_GET_HMAC_SHARING_PARAMETERS));
	assert(km_command_allowed(KM_CMD_COMPUTE_SHARED_HMAC));
	assert(km_command_allowed(KM_CMD_DELETE_KEY));
	assert(km_command_allowed(KM_CMD_GET_VERSION_2));
	assert(km_command_allowed(KM_CMD_GENERATE_TIMESTAMP_TOKEN));
	assert(km_command_allowed(KM_CMD_CONFIGURE_VENDOR_PATCHLEVEL));
	assert(km_command_allowed(KM_CMD_GET_HW_INFO));
	assert(km_command_allowed(KM_CMD_BEANPOD_CONFIGURE_BOOT_PATCHLEVEL));

	/* Refused destructive, provisioning, lifecycle, and unknown commands. */
	const uint32_t denied[] = {
		5u << 2,   /* ImportKey */
		6u << 2,   /* ExportKey */
		7u << 2,   /* GetVersion */
		8u << 2,   /* AddRngEntropy */
		15u << 2,  /* GetKeyCharacteristics */
		16u << 2,  /* AttestKey */
		21u << 2,  /* VerifyAuthorization */
		23u << 2,  /* DeleteAllKeys */
		24u << 2,  /* DestroyAttestationIds */
		25u << 2,  /* ImportWrappedKey */
		26u << 2,  /* DeviceLocked */
		27u << 2,  /* EarlyBootEnded */
		29u << 2,  /* GenerateRkpKey */
		30u << 2,  /* GenerateCsr */
		34u << 2,  /* GetRootOfTrust */
		36u << 2,  /* GenerateCsrV2 */
		0x1u,
		0xdeadbeefu,
		0xffffffffu,
	};
	for (size_t i = 0; i < sizeof(denied) / sizeof(denied[0]); i++)
		assert(!km_command_allowed(denied[i]));
}

static void test_forbidden_tags(void)
{
	const uint32_t forbidden[] = {
		KM_TAG_BOOTLOADER_ONLY,
		KM_TAG_ROLLBACK_RESISTANCE,
		KM_TAG_EARLY_BOOT_ONLY,
		KM_TAG_NO_AUTH_REQUIRED,
		KM_TAG_AUTH_TIMEOUT,
		KM_TAG_ROLLBACK_RESISTANT,
		KM_TAG_STORAGE_KEY,
	};
	uint8_t buf[256];
	size_t out_len = 0;

	for (size_t i = 0; i < sizeof(forbidden) / sizeof(forbidden[0]); i++) {
		assert(km_tag_forbidden(forbidden[i]));
		struct km_param p = { .tag = forbidden[i], .u64 = 1 };
		assert(km_encode_authset(buf, sizeof(buf), &p, 1, &out_len) == -EPERM);
	}

	assert(!km_tag_forbidden(KM_TAG_ALGORITHM));
	assert(!km_tag_forbidden(KM_TAG_USER_SECURE_ID));
	assert(!km_tag_forbidden(KM_TAG_AUTH_TOKEN));
}

static void test_configure_encodings(void)
{
	struct keymint_boot_config cfg = {
		.os_version = 140000u,
		.os_patchlevel = 202410u,
		.vendor_patchlevel = 20241005u,
		.boot_patchlevel = 20241001u,
		.brand = "Lenovo",
		.manufacturer = "LENOVO",
		.model = "TB373FU",
		.device = "TB373FU",
	};
	uint8_t buf[512];
	size_t len = 0;

	assert(km_encode_configure_beanpod(buf, sizeof(buf), &cfg, &len) == 0);
	assert(len == KM_BEANPOD_CONFIGURE_SIZE);
	assert(rd32(buf + 0) == 140000u);
	assert(rd32(buf + 4) == 202410u);
	assert(strcmp((const char *)(buf + 8), "Lenovo") == 0);
	assert(strcmp((const char *)(buf + 8 + 92), "LENOVO") == 0);
	assert(strcmp((const char *)(buf + 8 + 184), "Lenovo") == 0);
	assert(strcmp((const char *)(buf + 8 + 276), "TB373FU") == 0);
	assert(strcmp((const char *)(buf + 8 + 368), "TB373FU") == 0);
	assert(km_encode_configure_beanpod(buf, 100, &cfg, &len) == -EMSGSIZE);

	assert(km_encode_configure_std(buf, sizeof(buf), 140000u, 202410u, &len) == 0);
	assert(len == 8);
	assert(rd32(buf) == 140000u && rd32(buf + 4) == 202410u);
}

static void test_hw_info_and_hmac_vectors(void)
{
	/* Real 58-byte GetHwInfo response captured from Beanpod KeyMint 3. */
	const uint8_t hw_rsp[] = {
		0x00, 0x00, 0x00, 0x00, /* error = 0 */
		0x03, 0x00, 0x00, 0x00, /* version = 3 */
		0x07, 0x00, 0x00, 0x00, 'B', 'e', 'a', 'n', 'p', 'o', 'd',
		0x00, 0x00, 0x00, 0x00, /* curve = 0 */
		0x1b, 0x00, 0x00, 0x00,
		'B', 'e', 'a', 'n', 'p', 'o', 'd', ' ', 'I', 'S', 'E', 'E', ' ',
		'I', 'm', 'p', 'l', 'e', 'm', 'e', 'n', 't', 'a', 't', 'i', 'o', 'n',
		0x14, 0x00, 0x00, 0x00, /* supported_num_keys_in_csr = 20 */
	};
	int32_t km_err = -1;
	struct keymint_hw_info info;
	assert(km_decode_hw_info_rsp(hw_rsp, sizeof(hw_rsp), &km_err, &info) == 0);
	assert(km_err == 0);
	assert(info.version == 3u);
	assert(strcmp(info.author, "Beanpod") == 0);
	assert(strcmp(info.name, "Beanpod ISEE Implementation") == 0);

	/* Truncated hw_info must fail with -EPROTO. */
	assert(km_decode_hw_info_rsp(hw_rsp, 14, &km_err, &info) == -EPROTO);

	/* Real 60-byte GenerateTimestampToken response. */
	const uint8_t ts_rsp[] = {
		0x00, 0x00, 0x00, 0x00,
		0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
		0xe2, 0xd8, 0xaa, 0x01, 0x00, 0x00, 0x00, 0x00,
		0x01, 0x00, 0x00, 0x00,
		0x20, 0x00, 0x00, 0x00,
		0x4e, 0x0c, 0xa5, 0x88, 0x14, 0x2c, 0x36, 0x35,
		0x3b, 0x5d, 0xf1, 0xdb, 0xe4, 0xce, 0x6d, 0xea,
		0x1b, 0x45, 0x05, 0x7f, 0x9c, 0xd6, 0xf5, 0x91,
		0x6e, 0x3c, 0x14, 0x6c, 0x1c, 0x5c, 0x3a, 0x58,
	};
	struct km_timestamp_token tok;
	assert(km_decode_timestamp_rsp(ts_rsp, sizeof(ts_rsp), &km_err, &tok) == 0);
	assert(tok.challenge == 0u && tok.timestamp == 0x01aad8e2u && tok.security_level == 1u);
	assert(tok.mac[0] == 0x4e && tok.mac[31] == 0x58);

	/* All-zero MAC must be rejected. */
	uint8_t zero_mac[sizeof(ts_rsp)];
	memcpy(zero_mac, ts_rsp, sizeof(ts_rsp));
	memset(zero_mac + 28, 0, 32);
	assert(km_decode_timestamp_rsp(zero_mac, sizeof(zero_mac), &km_err, &tok) == -EPROTO);

	/* GetHmacSharingParameters + ComputeSharedHmac round-trip. */
	const uint8_t hmac_rsp[] = {
		0x00, 0x00, 0x00, 0x00,
		0x00, 0x00, 0x00, 0x00, /* empty seed */
		0x37, 0xb3, 0xdf, 0x58, 0x2e, 0x10, 0x84, 0xde,
		0x65, 0xa7, 0x25, 0x61, 0x57, 0xaf, 0xc4, 0x42,
		0xac, 0xf6, 0x12, 0x30, 0xf0, 0xa3, 0x78, 0x33,
		0x1f, 0x85, 0xb5, 0x63, 0x32, 0xa3, 0xc3, 0x2d,
	};
	struct km_hmac_params hp;
	assert(km_decode_hmac_params_rsp(hmac_rsp, sizeof(hmac_rsp), &km_err, &hp) == 0);
	assert(hp.seed_size == 0u && hp.nonce[0] == 0x37 && hp.nonce[31] == 0x2d);

	uint8_t req[128];
	size_t req_len = 0;
	assert(km_encode_compute_shared_hmac_req(req, sizeof(req), &hp, &req_len) == 0);
	assert(req_len == 40u);
	assert(rd32(req) == 1u && rd32(req + 4) == 0u);
	assert(memcmp(req + 8, hp.nonce, 32) == 0);
}

static void test_generate_and_ops(void)
{
	uint8_t buf[512];
	size_t len = 0;
	const uint64_t sid = UINT64_C(0x1122334455667788);

	/* GenerateKey requires non-zero SID and message_version 3 or 4. */
	assert(km_encode_generate_disk_key_req(buf, sizeof(buf), 4, 0, 1000, &len) == -EINVAL);
	assert(km_encode_generate_disk_key_req(buf, sizeof(buf), 2, sid, 1000, &len) == -EINVAL);
	assert(km_encode_generate_disk_key_req(buf, sizeof(buf), 4, sid, 1000, &len) == 0);
	/* v4 adds 4 (empty attest blob) + 12 (empty authset) + 4 (empty issuer) = 20 bytes over v3. */
	size_t len_v3 = 0;
	assert(km_encode_generate_disk_key_req(buf, sizeof(buf), 3, sid, 1000, &len_v3) == 0);
	assert(len == len_v3 + 20u);

	/* Construct a valid GenerateKeyResponse (v4) and verify enforced tag checks. */
	uint8_t rsp[512];
	size_t p = 0;
	put32(rsp + p, 0); p += 4; /* error = 0 */
	put32(rsp + p, 4); p += 4; /* key blob len */
	rsp[p++] = 0xde; rsp[p++] = 0xad; rsp[p++] = 0xbe; rsp[p++] = 0xef;
	/* enforced authset: USER_SECURE_ID=sid, USER_AUTH_TYPE=PASSWORD */
	struct km_param enf[] = {
		{ .tag = KM_TAG_USER_SECURE_ID, .u64 = sid },
		{ .tag = KM_TAG_USER_AUTH_TYPE, .u64 = KM_HW_AUTH_PASSWORD },
	};
	size_t as_len = 0;
	assert(km_encode_authset(rsp + p, sizeof(rsp) - p, enf, 2, &as_len) == 0);
	p += as_len;
	/* unenforced authset (empty) */
	assert(km_encode_authset(rsp + p, sizeof(rsp) - p, NULL, 0, &as_len) == 0);
	p += as_len;
	/* cert chain count = 0 */
	put32(rsp + p, 0); p += 4;

	int32_t km_err = -1;
	struct keymint_key_blob kb;
	assert(km_decode_generate_key_rsp(rsp, p, 4, sid, &km_err, &kb) == 0);
	assert(kb.size == 4 && kb.data[0] == 0xde && kb.data[3] == 0xef);

	/* Wrong expected SID must be rejected. */
	assert(km_decode_generate_key_rsp(rsp, p, 4, sid + 1, &km_err, &kb) == -EPROTO);
	assert(kb.size == 0);

	/* Begin ENCRYPT forbids nonce_in; DECRYPT requires nonce_in. */
	kb.size = 4;
	memcpy(kb.data, "\x01\x02\x03\x04", 4);
	uint8_t nonce[KEYMINT_GCM_NONCE_SIZE] = { 1,2,3,4,5,6,7,8,9,10,11,12 };
	assert(km_encode_begin_gcm_req(buf, sizeof(buf), KEYMINT_PURPOSE_ENCRYPT, &kb, nonce, &len) == -EINVAL);
	assert(km_encode_begin_gcm_req(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT, &kb, NULL, &len) == -EINVAL);
	assert(km_encode_begin_gcm_req(buf, sizeof(buf), KEYMINT_PURPOSE_ENCRYPT, &kb, NULL, &len) == 0);
	assert(rd32(buf) == KEYMINT_PURPOSE_ENCRYPT && rd32(buf + 4) == 4u);
	assert(km_encode_begin_gcm_req(buf, sizeof(buf), KEYMINT_PURPOSE_DECRYPT, &kb, nonce, &len) == 0);
	assert(rd32(buf) == KEYMINT_PURPOSE_DECRYPT);

	/* Decode Begin ENCRYPT response with NONCE tag. */
	p = 0;
	put32(rsp + p, 0); p += 4;
	put64(rsp + p, UINT64_C(0x71d1ac274a04a25e)); p += 8;
	struct km_param out_p = { .tag = KM_TAG_NONCE, .bytes = nonce, .bytes_len = 12 };
	assert(km_encode_authset(rsp + p, sizeof(rsp) - p, &out_p, 1, &as_len) == 0);
	p += as_len;
	uint64_t handle = 0;
	uint8_t got_nonce[12] = { 0 };
	assert(km_decode_begin_gcm_rsp(rsp, p, KEYMINT_PURPOSE_ENCRYPT, &km_err,
				       &handle, got_nonce) == 0);
	assert(handle == UINT64_C(0x71d1ac274a04a25e));
	assert(memcmp(got_nonce, nonce, 12) == 0);

	/* Verify FinishOperationRequest wire order: op_handle, empty signature, authset, input. */
	uint8_t hat[KEYMINT_HAT_SIZE];
	memset(hat, 0x5a, sizeof(hat));
	const uint8_t aad[] = "aad";
	const uint8_t inp[] = "hello";
	assert(km_encode_finish_req(buf, sizeof(buf), 4, handle,
				    aad, 3, inp, 5, hat, &len) == 0);
	assert(rd64(buf) == handle);
	assert(rd32(buf + 8) == 0u); /* empty signature */
	/* input blob must be the final 4 + 5 = 9 bytes */
	assert(rd32(buf + len - 9) == 5u);
	assert(memcmp(buf + len - 5, "hello", 5) == 0);

	/* Keymaster error mapping: -26 -> -EACCES, -30 -> -EBADMSG, -62 -> -ESTALE. */
	uint8_t err_rsp[4];
	put32(err_rsp, (uint32_t)(int32_t)KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED);
	size_t out_sz = 99;
	uint8_t out_buf[16];
	assert(km_decode_finish_rsp(err_rsp, 4, &km_err, out_buf, sizeof(out_buf), &out_sz) == -EACCES);
	assert(km_err == -26 && out_sz == 0);

	put32(err_rsp, (uint32_t)(int32_t)KEYMINT_ERR_VERIFICATION_FAILED);
	assert(km_decode_finish_rsp(err_rsp, 4, &km_err, out_buf, sizeof(out_buf), &out_sz) == -EBADMSG);
	assert(km_err == -30);

	put32(err_rsp, (uint32_t)(int32_t)KEYMINT_ERR_KEY_REQUIRES_UPGRADE);
	assert(km_decode_begin_gcm_rsp(err_rsp, 4, KEYMINT_PURPOSE_DECRYPT, &km_err, &handle, NULL) == -ESTALE);
	assert(km_err == -62);

	/* UpgradeKey empty blob = already up to date. */
	uint8_t up_rsp[8] = { 0 };
	assert(km_decode_upgrade_key_rsp(up_rsp, 8, &km_err, &kb) == 0);
	assert(kb.size == 0);
}

static void test_malformed_authset_bounds(void)
{
	/* Indirect offset/length out of bounds in AuthorizationSet must fail cleanly. */
	uint8_t bad[4 + 8 + 4 + 4 + 8 + 12];
	size_t p = 0;
	put32(bad + p, 0); p += 4;           /* error = 0 */
	put64(bad + p, 0x1234); p += 8;      /* op_handle */
	put32(bad + p, 4); p += 4;           /* indirect_size = 4 */
	bad[p++] = 1; bad[p++] = 2; bad[p++] = 3; bad[p++] = 4;
	put32(bad + p, 1); p += 4;           /* count = 1 */
	put32(bad + p, 12); p += 4;          /* elems_size = 12 */
	put32(bad + p, KM_TAG_NONCE); p += 4;
	put32(bad + p, 12); p += 4;          /* len = 12 > indirect_size (4)! */
	put32(bad + p, 0); p += 4;           /* offset = 0 */

	int32_t km_err = 0;
	uint64_t handle = 0;
	uint8_t nonce[12];
	assert(km_decode_begin_gcm_rsp(bad, p, KEYMINT_PURPOSE_ENCRYPT, &km_err,
				       &handle, nonce) == -EPROTO);
}

static void test_config_parsers(void)
{
	struct keymint_boot_config cfg = { 0 };
	const char *bp =
		"# vendor build.prop\n"
		"ro.product.vendor.brand=alps\n"
		"ro.vendor.build.version.release=14\n"
		"ro.vendor.build.security_patch=2024-10-05\n"
		"ro.product.vendor.brand=Lenovo\n"
		"ro.product.vendor.manufacturer=LENOVO\n"
		"ro.product.vendor.model=TB373FU\n"
		"ro.product.vendor.device=TB373FU\n";

	assert(keymint_config_parse_build_prop(bp, &cfg) == 0);
	assert(cfg.os_version == 140000u);
	assert(cfg.os_patchlevel == 202410u);
	assert(cfg.vendor_patchlevel == 20241005u);
	assert(cfg.boot_patchlevel == 20241001u);
	assert(strcmp(cfg.brand, "Lenovo") == 0);
	assert(strcmp(cfg.manufacturer, "LENOVO") == 0);
	assert(strcmp(cfg.model, "TB373FU") == 0);
	assert(strcmp(cfg.device, "TB373FU") == 0);

	/* Explicit tail keymint.conf overrides build.prop. */
	struct keymint_boot_config cfg2 = { 0 };
	const char *conf =
		"# pinned tail config\n"
		"os_version = 150000\n"
		"os_patchlevel = 202506\n"
		"vendor_patchlevel = 20250605\n";
	assert(keymint_config_parse_conf(conf, &cfg2) == 0);
	assert(keymint_config_parse_build_prop(bp, &cfg2) == 0);
	assert(cfg2.os_version == 150000u);
	assert(cfg2.os_patchlevel == 202506u);
	assert(cfg2.vendor_patchlevel == 20250605u);
	assert(strcmp(cfg2.brand, "Lenovo") == 0);

	/* Unknown key in keymint.conf must fail. */
	assert(keymint_config_parse_conf("bogus=1\n", &cfg2) == -EINVAL);
	assert(!cfg2.os_patchlevel_yyyymm);
	assert(keymint_config_parse_conf("os_patchlevel_yyyymm=1\n", &cfg2) == 0);
	assert(cfg2.os_patchlevel_yyyymm);
	assert(keymint_config_parse_conf("os_patchlevel_yyyymm=2\n", &cfg2) == -EINVAL);
}

int main(void)
{
	test_command_allowlist();
	test_forbidden_tags();
	test_configure_encodings();
	test_hw_info_and_hmac_vectors();
	test_generate_and_ops();
	test_malformed_authset_bounds();
	test_config_parsers();
	printf("test_km_messages: all tests passed\n");
	return 0;
}
