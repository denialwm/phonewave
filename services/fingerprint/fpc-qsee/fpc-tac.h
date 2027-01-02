// SPDX-License-Identifier: LGPL-2.1-or-later
/* The FPC trusted application's transport: one command page per call, wrapped
 * in the 64-byte transfer request the kernel driver sends. The command block
 * starts at the page: {u32 group, u32 cmd, i32 status, ...}, the payload the
 * command defines from +12 on. */
#ifndef FPC_TAC_H
#define FPC_TAC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include <linux/fpc_qsee.h>

enum fpc_protocol {
	FPC_PROTOCOL_1020,
	FPC_PROTOCOL_1264,
};

struct fpc_tac {
	int fd;
	enum fpc_protocol protocol;
	uint64_t auth_challenge;
	bool db_dirty;
};

int fpc_tac_open(struct fpc_tac *t, const char *node);
void fpc_tac_close(struct fpc_tac *t);

/* Group 0x0a is the sensor, 0x0b the biometric and template API, 0x0c the
 * build information, 2 the string commands, 3 the session. */
#define FPC_GROUP_SENSOR	0x0a
#define FPC_GROUP_BIOMETRIC	0x0b
#define FPC_GROUP_BUILD		0x0c
#define FPC_GROUP_STRING	2
#define FPC_GROUP_SESSION	3

void fpc_tac_put(void *page, size_t page_len, uint32_t group, uint32_t cmd,
		 const void *in, size_t in_len);
int32_t fpc_tac_ta_status(const void *page);

/* The kernel normalizes both applications' status into the ioctl reply. */
int fpc_tac_command_at(struct fpc_tac *t, uint32_t group, uint32_t cmd,
		       size_t offset, const void *in, size_t in_len,
		       void *out, size_t out_len);

/* Sends one command page and returns the trusted application's status. */
int fpc_tac_command(struct fpc_tac *t, uint32_t group, uint32_t cmd,
		    const void *in, size_t in_len, void *out, size_t out_len);

/* Sensor control; the TA drives the bus, Linux only resets and waits. */
int fpc_sensor_init(struct fpc_tac *t);
int fpc_arm(struct fpc_tac *t);
int fpc_capture(struct fpc_tac *t, uint32_t *quality);
int fpc_sleep(struct fpc_tac *t);
int fpc_reset(struct fpc_tac *t, int assert);
int fpc_wait_irq(struct fpc_tac *t, uint32_t timeout_ms);

#endif
