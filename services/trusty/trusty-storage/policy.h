/* SPDX-License-Identifier: Apache-2.0 */
/* What trusty-storage lets through: pure checks, tested on the host. */
#ifndef TRUSTY_STORAGE_POLICY_H
#define TRUSTY_STORAGE_POLICY_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define RPMB_FRAME 512u

/* RPMB request types (JESD220 and JESD84 share them). */
enum {
    RPMB_PROGRAM_KEY = 0x0001,
    RPMB_GET_COUNTER = 0x0002,
    RPMB_WRITE_DATA = 0x0003,
    RPMB_READ_DATA = 0x0004,
    RPMB_RESULT_READ = 0x0005,
};

/* The request type of the frame at p: big-endian, in its last two bytes. */
static inline unsigned rpmb_frame_type(const uint8_t *p)
{
    return (unsigned)p[RPMB_FRAME - 2] << 8 | p[RPMB_FRAME - 1];
}

/* 0 when the RPMB request may reach the device, else a storage_err. The
 * reliable-write part carries data and key frames, the write part requests,
 * the read part the device's answers. Key programming is never sent: the
 * key was provisioned at the factory, and programming it again is refused
 * by the device at best and permanent at worst. read_only refuses every
 * frame that changes the device. */
int rpmb_policy(const uint8_t *payload, uint32_t reliable_write_size,
                uint32_t write_size, uint32_t read_size, size_t read_max,
                bool read_only, char *why, size_t why_len);

/* Which root a storage file name lives under, and its name there. */
enum storage_root { ROOT_INVALID, ROOT_DATA, ROOT_PERSIST, ROOT_ALTERNATE };
enum storage_root storage_name(const char *name, const char **leaf);

/* 0 when an open with these flags is allowed, else a storage_err. */
int open_policy(uint32_t flags, bool read_only);
#endif
