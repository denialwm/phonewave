// SPDX-License-Identifier: LGPL-2.1-or-later
#include <dirent.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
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

/* Select the signed application's protocol from the bound hardware. */
int fpc_detect_protocol(const char *driver_path, enum fpc_protocol *protocol)
{
	struct dirent *entry;
	DIR *dir = opendir(driver_path);
	int ret = -ENODEV;

	if (!dir)
		return -errno;
	while ((entry = readdir(dir))) {
		char path[PATH_MAX], compatible[256];
		FILE *file;
		size_t n, pos;
		int length;

		if (entry->d_name[0] == '.')
			continue;
		length = snprintf(path, sizeof(path), "%s/%s/of_node/compatible",
				  driver_path, entry->d_name);
		if (length < 0 || (size_t)length >= sizeof(path))
			continue;
		file = fopen(path, "r");
		if (!file)
			continue;
		n = fread(compatible, 1, sizeof(compatible), file);
		fclose(file);
		for (pos = 0; pos < n;) {
			size_t length = strnlen(compatible + pos, n - pos);
			enum fpc_protocol found;

			if (length == n - pos)
				break;
			if (!strcmp(compatible + pos, "fpc,fpc1264"))
				found = FPC_PROTOCOL_1264;
			else if (!strcmp(compatible + pos, "fpc,fpc1020"))
				found = FPC_PROTOCOL_1020;
			else {
				pos += length + 1;
				continue;
			}
			if (!ret && *protocol != found) {
				ret = -EINVAL;
				goto out;
			}
			*protocol = found;
			ret = 0;
			break;
		}
	}
out:
	closedir(dir);
	return ret;
}
