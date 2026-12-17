/* SPDX-License-Identifier: LGPL-2.1-or-later */
#include "g3s-packets.h"
#include <assert.h>
#include <stdio.h>

int main(void)
{
	uint8_t p[G3S_SIMPLE_MAX * 2];

	g3s_sensor_init_packet(p, G3S_SCREEN_SDC);
	assert(g3s_get32(p + 4) == 1002 && g3s_get32(p + 8) == 2 && p[G3S_SENSOR_SCREEN] == 1);

	g3s_algo_init_packet(p);
	assert(g3s_get32(p + 4) == 1001 && g3s_get32(p + 8) == 0 && g3s_get32(p + 36) == 1);

	g3s_group_packet(p, 941003u);
	assert(g3s_get32(p + 4) == 1000 && g3s_get32(p + 8) == 0);
	assert(g3s_get32(p + 0x1c) == 941003u);
	assert(strcmp((char *)p + 0x20, G3S_DATA_PATH) == 0);

	/* Enumerate reply parsing */
	memset(p, 0, G3S_LIST_SIZE);
	g3s_put32(p + G3S_LIST_COUNT, 2);
	g3s_put32(p + G3S_LIST_IDS, 101);
	g3s_put32(p + G3S_LIST_IDS + 4, 202);
	uint32_t ids[G3S_MAX_IDS], count = 0;
	assert(g3s_list_ids(p, ids, &count) == 0);
	assert(count == 2 && ids[0] == 101 && ids[1] == 202);

	/* Reject duplicate IDs and invalid counts */
	g3s_put32(p + G3S_LIST_IDS + 4, 101);
	assert(g3s_list_ids(p, ids, &count) == -EPROTO);
	g3s_put32(p + G3S_LIST_COUNT, G3S_MAX_IDS + 1);
	assert(g3s_list_ids(p, ids, &count) == -EPROTO);

	/* Enroll start token placement */
	uint8_t tok[69];
	for (unsigned i = 0; i < 69; i++)
		tok[i] = (uint8_t)(i + 1);
	g3s_enroll_start_packet(p, 941003u, tok);
	assert(g3s_get32(p + 4) == 1000 && g3s_get32(p + 8) == 3);
	assert(g3s_get32(p + 0x1c) == 941003u && p[0x20] == 0);
	assert(memcmp(p + G3S_ENROLL_TOKEN, tok, 69) == 0);

	/* Capture & enrollImage reply */
	g3s_capture_packet(p, 1, 0);
	assert(g3s_get32(p + 4) == 1002 && g3s_get32(p + 8) == 3);
	assert(g3s_get32(p + 0x1c) == 0 && g3s_get32(p + 0x20) == 1);

	memset(p, 0, G3S_ENROLL_IMG_SIZE);
	g3s_put32(p + 0x20, 0x80c51a56u);
	p[0x28] = 19;
	uint32_t rem = 0, fid = 0;
	assert(g3s_enrolled_sample(p, &rem, &fid) == 0);
	assert(rem == 19 && fid == 0x80c51a56u);

	/* Auth image & compare code */
	g3s_auth_image_packet(p, 0);
	assert(g3s_get32(p + 4) == 1001 && g3s_get32(p + 8) == 2 && g3s_get32(p + 0x24) == 1);
#ifdef G3S_QTEE
	assert(p[0x58] == 2);
	assert(g3s_compare_code(1137) == 1 && g3s_compare_code(1141) == 1);
#endif
	/* The template update names the same finger as the match. */
	uint8_t done[G3S_AUTH_DONE_SIZE];
	g3s_put32(p + G3S_AUTH_IMG_FID, 0x80c51a56u);
	g3s_auth_done_packet(done, p);
	assert(g3s_get32(done + 4) == 1000 && g3s_get32(done + 8) == 12);
	assert(g3s_get32(done + 0x28) == 0x80c51a56u);
	assert(g3s_compare_code(1008) == 1 && g3s_compare_code(1010) == 3);

	printf("g3s packets ok\n");
	return 0;
}
