/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* qti-transport.h over QSEECOM (/dev/qseecom_app, SM8350 and older). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "qti-transport.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/qcom_qseecom.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

struct qti_transport {
	int fd;
	uint32_t app_id;
};

int qti_transport_open(struct qti_transport **transport)
{
	if (!transport)
		return -EINVAL;
	*transport = NULL;

	struct qti_transport *t = calloc(1, sizeof(*t));
	if (!t)
		return -ENOMEM;

	t->fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
	if (t->fd < 0) {
		int ret = -errno;
		free(t);
		return ret;
	}

	struct qcom_qseecom_lookup lookup = { .name = "keymaster64" };
	int ret = ioctl(t->fd, QCOM_QSEECOM_IOC_LOOKUP, &lookup) < 0 ? -errno :
		  !lookup.app_id ? -ENOENT : 0;
	if (ret) {
		qti_transport_close(t);
		return ret;
	}
	t->app_id = lookup.app_id;
	*transport = t;
	return 0;
}

void qti_transport_close(struct qti_transport *transport)
{
	if (!transport)
		return;
	close(transport->fd);
	free(transport);
}

int qti_transport_send(struct qti_transport *transport,
	const uint8_t *request, size_t request_size,
	uint8_t *reply, size_t *reply_size)
{
	if (!transport || !request || !request_size || !reply || !reply_size ||
	    !*reply_size)
		return -EINVAL;
	if (request_size > QCOM_QSEECOM_MAX_SEND_BUF ||
	    *reply_size > QCOM_QSEECOM_MAX_SEND_BUF)
		return -EMSGSIZE;

	struct qcom_qseecom_send send = {
		.app_id = transport->app_id,
		.req_len = (uint32_t)request_size,
		.rsp_len = (uint32_t)*reply_size,
		.req_ptr = (uintptr_t)request,
		.rsp_ptr = (uintptr_t)reply,
	};
	return ioctl(transport->fd, QCOM_QSEECOM_IOC_SEND, &send) < 0 ? -errno : 0;
}
