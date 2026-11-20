// SPDX-License-Identifier: Apache-2.0
/* The message layouts against the bytes of a working exchange. */
#include <assert.h>
#include <stdio.h>
#include "keymaster-proto.h"

int main(void)
{
	uint8_t b[KM_MAX_MESSAGE], r[128] = {0};
	struct km_version v;
	struct km_hmac_params p;
	int32_t e;

	assert(km_get_version2_request(b) == 4 && km_get32(b) == 4);
	assert(km_configure_request(b, 160000, 202604) == 8);
	assert(km_get32(b) == 160000 && km_get32(b + 4) == 202604);
	assert(km_vendor_patchlevel_request(b, 20260405) == 4 && km_get32(b) == 20260405);

	km_put32(r, (uint32_t)-38);
	assert(!km_reply_error(r, 4, &e) && e == -38);
	assert(km_reply_error(r, 3, &e));

	km_put32(r, 0); km_put32(r + 4, 4); km_put32(r + 8, 2); km_put32(r + 12, 20230101);
	assert(!km_get_version2_reply(r, 16, &v));
	assert(v.max_message_version == 4 && v.km_version == 2 && v.km_date == 20230101);
	assert(km_get_version2_reply(r, 15, &v));

	/* An empty seed and a nonce of 0x20..0x3f, as Trusty sends. */
	km_put32(r + 4, 0);
	for (int i = 0; i < 32; i++)
		r[8 + i] = 0x20 + i;
	assert(!km_hmac_params_reply(r, 40, &p) && p.seed_size == 0 && p.nonce[31] == 0x3f);
	assert(km_hmac_params_reply(r, 39, &p));
	assert(!km_hmac_params_reply(r, 44, &p));
	km_put32(r + 4, KM_HMAC_SEED_MAX + 1);
	assert(km_hmac_params_reply(r, sizeof(r), &p));

	km_put32(r + 4, 0);
	assert(!km_hmac_params_reply(r, 40, &p));
	assert(km_compute_shared_hmac_request(b, sizeof(b), &p) == 40);
	assert(km_get32(b) == 1 && km_get32(b + 4) == 0 && b[8] == 0x20 && b[39] == 0x3f);
	assert(!km_compute_shared_hmac_request(b, 39, &p));

	km_put32(r + 4, 32);
	assert(!km_shared_hmac_reply(r, 40));
	assert(km_shared_hmac_reply(r, 39));
	km_put32(r + 4, 0);
	assert(km_shared_hmac_reply(r, 8));

	puts("test_proto: ok");
	return 0;
}
