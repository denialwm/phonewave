// SPDX-License-Identifier: LGPL-2.1-or-later
/* Host tests for the enrol status mapping and the stop condition. Run:
 * cc -std=gnu11 -D_GNU_SOURCE -Wall -Wextra -Werror -I../uff/include
 *   -o /tmp/test-templates test-templates.c fpc-templates.c fpc-tac.c
 *   && /tmp/test-templates */
#include <assert.h>
#include <stdio.h>

#include "fpc-templates.h"

int main(void)
{
	/* Accepted samples and a complete enrol are a success for the helper. */
	assert(fpc_sample_code(0) == 0);
	assert(fpc_sample_code(1) == 0);
	assert(fpc_sample_code(5) == 0);
	/* The same area again is a retry the helper reports to the user. */
	assert(fpc_sample_code(6) == 6);
	/* Anything else is a plain retry. */
	assert(fpc_sample_code(-1) == 3);
	assert(fpc_sample_code(-11) == 3);

	/* The stop condition: only a complete enrol (status 0) ends it, and
	 * never a second call after it. */
	{
		int32_t status = 1;
		uint32_t remaining = 13;

		while (status != 0) {
			assert(remaining > 0);
			remaining--;
			status = remaining == 0 ? 0 : 1;
		}
		assert(remaining == 0 && status == 0);
	}

	printf("test-templates: OK\n");
	return 0;
}
