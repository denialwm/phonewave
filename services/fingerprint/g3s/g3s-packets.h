/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Goodix G3s (G_OPTICAL_G3S) trusted app packet formats, decoded from
 * libgf_hal_G3.so on OnePlus Nord CE 2 5G (ivan / MT6877 / Trustonic
 * Kinibi 500a): little-endian header {u8 reset_flag, pad[3]; u32 target;
 * u32 cmd; u32 result;} with targets 1000 (FingerprintCore), 1001 (Algo),
 * and 1002 (Sensor). */
#ifndef G3S_PACKETS_H
#define G3S_PACKETS_H

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define G3S_SIMPLE_MAX      512u
#define G3S_PERSIST_BUF     0x82000u
#define G3S_MAX_PRINTS      5u
#define G3S_MAX_IDS         10u

/* The same commands with the packet sizes of each phone's app. */
#ifdef G3S_QTEE
/* libgf_hal.so on the Nothing Phone (1) (spacewar / SM7325 / QTEE). */
/* Sensor target (1002) */
#define G3S_INIT_DET_SIZE   28u
#define G3S_DETECT_SIZE     44u
#define G3S_SENSOR_INIT_SZ  728u
#define G3S_SENSOR_SCREEN   724u
#define G3S_CAPTURE_SIZE    40u
#define G3S_SLEEP_SIZE      28u
#define G3S_WAKEUP_SIZE     32u

/* Algo target (1001) */
#define G3S_ALGO_INIT_SIZE  180u
#define G3S_ENROLL_IMG_SIZE 48u
#define G3S_AUTH_IMG_SIZE   156u
#define G3S_AUTH_IMG_TYPE   0x58u
#define G3S_AUTH_IMG_FID    0x30u

/* FingerprintCore target (1000) */
#define G3S_GROUP_SIZE      288u
#define G3S_AUTH_START_SIZE 48u
#define G3S_PREENROLL_SIZE  40u
#define G3S_ENROLL_SIZE     108u
#define G3S_REMOVE_SIZE     120u
#define G3S_LIST_SIZE       112u
#define G3S_SAVE_SIZE       36u
#define G3S_AUTH_DONE_SIZE  48u
#else
/* Sensor target (1002) */
#define G3S_INIT_DET_SIZE   28u
#define G3S_DETECT_SIZE     76u
#define G3S_SENSOR_INIT_SZ  472u
#define G3S_SENSOR_SCREEN   440u
#define G3S_CAPTURE_SIZE    72u
#define G3S_SLEEP_SIZE      28u
#define G3S_WAKEUP_SIZE     32u

/* Algo target (1001) */
#define G3S_ALGO_INIT_SIZE  484u
#define G3S_ENROLL_IMG_SIZE 76u
#define G3S_AUTH_IMG_SIZE   216u
#define G3S_AUTH_IMG_FID    0x38u

/* FingerprintCore target (1000) */
#define G3S_GROUP_SIZE      320u
#define G3S_AUTH_START_SIZE 72u
#define G3S_PREENROLL_SIZE  72u
#define G3S_ENROLL_SIZE     140u
#define G3S_REMOVE_SIZE     152u
#define G3S_LIST_SIZE       144u
#define G3S_SAVE_SIZE       68u
#define G3S_AUTH_DONE_SIZE  80u
#endif

#define G3S_SCREEN_SDC      1u
#define G3S_ENROLL_TOKEN    0x21u
#define G3S_POSTENROLL_SIZE 28u
#define G3S_CANCEL_SIZE     28u
#define G3S_LIST_COUNT      0x1cu
#define G3S_LIST_IDS        0x48u

#define G3S_DATA_PATH       "/data/vendor_de/0/fpdata"

static inline void g3s_put32(uint8_t *p, uint32_t v)
{
	for (unsigned i = 0; i < 4; i++)
		p[i] = (uint8_t)(v >> (8 * i));
}

static inline void g3s_put64(uint8_t *p, uint64_t v)
{
	g3s_put32(p, (uint32_t)v);
	g3s_put32(p + 4, (uint32_t)(v >> 32));
}

static inline uint16_t g3s_get16(const uint8_t *p)
{
	return (uint16_t)((uint16_t)p[0] | (uint16_t)p[1] << 8);
}

static inline uint32_t g3s_get32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 |
	       (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static inline uint64_t g3s_get64(const uint8_t *p)
{
	return g3s_get32(p) | (uint64_t)g3s_get32(p + 4) << 32;
}

static inline void g3s_header(uint8_t *p, uint32_t target, uint32_t cmd)
{
	g3s_put32(p, 0);
	g3s_put32(p + 4, target);
	g3s_put32(p + 8, cmd);
	g3s_put32(p + 12, 0);
}

static inline uint32_t g3s_result(const void *p)
{
	return g3s_get32((const uint8_t *)p + 12);
}

static inline void g3s_sensor_init_packet(uint8_t *p, uint8_t screen_type)
{
	memset(p, 0, G3S_SENSOR_INIT_SZ);
	g3s_header(p, 1002, 2);
	p[G3S_SENSOR_SCREEN] = screen_type;
}

static inline void g3s_algo_init_packet(uint8_t *p)
{
	memset(p, 0, G3S_ALGO_INIT_SIZE);
	g3s_header(p, 1001, 0);
	g3s_put32(p + 36, 1);
}

static inline void g3s_group_packet(uint8_t *p, uint32_t gid)
{
	memset(p, 0, G3S_GROUP_SIZE);
	g3s_header(p, 1000, 0);
	g3s_put32(p + 0x1c, gid);
	memcpy(p + 0x20, G3S_DATA_PATH, sizeof(G3S_DATA_PATH) - 1);
}

static inline int g3s_list_ids(const uint8_t *p, uint32_t *ids, uint32_t *count)
{
	uint32_t n = g3s_get32(p + G3S_LIST_COUNT);
	if (n > G3S_MAX_IDS)
		return -EPROTO;
	for (uint32_t i = 0; i < n; i++) {
		ids[i] = g3s_get32(p + G3S_LIST_IDS + 4 * i);
		if (!ids[i])
			return -EPROTO;
		for (uint32_t j = 0; j < i; j++)
			if (ids[j] == ids[i])
				return -EPROTO;
	}
	*count = n;
	return 0;
}

static inline void g3s_enroll_start_packet(uint8_t *p, uint32_t gid, const uint8_t token[69])
{
	memset(p, 0, G3S_ENROLL_SIZE);
	g3s_header(p, 1000, 3);
	g3s_put32(p + 0x1c, gid);
	p[0x20] = 0;
	memcpy(p + G3S_ENROLL_TOKEN, token, 69);
}

static inline void g3s_capture_packet(uint8_t *p, uint32_t op, uint32_t retry)
{
	memset(p, 0, G3S_CAPTURE_SIZE);
	g3s_header(p, 1002, 3);
	g3s_put32(p + 0x1c, retry);
	g3s_put32(p + 0x20, op);
}

static inline void g3s_enroll_image_packet(uint8_t *p)
{
	memset(p, 0, G3S_ENROLL_IMG_SIZE);
	g3s_header(p, 1001, 1);
}

static inline int g3s_enrolled_sample(const uint8_t *p, uint32_t *remaining, uint32_t *id)
{
	uint32_t left = g3s_get16(p + 0x28);
	if (left > 100)
		return -EPROTO;
	*remaining = left;
	*id = g3s_get32(p + 0x20);
	return 0;
}

static inline void g3s_save_packet(uint8_t *p, uint32_t gid, uint32_t id)
{
	memset(p, 0, G3S_SAVE_SIZE);
	g3s_header(p, 1000, 9);
	g3s_put32(p + 0x1c, gid);
	g3s_put32(p + 0x20, id);
}

static inline void g3s_auth_start_packet(uint8_t *p, uint32_t gid)
{
	memset(p, 0, G3S_AUTH_START_SIZE);
	g3s_header(p, 1000, 1);
	g3s_put32(p + 0x1c, gid);
}

static inline void g3s_auth_image_packet(uint8_t *p, uint32_t retry)
{
	memset(p, 0, G3S_AUTH_IMG_SIZE);
	g3s_header(p, 1001, 2);
	g3s_put32(p + 0x1c, retry);
	g3s_put32(p + 0x24, 1);
#ifdef G3S_AUTH_IMG_TYPE
	p[G3S_AUTH_IMG_TYPE] = 2;
#endif
}

static inline void g3s_auth_done_packet(uint8_t *p, const uint8_t auth_reply[G3S_AUTH_IMG_SIZE])
{
	memset(p, 0, G3S_AUTH_DONE_SIZE);
	g3s_header(p, 1000, 12);
	g3s_put32(p + 0x1c, g3s_get32(auth_reply + 0x1c));
	g3s_put64(p + 0x20, g3s_get64(auth_reply + G3S_AUTH_IMG_FID - 8));
	g3s_put32(p + 0x28, g3s_get32(auth_reply + G3S_AUTH_IMG_FID));
}

static inline void g3s_remove_packet(uint8_t *p, uint32_t gid, uint32_t id)
{
	memset(p, 0, G3S_REMOVE_SIZE);
	g3s_header(p, 1000, 6);
	g3s_put32(p + 0x1c, gid);
	g3s_put32(p + 0x20, id);
}

static inline uint32_t g3s_compare_code(int status)
{
#ifdef G3S_QTEE
	/* Like 1141 (not live), the stock library takes it as a wrong finger. */
	if (status == 1137) return 1;
#endif
	return status == 1008 || status == 1014 || status == 1141 ? 1 : 3;
}

#endif
