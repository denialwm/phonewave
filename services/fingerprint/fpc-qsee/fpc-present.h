/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Discovery for the FPC QSEECOM worker: the driver is bound and its node is the
 * root-only command device. */
#ifndef FPC_PRESENT_H
#define FPC_PRESENT_H

#include <sys/stat.h>

#include "fpc-tac.h"

/* Match the compatible of a device bound to the platform driver. */
int fpc_detect_protocol(const char *driver_path, enum fpc_protocol *protocol);

/* Require the driver directory and a root-only character device. */
int fpc_present(const char *driver_path, const char *node_path);

static inline int fpc_node_ok(const struct stat *node)
{
	return S_ISCHR(node->st_mode) && !node->st_uid && !(node->st_mode & 077);
}

#endif
