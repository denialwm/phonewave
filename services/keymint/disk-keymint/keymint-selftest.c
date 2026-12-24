/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* TEE-agnostic on-device verification for a KeyMint disk-key backend. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "keymint-config.h"
#include "selftest-gk.h"

#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/random.h>

/* Isolated test UIDs, disjoint from GATEKEEPER_NATIVE_UID (941003). */
#define TEST_GK_UID_A		941999u
#define TEST_GK_UID_B		941998u
#define TEST_GK_UID_THROTTLE	941997u

static int fail(const char *step, int ret, const struct keymint_result *r)
{
	fprintf(stderr, "FAIL [%s]: ret=%d (%s)", step, ret, strerror(-ret));
	if (r)
		fprintf(stderr, " stage=%s exchange=%d km=%d",
			r->stage ? r->stage : "?", r->exchange_status, r->km_error);
	fprintf(stderr, "\n");
	return 1;
}

int main(int argc, char **argv)
{
	bool test_throttle = true;
	for (int i = 1; i < argc; i++) {
		if (!strcmp(argv[i], "--no-throttle")) {
			test_throttle = false;
		} else {
			fprintf(stderr, "usage: %s [--no-throttle]\n", argv[0]);
			return 2;
		}
	}

	struct keymint_boot_config cfg = { 0 };
	int ret = 0;
#ifndef KEYMINT_NO_BOOT_CONFIG
	ret = keymint_config_load(&cfg);
	if (ret)
		return fail("config load", ret, NULL);
#endif

	struct keymint_backend *km = NULL;
	ret = keymint_backend_open(&km);
	if (ret)
		return fail("keymint open", ret, NULL);

	struct selftest_gk *gk = NULL;
	ret = selftest_gk_open(&gk);
	if (ret) {
		keymint_backend_close(km);
		return fail("gatekeeper open", ret, NULL);
	}

	int status = 1;
	struct keymint_key_blob key = { 0 };
	struct keymint_key_blob upgraded = { 0 };
	struct keymint_result res = { 0 };
	struct keymint_hw_info info = { 0 };

	/* 1. Idempotent boot setup (twice). */
	ret = keymint_backend_setup(km, &cfg, &info, &res);
	if (ret) {
		fail("setup 1", ret, &res);
		goto out;
	}
	ret = keymint_backend_setup(km, &cfg, &info, &res);
	if (ret) {
		fail("setup 2 (idempotency)", ret, &res);
		goto out;
	}
	printf("PASS: boot setup idempotent (KeyMint v%u, %s / %s)\n",
	       info.version, info.author, info.name);

	/* 2. Enroll two isolated test Gatekeeper identities. */
	uint8_t hdl_a[SELFTEST_GK_HANDLE_MAX], hdl_b[SELFTEST_GK_HANDLE_MAX];
	size_t hdl_a_sz = 0, hdl_b_sz = 0;
	uint64_t sid_a = 0, sid_b = 0;
	ret = selftest_gk_enroll(gk, TEST_GK_UID_A, "246810",
				 hdl_a, &hdl_a_sz, &sid_a);
	if (ret) {
		fail("enroll test uid A", ret, NULL);
		goto out;
	}
	ret = selftest_gk_enroll(gk, TEST_GK_UID_B, "135790",
				 hdl_b, &hdl_b_sz, &sid_b);
	if (ret) {
		fail("enroll test uid B", ret, NULL);
		goto out;
	}
	if (!sid_a || !sid_b || sid_a == sid_b) {
		fail("distinct test SIDs", -EPROTO, NULL);
		goto out;
	}
	printf("PASS: enrolled isolated Gatekeeper test identities\n");

	/* As phonewave-encryption does, verify before making the key: Qualcomm's
	 * keymaster64 unlocks the user's secret at the first verify since boot.
	 * Before it, BEGIN answers -26, and on SM6225 a key made then is
	 * refused for good (-33). */
	uint8_t hat_first[KEYMINT_HAT_SIZE] = { 0 };
	ret = selftest_gk_verify(gk, TEST_GK_UID_A, hdl_a, hdl_a_sz, 0,
				 "246810", hat_first, NULL);
	keymint_clear(hat_first, sizeof(hat_first));
	if (ret) {
		fail("first gatekeeper verify", ret, NULL);
		goto out;
	}

	/* 3. Generate AES-256-GCM auth-bound key (bound to sid_a). */
	ret = keymint_backend_generate_key(km, sid_a, &key, &res);
	if (ret) {
		fail("generate_key", ret, &res);
		goto out;
	}
	printf("PASS: generated auth-bound AES-256-GCM key (%zu bytes)\n", key.size);

	/* 4. Encrypt a 32-byte random test disk key with AAD (Update + Finish). */
	uint8_t disk_key[32];
	if (getrandom(disk_key, sizeof(disk_key), 0) != (ssize_t)sizeof(disk_key)) {
		fail("getrandom", -errno, NULL);
		goto del_key;
	}
	const uint8_t aad[] = "phonewave-keymint-selftest-v1";
	uint64_t op_enc = 0;
	uint8_t nonce[KEYMINT_GCM_NONCE_SIZE] = { 0 };
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_ENCRYPT, &key, NULL,
				    &op_enc, nonce, &res);
	if (ret) {
		fail("begin encrypt", ret, &res);
		goto del_key;
	}

	uint8_t hat_enc[KEYMINT_HAT_SIZE] = { 0 };
	ret = selftest_gk_verify(gk, TEST_GK_UID_A, hdl_a, hdl_a_sz, op_enc,
				 "246810", hat_enc, NULL);
	if (ret) {
		keymint_backend_abort(km, op_enc, NULL);
		fail("gatekeeper verify for encrypt", ret, NULL);
		goto del_key;
	}

	uint8_t ct[64] = { 0 };
	size_t consumed = 0, ct1 = 0, ct2 = 0;
	ret = keymint_backend_update(km, op_enc, aad, sizeof(aad) - 1,
				     disk_key, 16, hat_enc, &consumed,
				     ct, sizeof(ct), &ct1, &res);
	if (ret || consumed != 16) {
		keymint_backend_abort(km, op_enc, NULL);
		fail("update encrypt", ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	ret = keymint_backend_finish(km, op_enc, NULL, 0,
				     disk_key + 16, 16, hat_enc,
				     ct + ct1, sizeof(ct) - ct1, &ct2, &res);
	if (ret || ct1 + ct2 != sizeof(disk_key) + KEYMINT_GCM_TAG_SIZE) {
		fail("finish encrypt", ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	size_t ct_len = ct1 + ct2;
	printf("PASS: sealed 32-byte key with fresh Gatekeeper token (%zu bytes)\n",
	       ct_len);

	/* 5a. Decrypt WITHOUT token must fail with -EACCES (-26). */
	uint64_t op = 0;
	uint8_t pt[64] = { 0 };
	size_t pt_len = 0;
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin decrypt (no token)", ret, &res);
		goto del_key;
	}
	ret = keymint_backend_finish(km, op, aad, sizeof(aad) - 1, ct, ct_len,
				     NULL, pt, sizeof(pt), &pt_len, &res);
	if (ret != -EACCES || res.km_error != KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED) {
		keymint_backend_abort(km, op, NULL);
		fail("decrypt without token (expected -EACCES/-26)",
		     ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	keymint_backend_abort(km, op, NULL);
	printf("PASS: decrypt without token rejected (km=%d)\n", res.km_error);

	/* 5b. Decrypt WITH stale token (hat_enc) must fail with -EACCES (-26). */
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin decrypt (stale token)", ret, &res);
		goto del_key;
	}
	ret = keymint_backend_finish(km, op, aad, sizeof(aad) - 1, ct, ct_len,
				     hat_enc, pt, sizeof(pt), &pt_len, &res);
	if (ret != -EACCES || res.km_error != KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED) {
		keymint_backend_abort(km, op, NULL);
		fail("decrypt with stale token (expected -EACCES/-26)",
		     ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	keymint_backend_abort(km, op, NULL);
	printf("PASS: decrypt with stale token rejected (km=%d)\n", res.km_error);

	/* 5c. Decrypt WITH another secure ID's fresh token (sid_b) must fail. */
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin decrypt (other SID)", ret, &res);
		goto del_key;
	}
	uint8_t hat_b[KEYMINT_HAT_SIZE] = { 0 };
	ret = selftest_gk_verify(gk, TEST_GK_UID_B, hdl_b, hdl_b_sz, op,
				 "135790", hat_b, NULL);
	if (ret) {
		keymint_backend_abort(km, op, NULL);
		fail("gatekeeper verify uid B", ret, NULL);
		goto del_key;
	}
	ret = keymint_backend_finish(km, op, aad, sizeof(aad) - 1, ct, ct_len,
				     hat_b, pt, sizeof(pt), &pt_len, &res);
	if (ret != -EACCES || res.km_error != KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED) {
		keymint_backend_abort(km, op, NULL);
		fail("decrypt with other SID token (expected -EACCES/-26)",
		     ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	keymint_backend_abort(km, op, NULL);
	printf("PASS: decrypt with other secure ID token rejected (km=%d)\n",
	       res.km_error);

	/* 5d. Decrypt WITH tampered ciphertext + valid fresh sid_a token must fail. */
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin decrypt (tampered)", ret, &res);
		goto del_key;
	}
	uint8_t hat_t[KEYMINT_HAT_SIZE] = { 0 };
	ret = selftest_gk_verify(gk, TEST_GK_UID_A, hdl_a, hdl_a_sz, op,
				 "246810", hat_t, NULL);
	if (ret) {
		keymint_backend_abort(km, op, NULL);
		fail("gatekeeper verify tampered test", ret, NULL);
		goto del_key;
	}
	uint8_t bad_ct[64];
	memcpy(bad_ct, ct, ct_len);
	bad_ct[0] ^= 0x01;
	ret = keymint_backend_finish(km, op, aad, sizeof(aad) - 1, bad_ct, ct_len,
				     hat_t, pt, sizeof(pt), &pt_len, &res);
	if (ret != -EBADMSG || res.km_error != KEYMINT_ERR_VERIFICATION_FAILED) {
		keymint_backend_abort(km, op, NULL);
		fail("decrypt tampered ciphertext (expected -EBADMSG/-30)",
		     ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	printf("PASS: tampered ciphertext rejected (km=%d)\n", res.km_error);

	/* 6. Decrypt WITH fresh sid_a token (Update + Finish) must match disk_key. */
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin decrypt (valid)", ret, &res);
		goto del_key;
	}
	uint8_t hat_ok[KEYMINT_HAT_SIZE] = { 0 };
	ret = selftest_gk_verify(gk, TEST_GK_UID_A, hdl_a, hdl_a_sz, op,
				 "246810", hat_ok, NULL);
	if (ret) {
		keymint_backend_abort(km, op, NULL);
		fail("gatekeeper verify valid decrypt", ret, NULL);
		goto del_key;
	}
	size_t pt1 = 0, pt2 = 0;
	ret = keymint_backend_update(km, op, aad, sizeof(aad) - 1,
				     ct, 16, hat_ok, &consumed,
				     pt, sizeof(pt), &pt1, &res);
	if (ret || consumed != 16) {
		keymint_backend_abort(km, op, NULL);
		fail("update decrypt", ret ? ret : -EPROTO, &res);
		goto del_key;
	}
	ret = keymint_backend_finish(km, op, NULL, 0,
				     ct + 16, ct_len - 16, hat_ok,
				     pt + pt1, sizeof(pt) - pt1, &pt2, &res);
	if (ret || pt1 + pt2 != sizeof(disk_key) ||
	    memcmp(pt, disk_key, sizeof(disk_key)) != 0) {
		fail("finish decrypt match", ret ? ret : -EBADMSG, &res);
		goto del_key;
	}
	printf("PASS: decrypt with fresh Gatekeeper token recovered exact 32-byte key\n");

	/* 7. Explicit Abort on open operation. */
	ret = keymint_backend_begin(km, KEYMINT_PURPOSE_DECRYPT, &key, nonce,
				    &op, NULL, &res);
	if (ret) {
		fail("begin for abort", ret, &res);
		goto del_key;
	}
	ret = keymint_backend_abort(km, op, &res);
	if (ret) {
		fail("abort", ret, &res);
		goto del_key;
	}
	printf("PASS: abort open operation succeeded\n");

	/* 8. UpgradeKey. */
	ret = keymint_backend_upgrade_key(km, &key, &upgraded, &res);
	if (ret) {
		fail("upgrade_key", ret, &res);
		goto del_key;
	}
	printf("PASS: upgrade_key succeeded (upgraded_size=%zu)\n", upgraded.size);

	/* 9. Wrong-PIN throttling on isolated test UID (941997). */
	if (test_throttle) {
		uint8_t hdl_t[SELFTEST_GK_HANDLE_MAX];
		size_t hdl_t_sz = 0;
		uint64_t sid_t = 0;
		ret = selftest_gk_enroll(gk, TEST_GK_UID_THROTTLE, "998877",
					 hdl_t, &hdl_t_sz, &sid_t);
		if (ret == -EAGAIN) {
			printf("PASS: TEE already throttling isolated test UID %u\n",
			       TEST_GK_UID_THROTTLE);
		} else if (ret) {
			fail("enroll throttle UID", ret, NULL);
			goto del_key;
		} else {
			bool throttled = false;
			uint32_t retry_ms = 0;
			for (unsigned attempt = 1; attempt <= 6; attempt++) {
				ret = selftest_gk_verify(gk, TEST_GK_UID_THROTTLE,
							 hdl_t, hdl_t_sz, attempt,
							 "000000", NULL, &retry_ms);
				if (ret == -EAGAIN && retry_ms > 0) {
					throttled = true;
					printf("PASS: TEE throttled wrong PIN on attempt %u (retry_ms=%u)\n",
					       attempt, retry_ms);
					break;
				}
				if (ret != -EACCES) {
					fail("wrong PIN verify",
					     ret ? ret : -EPROTO, NULL);
					goto del_key;
				}
			}
			if (!throttled) {
				fail("TEE did not throttle after 6 wrong PINs",
				     -EPROTO, NULL);
				goto del_key;
			}
		}
	}

	status = 0;

del_key:
	ret = keymint_backend_delete_key(km, &key, &res);
	if (ret) {
		fail("delete_key", ret, &res);
		status = 1;
	} else {
		printf("PASS: delete_key succeeded\n");
	}
	if (upgraded.size)
		keymint_backend_delete_key(km, &upgraded, NULL);
	keymint_clear(disk_key, sizeof(disk_key));
	keymint_clear(&key, sizeof(key));
	keymint_clear(&upgraded, sizeof(upgraded));

out:
	selftest_gk_close(gk);
	keymint_backend_close(km);
	if (status == 0)
		printf("ALL CHECKS PASSED\n");
	return status;
}
