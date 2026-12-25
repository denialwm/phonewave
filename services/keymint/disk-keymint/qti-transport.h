/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* How a command reaches Qualcomm's numbered-CBOR keymaster64. The messages
 * are the same on every chip that speaks them; the road is not: QTEE objects
 * over /dev/tee0 from SM8550 on (qti-transport-qcomtee.c), QSEECOM over
 * /dev/qseecom_app before (qti-transport-qseecom.c). One is linked into each
 * binary. The TA is the one the bootloader loaded; it is never unloaded. */
#ifndef PHONEWAVE_QTI_TRANSPORT_H
#define PHONEWAVE_QTI_TRANSPORT_H

#include <stddef.h>
#include <stdint.h>

struct qti_transport;

/* Returns 0 or a negative errno, with *transport NULL on failure. */
int qti_transport_open(struct qti_transport **transport);

/* Accepts NULL. */
void qti_transport_close(struct qti_transport *transport);

/* Sends request and waits for the reply. *reply_size is the room in reply on
 * entry and what the TEE filled, at most that, on return; QSEECOM does not
 * say and leaves it. Returns 0 or a negative errno. The caller wipes both
 * buffers. */
int qti_transport_send(struct qti_transport *transport,
	const uint8_t *request, size_t request_size,
	uint8_t *reply, size_t *reply_size);

#endif
