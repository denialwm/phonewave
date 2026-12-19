/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Root-only AF_UNIX protocol between phonewave-encryption and the
 * TEE-agnostic keymint-disk-worker (/run/phonewave-keymint/disk.sock).
 *
 * All integers are little-endian.
 *
 * Request header (32 bytes):
 *   [0..8)   "PWKM1\0\0\0"
 *   [8..12)  u32 op
 *   [12..16) u32 len1
 *   [16..24) u64 arg
 *   [24..28) u32 len2
 *   [28..32) u32 len3
 *   followed by len1 + len2 + len3 payload bytes.
 *
 * Reply header (32 bytes):
 *   [0..8)   "PWKR1\0\0\0"
 *   [8..12)  i32 status   (0 or negative Linux errno)
 *   [12..16) i32 km_error (0 or negative Keymaster/KeyMint error)
 *   [16..24) u64 aux      (op_handle on BEGIN, consumed on UPDATE, else 0)
 *   [24..28) u32 len1
 *   [28..32) u32 reserved (0)
 *   followed by len1 payload bytes. */
#ifndef PHONEWAVE_KEYMINT_DISK_PROTO_H
#define PHONEWAVE_KEYMINT_DISK_PROTO_H

#include <stdint.h>

#define KEYMINT_DISK_REQ_MAGIC		"PWKM1\0\0\0"
#define KEYMINT_DISK_RSP_MAGIC		"PWKR1\0\0\0"
#define KEYMINT_DISK_HEADER_SIZE	32u
#define KEYMINT_DISK_MAX_OPS		16u

enum keymint_disk_op {
	KEYMINT_DISK_OP_GENERATE_KEY	= 1u,
	KEYMINT_DISK_OP_BEGIN		= 2u,
	KEYMINT_DISK_OP_UPDATE		= 3u,
	KEYMINT_DISK_OP_FINISH		= 4u,
	KEYMINT_DISK_OP_ABORT		= 5u,
	KEYMINT_DISK_OP_UPGRADE_KEY	= 6u,
	KEYMINT_DISK_OP_DELETE_KEY	= 7u,
};

#endif
