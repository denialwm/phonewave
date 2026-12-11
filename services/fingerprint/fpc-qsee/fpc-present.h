/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Discovery for the FPC1020 worker: the driver is bound and its node is the
 * root-only command device. */
#ifndef FPC_PRESENT_H
#define FPC_PRESENT_H

#include <sys/stat.h>

/* Zero when the driver directory exists and the node is a root-owned
 * character device with no group or other bits. */
int fpc_present(const char *driver_path, const char *node_path);

static inline int fpc_node_ok(const struct stat *node)
{
	return S_ISCHR(node->st_mode) && !node->st_uid && !(node->st_mode & 077);
}

#endif
