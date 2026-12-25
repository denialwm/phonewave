/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* How keymint-qcom-qti.c reaches the already-loaded keymaster64 TA:
 * km-qti-qcomtee.c over /dev/tee0 (QTEE), km-qti-qseecom.c over
 * /dev/qseecom_app (legacy QSEECOM). One is linked into each binary. */
#ifndef PHONEWAVE_KM_QTI_TRANSPORT_H
#define PHONEWAVE_KM_QTI_TRANSPORT_H

#include <stddef.h>
#include <stdint.h>

struct km_qti_transport;

/* Finds keymaster64; never loads or unloads it. */
int km_qti_transport_open(struct km_qti_transport **transport);

/* Accepts NULL. */
void km_qti_transport_close(struct km_qti_transport *transport);

/* One command. *reply_size is the reply buffer's size on entry and what the
 * TEE says it filled on return (all of it where the TEE does not say). The
 * caller checks the command against km_qti_command_allowed() first, zeroes
 * the reply buffer, and wipes both buffers afterwards. */
int km_qti_transport_send(struct km_qti_transport *transport,
	uint8_t *request, size_t request_size,
	uint8_t *reply, size_t *reply_size);

#endif
