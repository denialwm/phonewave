/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Egis ET5xx (egtzappf) over /dev/qseecom_app. Wire format read from Motorola's
 * libets_teeclient/libets_fp_et5: a 0x880 request (header, message at 0x5c),
 * a 0x840 response (status at 0x10, message at 0x14), and a side buffer whose
 * physical address the kernel writes at request offset 4. */
#ifndef EGIS_H
#define EGIS_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define EGIS_MSG_SIZE	0x4f0
#define EGIS_BLOCK1	0x168	/* opcode block: [0] opcode, [4] argument, [8] flags */
#define EGIS_BLOCK2	0x330	/* extra-command block: [0x124] subcommand */

enum egis_cmd {
	EGIS_PREPARE = 0, EGIS_CLEANUP = 1, EGIS_INIT_ENROLL = 2, EGIS_DO_ENROLL = 3,
	EGIS_FINAL_ENROLL = 4, EGIS_INIT_IDENTIFY = 5, EGIS_DO_IDENTIFY = 6,
	EGIS_FINAL_IDENTIFY = 7, EGIS_CANCEL = 8, EGIS_EXTRA_CONTROL = 9,
	EGIS_EXTRA_COMMAND = 0xa, EGIS_SET_CONTEXT = 0xb, EGIS_SET_CALIBRATION = 0xe,
	EGIS_DATA_INIT = 0x10, EGIS_DATA_UNINIT = 0x11,
};

enum egis_opcode { EGIS_OP_DONE = 0, EGIS_OP_WAIT_IRQ = 4, EGIS_OP_SLEEP = 7, EGIS_OP_RESET = 8 };

struct egis_call {
	uint32_t cmd;
	uint8_t *block1;	/* EGIS_BLOCK1 bytes, in/out, or NULL */
	uint8_t *block2;	/* EGIS_BLOCK2 bytes, in/out, or NULL */
	const void *in;		/* side-buffer input */
	uint32_t in_len;
	void *out;		/* side-buffer output */
	uint32_t *out_len;	/* in: capacity, out: bytes produced */
	uint32_t *w4e0;		/* message word 0x4e0, in/out (do_identify) */
	uint64_t q4e8;		/* message word 0x4e8 (init_enroll) */
};

struct egis;
struct egis *egis_open(const char *app_path, const char *store_dir, bool verbose);
void egis_close(struct egis *e);
int egis_call(struct egis *e, struct egis_call *c, int32_t *code);
/* Follow opcodes in block1 after a call: 0 when done, 1 when an interrupt
 * wait timed out, <0 on error. */
int egis_opcode(struct egis *e, uint8_t *block1, int irq_timeout_ms);
int egis_reset(struct egis *e);
int egis_wait_irq(struct egis *e, int timeout_ms);
/* The sensor interrupt's file: readable when one fired; egis_take_irq consumes it. */
int egis_irq_fd(struct egis *e);
int egis_take_irq(struct egis *e);
#endif
