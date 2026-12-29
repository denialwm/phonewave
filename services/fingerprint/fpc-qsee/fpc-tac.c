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

/* The two applications put ordinary parameters at different offsets.
 * Blob and database-transfer commands retain their explicit +12 layout. */
int fpc_tac_command_at(struct fpc_tac *t, uint32_t group, uint32_t cmd,
		       size_t offset, const void *in, size_t in_len,
		       void *out, size_t out_len)
{
	struct fpc_qsee_cmd c = {0};
	int status;

	if (out)
		memset(out, 0, out_len);
	if ((offset != 8 && offset != 12) ||
	    in_len > FPC_QSEE_PAGE_SIZE - offset ||
	    out_len > FPC_QSEE_PAGE_SIZE || (in_len && !in))
		return -EINVAL;
	fpc_tac_put(c.data, sizeof(c.data), group, cmd, NULL, 0);
	if (in_len)
		memcpy(c.data + offset, in, in_len);
	c.size = t->protocol == FPC_PROTOCOL_1264 ? sizeof(c.data) : offset + in_len;
	if (ioctl(t->fd, FPC_QSEE_IOC_CMD, &c)) {
		status = -errno;
	} else {
		status = c.status;
		if (out)
			memcpy(out, c.data, out_len);
	}
	explicit_bzero(&c, sizeof(c));
	return status;
}

int fpc_tac_command(struct fpc_tac *t, uint32_t group, uint32_t cmd,
		    const void *in, size_t in_len, void *out, size_t out_len)
{
	return fpc_tac_command_at(t, group, cmd, 12, in, in_len, out, out_len);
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
	int status;
	size_t i;

	status = fpc_tac_command(t, FPC_GROUP_SENSOR, 0, NULL, 0, NULL, 0);
	for (i = 0; status == -12 && i < sizeof(settle_ms) / sizeof(settle_ms[0]); i++) {
		int ret = fpc_reset(t, 1);

		if (ret)
			return ret;
		usleep(settle_ms[i] * 1000);
		ret = fpc_reset(t, 0);
		if (ret)
			return ret;
		usleep(settle_ms[i] * 1000);
		status = fpc_tac_command(t, FPC_GROUP_SENSOR, 0, NULL, 0, NULL, 0);
	}
	return status ? -EIO : 0;
}

int fpc_arm(struct fpc_tac *t)
{
	int ret;

	/* Drop the old edge. FPC1264 also pulses its IRQ while arming. */
	ret = fpc_wait_irq(t, 0);
	if (ret && ret != -ETIMEDOUT)
		return ret;
	ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 3, NULL, 0, NULL, 0);
	if (ret)
		return ret < 0 ? ret : -EIO;
	if (t->protocol == FPC_PROTOCOL_1264) {
		ret = fpc_wait_irq(t, 0);
		if (ret && ret != -ETIMEDOUT)
			return ret;
	}
	return 0;
}

int fpc_capture(struct fpc_tac *t, uint32_t *quality)
{
	uint8_t page[FPC_QSEE_PAGE_SIZE];
	uint32_t waited = 1;
	int ret;

	if (quality)
		*quality = 0;
	if (t->protocol == FPC_PROTOCOL_1264)
		return fpc_tac_command_at(t, FPC_GROUP_SENSOR, 4, 8,
					  &waited, sizeof(waited), NULL, 0);
	ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 4, NULL, 0, page, sizeof(page));
	if (ret >= 0 && quality)
		memcpy(quality, page + 16, sizeof(*quality));
	return ret;
}

int fpc_sleep(struct fpc_tac *t)
{
	int ret = fpc_tac_command(t, FPC_GROUP_SENSOR, 5, NULL, 0, NULL, 0);

	return ret ? -EIO : 0;
}
