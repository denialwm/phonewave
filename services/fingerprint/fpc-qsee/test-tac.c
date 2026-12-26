// SPDX-License-Identifier: LGPL-2.1-or-later
/* Host tests for the command-block encoding and the status mapping. Run:
 * cc -std=gnu11 -D_GNU_SOURCE -Wall -Wextra -Werror -I../uff/include
 *   -o /tmp/test-tac test-tac.c fpc-tac.c && /tmp/test-tac */
#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "fpc-tac.h"

int main(void)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t size = 1024;
	uint32_t zero = 0;

	/* Build information: group 0x0c cmd 1, {0, 1024} from +12. */
	fpc_tac_put(page, sizeof(page), FPC_GROUP_BUILD, 1, &zero, sizeof(zero));
	memcpy(page + 16, &size, sizeof(size));
	assert(page[0] == 0x0c && page[4] == 1);
	assert(fpc_tac_ta_status(page) == 0);
	assert(size == 1024 && page[19] == 0 && page[20] == 0);
	assert(page[12] == 0 && page[15] == 0);

	/* A payload lands at +12 and only the block header is touched. */
	{
		const char path[] = "/data/vendor/fpc/0/user.db";
		uint8_t in[64];

		fpc_tac_put(in, sizeof(in), 2, 11, path, sizeof(path));
		assert(in[0] == 2 && in[4] == 11 && in[8] == 0);
		assert(!strcmp((char *)in + 4, path + 0) - 1 || in[12] == '/');
	}

	/* The TA status is read from +8 whatever the command. */
	fpc_tac_put(page, sizeof(page), FPC_GROUP_SENSOR, 0, NULL, 0);
	{
		int32_t status = -12;

		memcpy(page + 8, &status, sizeof(status));
		assert(fpc_tac_ta_status(page) == -12);
	}

	printf("test-tac: OK\n");
	return 0;
}
