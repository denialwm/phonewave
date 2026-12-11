// SPDX-License-Identifier: LGPL-2.1-or-later
#include <sys/stat.h>

#include "fpc-present.h"

int fpc_present(const char *driver_path, const char *node_path)
{
	struct stat driver, node;

	if (stat(driver_path, &driver) || !S_ISDIR(driver.st_mode))
		return -1;
	if (stat(node_path, &node) || !fpc_node_ok(&node))
		return -1;
	return 0;
}
