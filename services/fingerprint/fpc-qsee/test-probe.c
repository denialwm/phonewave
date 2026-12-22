// SPDX-License-Identifier: LGPL-2.1-or-later
/* Host tests for the FPC worker's discovery. Run: cc -std=gnu11 -D_GNU_SOURCE
 * -Wall -Wextra -Werror -o /tmp/test-probe test-probe.c fpc-present.c
 * && /tmp/test-probe */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#include "fpc-present.h"

static char dir[] = "/tmp/fpc-probe-XXXXXX";

static void make(const char *path, mode_t mode)
{
	FILE *f = fopen(path, "w");
	if (f) fclose(f);
	chmod(path, mode);
}

int main(void)
{
	char driver[256], node[256];

	if (!mkdtemp(dir)) return 2;
	snprintf(driver, sizeof(driver), "%s/fpc-qsee", dir);
	snprintf(node, sizeof(node), "%s/fpc_qsee", dir);

	/* No driver directory: not present. */
	assert(fpc_present(driver, node) != 0);

	mkdir(driver, 0755);

	/* Driver bound, node missing. */
	assert(fpc_present(driver, node) != 0);

	/* A regular file is not the command node. */
	make(node, 0600);
	assert(fpc_present(driver, node) != 0);

	/* The node must be root-owned with no group or other bits. */
	if (geteuid() == 0) {
		unlink(node);
		assert(mknod(node, S_IFCHR | 0600, makedev(10, 260)) == 0);
		assert(fpc_present(driver, node) == 0);
		chmod(node, 0666);
		assert(fpc_present(driver, node) != 0);
	}

	unlink(node);
	rmdir(driver);
	rmdir(dir);
	printf("test-probe: OK\n");
	return 0;
}
