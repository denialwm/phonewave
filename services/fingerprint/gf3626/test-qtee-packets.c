/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host test of the ASUS GF3626 QTEE wire layout (gf3626-qtee-packets.h). */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include "gf3626-qtee-packets.h"

int main(void)
{
	/* The sendRequest envelope the stock HAL builds. */
	uint8_t req[GFQ_REQ_SIZE];
	memset(req, 0xee, sizeof(req));
	gfq_build_request(req, 7u, GFQ_TARGET_HAL, 0x0102030405060708ull, GF_CMD_IRQ, GFQ_LEN_IRQ);
	assert(gf_get32(req + 0x00) == 0u);
	assert(gf_get32(req + 0x08) == 7u);
	assert(gf_get32(req + 0x0c) == GFQ_TARGET_HAL);
	assert(gf_get64(req + 0x10) == 0x0102030405060708ull);
	assert(gf_get32(req + 0x18) == 0u);
	assert(gf_get32(req + 0x20) == GF_CMD_IRQ);
	assert(gf_get32(req + 0x24) == 0x65a30u);
	for (size_t i = 0x28; i < sizeof(req); i++)
		assert(req[i] == 0);
	assert(GFQ_SHM_SIZE > 4u * 1024u * 1024u && GFQ_LEN_IRQ < GFQ_SHM_SIZE);

	uint8_t rsp[GFQ_RSP_SIZE] = { 0 };
	gf_put32(rsp, GF_ERROR_NOT_MATCH);
	assert(gfq_decode_response(rsp) == GF_ERROR_NOT_MATCH);
	gf_put32(rsp + 4, (uint32_t)-1);
	assert(gfq_decode_response(rsp) < 0);

	/* Packet sizes and the offsets the app reads. */
	assert(GFQ_LEN_DETECT_SENSOR >= GFQ_HDR_SIZE + GFQ_CONFIG_LEN);
	assert(GFQ_LEN_TEST_SET_CONFIG == 0x60u + 424u);
	assert(GFQ_LEN_ENROLL >= GFQ_ENROLL_HAT_OFF + GF_HAT_SIZE);
	assert(GFQ_LEN_ENUMERATE >= GFQ_ENUM_FIDS_OFF + 4u * GFQ_MAX_TEMPLATES);
	assert(GFQ_LEN_AUTHENTICATE >= GFQ_AUTH_SCREEN_OFF + 4u);
	assert(GFQ_LEN_IRQ > GFQ_IRQ_STEP_OFF + 4u);

	uint8_t config[GFQ_CONFIG_LEN] = { 0 };
	config[GFQ_CFG_HAT_CHECK_OFF] = 1;
	config[0] = 0x2e;
	uint8_t set[GFQ_LEN_TEST_SET_CONFIG];
	assert(gfq_build_hat_check_off(set, config));
	assert(set[GFQ_HDR_SIZE] == 0x2e && set[GFQ_HDR_SIZE + GFQ_CFG_HAT_CHECK_OFF] == 0);
	for (size_t i = 0; i < GFQ_HDR_SIZE; i++)
		assert(set[i] == 0);
	config[GFQ_CFG_HAT_CHECK_OFF] = 0;
	assert(!gfq_build_hat_check_off(set, config));

	/* Enrollment's token: version 0, then the challenge. */
	uint8_t hat[GF_HAT_SIZE];
	gfq_challenge_token(hat, 0x1122334455667788ull);
	assert(hat[0] == 0 && gf_get64(hat + 1) == 0x1122334455667788ull);
	for (size_t i = 9; i < sizeof(hat); i++)
		assert(hat[i] == 0);
	uint8_t enroll[GFQ_LEN_ENROLL];
	gfq_build_enroll(enroll, 0u, hat);
	assert(gf_get32(enroll + 0x60) == 0u && enroll[0x68] == 0 && enroll[0x69] == 0);
	assert(enroll[0x6a] == 0 && gf_get64(enroll + 0x6b) == 0x1122334455667788ull);

	uint8_t auth[GFQ_LEN_AUTHENTICATE];
	gfq_build_authenticate(auth, 3u, 0xabcdefull);
	assert(gf_get32(auth + 0x60) == 3u && gf_get64(auth + 0x68) == 0xabcdefull);
	assert(gf_get32(auth + 0x70) == 1u);

	uint8_t save[GFQ_LEN_SAVE];
	gfq_build_finger(save, sizeof(save), 0u, 0x55aa55aau);
	assert(gf_get32(save + 0x60) == 0u && gf_get32(save + 0x64) == 0x55aa55aau);

	uint8_t enu[GFQ_LEN_ENUMERATE] = { 0 };
	gf_put32(enu + GFQ_ENUM_COUNT_OFF, 12u);
	gf_put32(enu + GFQ_ENUM_FIDS_OFF + 0, 101u);
	gf_put32(enu + GFQ_ENUM_FIDS_OFF + 4, 0u);
	gf_put32(enu + GFQ_ENUM_FIDS_OFF + 8, 202u);
	gf_put32(enu + GFQ_ENUM_FIDS_OFF + 12, 101u);
	uint32_t fids[GFQ_MAX_TEMPLATES] = { 0 };
	assert(gfq_parse_enumerate(enu, fids) == 2u);
	assert(fids[0] == 101u && fids[1] == 202u);

	/* The interrupt state: its first step and what the app reports. */
	uint8_t *irq = calloc(1, GFQ_LEN_IRQ);
	assert(irq);
	memset(irq, 0xff, GFQ_LEN_IRQ);
	gfq_build_irq(irq);
	assert(gf_get32(irq + GFQ_IRQ_STEP_OFF) == GFQ_IRQ_STEP_GET_TYPE);
	assert(gf_get32(irq + GFQ_IRQ_INIT_2M_OFF) == 0x02000000u);
	assert(gf_get64(irq + GFQ_IRQ_INIT_Z8_OFF) == 0u);
	assert(gf_get32(irq + GFQ_IRQ_INIT_200_OFF) == 0x200u);
	assert(irq[GFQ_IRQ_HAT_FLAG_OFF] == 0 && irq[0] == 0 && irq[GFQ_LEN_IRQ - 1] == 0);
	gf_put32(irq + GFQ_IRQ_TYPE_OFF, GF_IRQ_IMAGE_MASK | GF_IRQ_FINGER_DOWN_MASK);
	gf_put32(irq + GFQ_IRQ_GID_OFF, 0u);
	gf_put32(irq + GFQ_IRQ_FID_OFF, 4242u);
	irq[GFQ_IRQ_SAMPLES_OFF] = 7;
	irq[GFQ_IRQ_SAVE_FLAG_OFF] = 1;
	struct gfq_irq r;
	gfq_parse_irq(irq, GF_SUCCESS, &r);
	assert(r.status == 0 && r.fid == 4242u && r.remaining == 7u && r.save && r.gid == 0u);
	assert(r.step == GFQ_IRQ_STEP_GET_TYPE);
	assert(gfq_irq_final(&r, true) && gfq_irq_final(&r, false));
	free(irq);

	/* The answers the helper accepts. */
	assert(gfq_verify_code(GF_SUCCESS, 4242u) == GFQ_CODE_OK);
	assert(gfq_verify_code(GF_SUCCESS, 0u) == GFQ_CODE_NO_MATCH);
	assert(gfq_verify_code(GF_ERROR_NOT_MATCH, 0u) == GFQ_CODE_NO_MATCH);
	assert(gfq_verify_code(GF_ERROR_MATCH_FAIL_AND_RETRY, 0u) == GFQ_CODE_NO_MATCH);
	assert(gfq_verify_code(GF_ERROR_TOO_FAST, 0u) == GFQ_CODE_RETRY);
	assert(gfq_verify_code(GF_ERROR_ACQUIRED_PARTIAL, 0u) == GFQ_CODE_RETRY);
	assert(gfq_verify_code(GF_ERROR_SENSOR_NOT_AVAILABLE, 0u) == GFQ_CODE_NO_MATCH);
	struct gfq_irq down = { .type = GF_IRQ_FINGER_DOWN_MASK, .status = GF_SUCCESS };
	assert(!gfq_irq_final(&down, true) && !gfq_irq_final(&down, false));
	struct gfq_irq miss = { .status = GF_ERROR_NOT_MATCH };
	assert(gfq_irq_final(&miss, true) && !gfq_irq_final(&miss, false));
	struct gfq_irq partial = { .status = GF_ERROR_ACQUIRED_PARTIAL };
	assert(gfq_irq_final(&partial, true) && gfq_irq_final(&partial, false));

	/* The time listener's replies. */
	uint8_t tbuf[64] = { 0 };
	int32_t tm[9] = { 1, 2, 3, 4, 5, 126, 6, 7, 0 };
	gf_put32(tbuf, GFQ_TIME_GET_UTC_SEC);
	assert(gfq_time_reply(tbuf, sizeof(tbuf), 1700000000, 5u, tm, 99u));
	assert(gf_get32(tbuf) == GFQ_TIME_GET_UTC_SEC && gf_get32(tbuf + 4) == 1700000000u);
	assert(gf_get32(tbuf + 8) == 5u && gf_get32(tbuf + 12) == 0u);
	gf_put32(tbuf, GFQ_TIME_GET_SYSTIME);
	assert(gfq_time_reply(tbuf, sizeof(tbuf), 0, 0u, tm, 0u));
	assert(gf_get32(tbuf + 4) == 1u && gf_get32(tbuf + 4 + 5 * 4) == 126u &&
	       gf_get32(tbuf + 40) == 0u);
	gf_put32(tbuf, GFQ_TIME_GET_TIME_MS);
	assert(gfq_time_reply(tbuf, sizeof(tbuf), 0, 0u, tm, 0x123456789ull));
	assert(gf_get64(tbuf + 4) == 0x123456789ull);
	gf_put32(tbuf, 0x399u);
	assert(!gfq_time_reply(tbuf, sizeof(tbuf), 0, 0u, tm, 0u));
	assert(gf_get32(tbuf) == 0x399u && (int32_t)gf_get32(tbuf + 4) == -1);
	assert(!gfq_time_reply(tbuf, 16, 0, 0u, tm, 0u));

	printf("gf3626-qtee-packets ok\n");
	return 0;
}
