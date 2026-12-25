/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* keymaster64 over /dev/qseecom_app (legacy QSEECOM), for
 * km-qti-transport.h. Built with KEYMINT_QTI_KM41. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "km-qti-messages.h"
#include "km-qti-transport.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/qcom_qseecom.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define QSEECOM_KM_DEVICE	"/dev/qseecom_app"
#define QSEECOM_KM_APP_NAME	"keymaster64"
#define QSEECOM_KM_GET_VERSION	0x200u
#define QSEECOM_KM_SET_VERSION	0x207u

/* What libkeymasterdeviceutils asks before it picks a dialect: the numbered
 * CBOR one from Keymaster 4.1 on, with bare key blobs in the answers from
 * TA version 4.540 on. */
#define QSEECOM_KM_MAJOR	4u
#define QSEECOM_KM_MINOR	1u
#define QSEECOM_KM_TA_MINOR	540u

struct km_qti_transport {
	int fd;
	uint32_t app_id;
};

static int check_version(struct km_qti_transport *t)
{
	uint32_t request = QSEECOM_KM_GET_VERSION;
	uint32_t reply[16] = { 0 };	/* status, major, minor, TA major, TA minor */
	size_t size = sizeof(reply);
	int ret = km_qti_transport_send(t, (uint8_t *)&request, sizeof(request),
					(uint8_t *)reply, &size);

	if (ret)
		return ret;
	if (reply[0])
		return -EPROTO;
	if (reply[1] != QSEECOM_KM_MAJOR || reply[2] < QSEECOM_KM_MINOR ||
	    reply[3] != QSEECOM_KM_MAJOR || reply[4] < QSEECOM_KM_TA_MINOR)
		return -EOPNOTSUPP;
	return 0;
}

/* The client's own version, with libkeymasterdeviceutils' values, as stock
 * sends them when it opens the TA. (A generate refused with -49 is another
 * matter: the time listener 0xb is missing, see qseecom-secure-storage.) */
static int set_version(struct km_qti_transport *t)
{
	uint32_t request[] = { QSEECOM_KM_SET_VERSION, 4, 5, 4, 5, 0 };
	uint32_t reply[16] = { 0 };
	size_t size = sizeof(reply);
	int ret = km_qti_transport_send(t, (uint8_t *)request, sizeof(request),
					(uint8_t *)reply, &size);

	if (ret)
		return ret;
	return reply[0] ? -EPROTO : 0;
}

int km_qti_transport_open(struct km_qti_transport **transport)
{
	if (!transport)
		return -EINVAL;
	*transport = NULL;

	struct km_qti_transport *t = calloc(1, sizeof(*t));
	if (!t)
		return -ENOMEM;

	t->fd = open(QSEECOM_KM_DEVICE, O_RDWR | O_CLOEXEC);
	if (t->fd < 0) {
		int ret = -errno;
		free(t);
		return ret;
	}

	struct qcom_qseecom_lookup lookup = { 0 };
	memcpy(lookup.name, QSEECOM_KM_APP_NAME, sizeof(QSEECOM_KM_APP_NAME));
	int ret = ioctl(t->fd, QCOM_QSEECOM_IOC_LOOKUP, &lookup) < 0 ? -errno : 0;
	if (!ret && !lookup.app_id)
		ret = -ENOENT;
	if (!ret) {
		t->app_id = lookup.app_id;
		ret = check_version(t);
	}
	if (!ret)
		ret = set_version(t);
	if (ret) {
		km_qti_transport_close(t);
		return ret;
	}

	*transport = t;
	return 0;
}

void km_qti_transport_close(struct km_qti_transport *transport)
{
	if (!transport)
		return;
	close(transport->fd);
	free(transport);
}

int km_qti_transport_send(struct km_qti_transport *transport,
	uint8_t *request, size_t request_size,
	uint8_t *reply, size_t *reply_size)
{
	if (!request_size || request_size > QTI_KM_MAX_MSG_SIZE ||
	    *reply_size > QTI_KM_MAX_MSG_SIZE)
		return -EMSGSIZE;

	/* The TA does not say how much it wrote: *reply_size stays. */
	struct qcom_qseecom_send send = {
		.app_id = transport->app_id,
		.req_len = (uint32_t)request_size,
		.rsp_len = (uint32_t)*reply_size,
		.req_ptr = (uintptr_t)request,
		.rsp_ptr = (uintptr_t)reply,
	};
	return ioctl(transport->fd, QCOM_QSEECOM_IOC_SEND, &send) < 0 ? -errno : 0;
}
