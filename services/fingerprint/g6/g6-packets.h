/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The G6 trusted app's packets as the stock HAL (libgf_hal) builds them,
 * from a trace of the stock HAL on a Pixel 6: a little-endian header
 * {0, target, command} and the result at 0x0c; targets 1000 the
 * fingerprint core, 1001 the algorithm, 1002 the sensor, 1012 data
 * injection, 1014 performance. Every packet travels in the shared buffer. */
#ifndef G6_PACKETS_H
#define G6_PACKETS_H

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

/* TrustyApp: the page-rounded 0x64000 and a page. */
#define G6_SHARED 0x65000u
#define G6_SIMPLE_MAX 4096u
/* The sensor needs a reset before the command is sent again. */
#define G6_RESET_NEEDED 1112

/* Stock's data path; the app keeps the prints in Trusty's storage. */
#define G6_DATA_PATH "/data/vendor_de/0/fpdata/sensor0/"

#define G6_LIST_SIZE 116u
#define G6_LIST_COUNT 0x20u
#define G6_LIST_IDS 0x4cu
#define G6_MAX_IDS ((G6_LIST_SIZE - G6_LIST_IDS) / 4)

#define G6_CHALLENGE_SIZE 40u
#define G6_START_SIZE 112u
#define G6_START_TOKEN 0x25u
#define G6_SESSION_SIZE 56u
#define G6_CAPTURE_SIZE 96u
#define G6_READ_SIZE 88u
#define G6_INIT_SIZE 584u
#define G7_INIT_SIZE 648u
#define G6_ADD_SIZE 176u
#define G7_ADD_SIZE 184u
#define G7_ADD_COMPLETE 0x88u
#define G6_END_SIZE 44u
#define G6_STATE_SIZE 3288u
#define G6_COMPARE_SIZE 240u
#define G6_COMPARE_ID 0x34u
#define G6_REMOVE_SIZE 124u

/* mfg_data: a 112-byte header, then the calibration. */
#define G6_CALI_HEADER 112u
#define G6_CALI_MAGIC 0xca11ca11u
#define G6_CALI_MAX 0x333334u
#define G6_CALI_DATA 0x170u
#define G6_INJECT_KIND_CALIBRATION 2u
#define G6_INJECT_CHUNK 0x64000u
#define G6_INJECT_PACKET 0x64034u

static inline void g6_put32(uint8_t *p, uint32_t v)
{ for (unsigned i = 0; i < 4; i++) p[i] = v >> (8 * i); }
static inline void g6_put64(uint8_t *p, uint64_t v)
{ g6_put32(p, (uint32_t)v); g6_put32(p + 4, (uint32_t)(v >> 32)); }
static inline uint32_t g6_get32(const uint8_t *p)
{ return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }
static inline uint64_t g6_get64(const uint8_t *p)
{ return g6_get32(p) | (uint64_t)g6_get32(p + 4) << 32; }

static inline void g6_header(uint8_t *p, uint32_t target, uint32_t cmd)
{
    g6_put32(p, 0);
    g6_put32(p + 4, target);
    g6_put32(p + 8, cmd);
}

static inline uint32_t g6_result(const void *p) { return g6_get32((const uint8_t *)p + 12); }

/* 1000/7: the count, then the ids; each nonzero and once. */
static inline int g6_list_ids(const uint8_t *p, uint32_t *ids, uint32_t *count)
{
    uint32_t n = g6_get32(p + G6_LIST_COUNT);
    if (n > G6_MAX_IDS) return -EPROTO;
    for (uint32_t i = 0; i < n; i++) {
        ids[i] = g6_get32(p + G6_LIST_IDS + 4 * i);
        if (!ids[i]) return -EPROTO;
        for (uint32_t j = 0; j < i; j++) if (ids[j] == ids[i]) return -EPROTO;
    }
    *count = n;
    return 0;
}

/* DelmarSensor::captureImage: op 1 enroll (with the touch's index), 2
 * authenticate; sensor ids 1, as FingerprintCore::onFingerDown sets them. */
static inline void g6_capture_packet(uint8_t *p, uint32_t op, uint32_t index)
{
    memset(p, 0, G6_CAPTURE_SIZE);
    g6_header(p, 1002, 3);
    g6_put32(p + 0x24, op);
    g6_put64(p + 0x30, 1);
    g6_put32(p + 0x44, 1);
    if (op == 1) g6_put32(p + 0x4c, index);
}

/* DelmarSensor::readImage: the touch at (tx, ty), the sensor's centre
 * (cx, cy), where the panel lights its circle, radius in mm and pixels,
 * and fingertip ellipse (major x minor). */
static inline void g6_read_packet_geom(uint8_t *p, uint32_t tx, uint32_t ty,
                                       uint32_t cx, uint32_t cy, float radius_mm,
                                       uint32_t radius_px, uint32_t major, uint32_t minor)
{
    uint32_t r;
    memcpy(&r, &radius_mm, 4);
    memset(p, 0, G6_READ_SIZE);
    g6_header(p, 1002, 101);
    g6_put64(p + 0x20, 1);
    p[0x2a] = 1;
    g6_put32(p + 0x2c, tx);
    g6_put32(p + 0x30, ty);
    g6_put32(p + 0x34, cx);
    g6_put32(p + 0x38, cy);
    g6_put32(p + 0x3c, r);
    g6_put32(p + 0x40, radius_px);
    g6_put32(p + 0x44, major);
    g6_put32(p + 0x48, minor);
}

static inline void g6_read_packet(uint8_t *p)
{
    g6_read_packet_geom(p, 546, 1783, 540, 1769, 5.5f, 113, 164, 148);
}

/* 1001/1, enroll the image. */
static inline void g6_add_packet(uint8_t *p)
{
    memset(p, 0, G6_ADD_SIZE);
    g6_header(p, 1001, 1);
    g6_put32(p + 0x2c, 0x28);
    g6_put32(p + 0x30, 1);
    g6_put32(p + 0x38, 1);
    g6_put32(p + 0x3c, 0x19);
}

/* Its reply: the print's id and the touches it still wants. */
static inline int g6_added(const uint8_t *p, uint32_t *remaining, uint32_t *id)
{
    uint32_t left = g6_get32(p + 0x2c);
    if (left > 100) return -EPROTO;
    *remaining = left;
    *id = g6_get32(p + 0x24);
    return 0;
}

/* G7 ends enrollment via 1001/24 right after 1001/1 sets byte 0x88, passing
 * the reply id words and pre-zero remaining count before zeroing remaining. */
static inline void g6_add_finish_packet(uint8_t *p, const uint8_t *reply, uint32_t remaining)
{
    memset(p, 0, G6_END_SIZE);
    g6_header(p, 1001, 24);
    memcpy(p + 0x20, reply + 0x20, 8);
    g6_put32(p + 0x28, remaining);
}

/* 1001/2, compare: without the words past 0x80 the app skips its matcher. */
static inline void g6_compare_packet(uint8_t *p)
{
    memset(p, 0, G6_COMPARE_SIZE);
    g6_header(p, 1001, 2);
    g6_put32(p + 0x28, 1);
    g6_put32(p + 0x5c, 2);
    g6_put32(p + 0x90, 1);
    g6_put32(p + 0x98, 1);
    g6_put32(p + 0x9c, 0x19);
}

/* A comparison without a match (1 for the helper), or an image to take
 * again (3): not matched 1008, 1014; 1141 after too many. */
static inline uint32_t g6_compare_code(int status)
{
    return status == 1008 || status == 1014 || status == 1141 ? 1 : 3;
}

/* The calibration's size, from mfg_data's header. */
static inline int g6_calibration_size(const uint8_t *h, uint32_t *size)
{
    uint32_t n = g6_get32(h + 0x6c);
    if (g6_get32(h) != G6_CALI_MAGIC || g6_get32(h + 4) != 1 || !n || n >= G6_CALI_MAX) return -ENODATA;
    *size = n;
    return 0;
}

/* DataSynchronizer::injectMtCali: the name, the header (byte 9 set, as
 * stock sets it before it copies the header), the calibration at 0x170. */
static inline void g6_calibration_payload(uint8_t *payload, const uint8_t *h)
{
    size_t name = 0;
    while (name < 31 && h[0x4c + name]) name++;
    memcpy(payload, h + 0x4c, name);
    memcpy(payload + 0x100, h, G6_CALI_HEADER);
    payload[0x100 + 9] = 1;
}

/* DataSynchronizer::injectData: one chunk of a payload. */
static inline void g6_inject_packet(uint8_t *p, uint32_t kind, int first, const uint8_t *chunk,
                                    size_t size, size_t total, size_t rest)
{
    memset(p, 0, G6_INJECT_PACKET);
    g6_header(p, 1012, kind);
    p[0x20] = first ? 1 : 0;
    memcpy(p + 0x21, chunk, size);
    g6_put32(p + 0x64024, (uint32_t)size);
    g6_put32(p + 0x64028, (uint32_t)total);
    g6_put32(p + 0x6402c, (uint32_t)rest);
}

#endif
