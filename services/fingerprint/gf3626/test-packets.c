/* SPDX-License-Identifier: LGPL-2.1-or-later */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include "gf3626-packets.h"

int main(void)
{
	uint8_t wire[0x100];
	uint8_t payload[GF_LEN_PRE_ENROLL] = { 0 };
	size_t n = gf_encode_cmd(wire, sizeof(wire), GF_CMD_PRE_ENROLL,
				 payload, sizeof(payload));
	assert(n == GF_CA_HDR_SIZE + GF_LEN_PRE_ENROLL);
	assert(gf_get32(wire + 0x08) == GF_TARGET_HAL);
	assert(gf_get32(wire + 0x0c) == GF_LEN_PRE_ENROLL + 0x10u);
	assert(gf_get32(wire + 0x10) == GF_CMD_PRE_ENROLL);
	assert(gf_encode_cmd(wire, 16, GF_CMD_PRE_ENROLL, payload, sizeof(payload)) == 0);

	gf_put32(wire, GF_ERROR_NOT_MATCH);
	assert(gf_decode_status(wire, sizeof(wire)) == GF_ERROR_NOT_MATCH);
	assert(gf_decode_status(wire, 16) == UINT32_MAX);

	uint8_t hat[GF_HAT_SIZE];
	for (size_t i = 0; i < sizeof(hat); i++)
		hat[i] = (uint8_t)(i + 1);
	uint8_t enroll[GF_LEN_ENROLL];
	gf_build_enroll(enroll, 7u, hat);
	assert(gf_get32(enroll + GF_ENROLL_GID_OFF) == 7u);
	assert(memcmp(enroll + GF_ENROLL_HAT_OFF, hat, sizeof(hat)) == 0);

	uint8_t auth[GF_LEN_AUTHENTICATE];
	gf_build_authenticate(auth, 0u, 0x1122334455667788ull);
	assert(gf_get32(auth + GF_AUTH_GID_OFF) == 0u);
	assert(gf_get64(auth + GF_AUTH_OP_ID_OFF) == 0x1122334455667788ull);
	assert(gf_get32(auth + GF_AUTH_FILTER_OFF) == 0xffffffffu);

	uint8_t *irq = calloc(1, GF_LEN_IRQ);
	assert(irq != NULL);
	gf_build_irq(irq);
	assert(gf_get32(irq + GF_IRQ_STEP_OFF) == 1u);
	assert(gf_get32(irq + GF_IRQ_BUF_LIMIT_OFF) == 0x200u);
	assert(gf_get32(irq + GF_IRQ_MAGIC_OFF) == GF_IRQ_MAGIC_VAL);
	free(irq);

	uint8_t enu[GF_LEN_ENUMERATE] = { 0 };
	gf_put32(enu + GF_ENUM_SIZE_OFF, 3u);
	gf_put32(enu + GF_ENUM_FIDS_OFF + 0, 101u);
	gf_put32(enu + GF_ENUM_FIDS_OFF + 4, 0u);
	gf_put32(enu + GF_ENUM_FIDS_OFF + 8, 202u);
	uint32_t fids[GF_MAX_TEMPLATES] = { 0 };
	assert(gf_parse_enumerate(enu, fids) == 2u);
	assert(fids[0] == 101u && fids[1] == 202u);

	uint8_t *model = calloc(1, GF_LEN_MODEL_BUF);
	uint8_t *chunk = calloc(1, GF_LEN_MODEL_CHUNK_PKT);
	assert(model && chunk);
	model[0] = 0xaa;
	model[GF_LEN_MODEL_BUF - 1] = 0x55;
	gf_build_model_chunk(chunk, model, 0u);
	assert(chunk[GF_TA_HDR_SIZE] == 0xaa);
	assert(chunk[0x7cffc] == 0u);
	assert(gf_get32(chunk + 0x7d000) == GF_LEN_MODEL_BUF);
	assert(gf_get32(chunk + 0x7d004) == GF_CMD_INIT_MODEL_SUB);
	gf_build_model_chunk(chunk, model, 4u);
	uint32_t rem = GF_LEN_MODEL_BUF - 4u * GF_LEN_MODEL_CHUNK_DATA;
	assert(chunk[GF_TA_HDR_SIZE + rem - 1] == 0x55);
	assert(chunk[0x7cffc] == 4u);
	free(chunk);
	free(model);

	assert(gf_is_retryable_status(GF_ERROR_ACQUIRED_PARTIAL));
	assert(!gf_is_retryable_status(GF_ERROR_NOT_MATCH));

	assert(gf_classify_verify_status(GF_SUCCESS, 42u) == GF_VERIFY_MATCH);
	assert(gf_classify_verify_status(GF_SUCCESS, 0u) == GF_VERIFY_NO_MATCH);
	assert(gf_classify_verify_status(GF_ERROR_NOT_MATCH, 0u) == GF_VERIFY_NO_MATCH);
	assert(gf_classify_verify_status(GF_ERROR_MATCH_FAIL_AND_RETRY, 0u) == GF_VERIFY_NO_MATCH);
	assert(gf_classify_verify_status(GF_ERROR_TOO_FAST, 0u) == GF_VERIFY_RETRY);
	assert(gf_classify_verify_status(GF_ERROR_PREPROCESS_FAILED, 0u) == GF_VERIFY_RETRY);
	assert(gf_classify_verify_status(GF_ERROR_TA_DEAD, 0u) == GF_VERIFY_ERROR);
	assert(gf_classify_verify_status(1055u, 0u) == GF_VERIFY_ERROR);
	assert(gf_classify_verify_status(GF_ERROR_TA_REFUSED, 0u) == GF_VERIFY_ERROR);

	printf("gf3626-packets ok\n");
	return 0;
}
