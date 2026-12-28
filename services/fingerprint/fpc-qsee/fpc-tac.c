// SPDX-License-Identifier: LGPL-2.1-or-later
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include "fpc-tac.h"

int fpc_tac_open(struct fpc_tac *t, const char *node)
{
	t->fd = open(node, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
	return t->fd < 0 ? -errno : 0;
}

void fpc_tac_close(struct fpc_tac *t)
{
	if (t->fd >= 0)
		close(t->fd);
	t->fd = -1;
}

void fpc_tac_put(void *page, size_t page_len, uint32_t group, uint32_t cmd,
		 const void *in, size_t in_len)
{
	uint8_t *p = page;

	memset(p, 0, page_len);
	memcpy(p, &group, sizeof(group));
	memcpy(p + 4, &cmd, sizeof(cmd));
	/* The trusted application writes its status at +8. */
	if (in && in_len <= page_len - 12)
		memcpy(p + 12, in, in_len);
}

int32_t fpc_tac_ta_status(const void *page)
{
	int32_t status;

	memcpy(&status, (const uint8_t *)page + 8, sizeof(status));
	return status;
}

/* Sends one command page; the transfer status (>= 0) or a negative errno. */
int fpc_tac_command(struct fpc_tac *t, uint32_t group, uint32_t cmd,
		    const void *in, size_t in_len, void *out, size_t out_len)
{
	struct fpc_qsee_cmd c;

	/* A failed call leaves a cleared reply, never stale stack bytes. */
	if (out)
		memset(out, 0, out_len);
	if (in_len > FPC_QSEE_PAGE_SIZE - 12 || out_len > FPC_QSEE_PAGE_SIZE)
		return -EINVAL;
	fpc_tac_put(c.data, sizeof(c.data), group, cmd, in, in_len);
	c.size = 12 + in_len;
	c.status = 0;
	if (ioctl(t->fd, FPC_QSEE_IOC_CMD, &c))
		return -errno;
	if (out)
		memcpy(out, c.data, out_len);
	return c.status;
}

int fpc_reset(struct fpc_tac *t, int assert)
{
	struct fpc_qsee_reset r = {.assert = assert ? 1 : 0};

	return ioctl(t->fd, FPC_QSEE_IOC_RESET, &r) ? -errno : 0;
}

int fpc_wait_irq(struct fpc_tac *t, uint32_t timeout_ms)
{
	struct fpc_qsee_irq q = {.timeout_ms = timeout_ms, .pending = 0};

	if (ioctl(t->fd, FPC_QSEE_IOC_WAIT_IRQ, &q))
		return -errno;
	return q.pending ? 0 : -ETIMEDOUT;
}

/* The sensor answers -12 (reset hardware) when it wakes: pulse the reset line
 * and try again, twice, the way the stock HAL does. */
int fpc_sensor_init(struct fpc_tac *t)
{
	static const unsigned int settle_ms[] = {10, 20};
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int32_t status;
	size_t i;

	if (fpc_tac_command(t, FPC_GROUP_SENSOR, 0, NULL, 0, page, sizeof(page)) < 0)
		return -EIO;
	status = fpc_tac_ta_status(page);
	if (status != -12)
		return status ? -EIO : 0;

	for (i = 0; i < sizeof(settle_ms) / sizeof(settle_ms[0]); i++) {
		if (fpc_reset(t, 1))
			return -errno;
		usleep(settle_ms[i] * 1000);
		if (fpc_reset(t, 0))
			return -errno;
		usleep(settle_ms[i] * 1000);
		if (fpc_tac_command(t, FPC_GROUP_SENSOR, 0, NULL, 0, page,
				    sizeof(page)) < 0)
			return -EIO;
		status = fpc_tac_ta_status(page);
		if (status == 0)
			return 0;
		if (status != -12)
			return -EIO;
	}
	return -EIO;
}

int fpc_arm(struct fpc_tac *t)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];

	/* Drop a latched interrupt first, so the wait is this touch's. */
	fpc_wait_irq(t, 0);
	if (fpc_tac_command(t, FPC_GROUP_SENSOR, 3, NULL, 0, page, sizeof(page)) < 0)
		return -errno;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}

/* Returns 0 when an image was taken, 3 to retry, negative on error. */
int fpc_capture(struct fpc_tac *t, uint32_t *quality)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret;

	ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 4, NULL, 0, page, sizeof(page));
	if (ret < 0)
		return ret;
	if (quality)
		memcpy(quality, page + 16, sizeof(*quality));
	return fpc_tac_ta_status(page);
}

/* Whether a finger is present: > 0 yes, 0 no, negative on error. The stock
 * HAL runs this after the touch IRQ, which the sensor also raises when the
 * wait is armed, so its answer decides whether the edge was a finger. */

/* Return the sensor to its deep sleep; the stock HAL does this after every
 * capture, and the next arm wakes it into touch detection. */
int fpc_sleep(struct fpc_tac *t)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	int ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 5, NULL, 0,
				  page, sizeof(page));

	if (ret < 0)
		return ret;
	return fpc_tac_ta_status(page) ? -EIO : 0;
}
