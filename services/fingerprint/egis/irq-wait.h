// SPDX-License-Identifier: LGPL-2.1-or-later
#pragma once
#include <stdint.h>

/* Single owner of the nonblocking tee_fp fd. A successful wait returns
 * only the IRQ sequence for further checking by the trusted application. */
int egis_wait_irq(int fd, int cancel_fd, int timeout_ms, uint32_t *sequence);
