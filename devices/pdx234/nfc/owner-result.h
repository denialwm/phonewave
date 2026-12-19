/* SPDX-License-Identifier: LGPL-2.1-or-later */
#include <stdbool.h>
#include <stddef.h>

/* For Sony 67.2.A.3.178 nfc_hw_secure_check only. This service-specific
 * return is matched only on the final flag query. Registration and opening
 * the service both require explicit success. Reject a secure indication. */
static bool sony_nfc_available(int transport, int service, size_t size, unsigned flag)
{
	if (transport || flag == 1)
		return false;
	if (service == 10)
		return (flag == 0xff || flag == 0) && size <= 1;
	return !service && size == 1 && flag == 0;
}
