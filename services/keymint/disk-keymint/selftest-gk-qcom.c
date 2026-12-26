/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm QTI Gatekeeper client for keymint-selftest, using keymaster-qti.c
 * over qti-transport.h on isolated test UIDs only (never 941003). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "selftest-gk.h"
#include "keymaster-qti.h"
#include "qti-transport.h"

#include <errno.h>
#include <string.h>

/* struct selftest_gk is the transport itself. */
static struct qti_transport *tee(struct selftest_gk *gk)
{
	return (struct qti_transport *)gk;
}

static int qti_exchange(void *context, const void *request, size_t size,
	void *reply, size_t *reply_size)
{
	return qti_transport_send(context, request, size, reply, reply_size);
}

int selftest_gk_open(struct selftest_gk **out)
{
	return qti_transport_open((struct qti_transport **)out);
}

void selftest_gk_close(struct selftest_gk *gk)
{
	qti_transport_close(tee(gk));
}

static uint64_t handle_sid(const uint8_t *handle, size_t size)
{
	uint64_t sid = 0;
	if (size >= 9u) {
		for (unsigned i = 0; i < 8u; i++)
			sid |= (uint64_t)handle[1u + i] << (8u * i);
	}
	return sid;
}

int selftest_gk_enroll(struct selftest_gk *gk, uint32_t uid, const char *pin,
	uint8_t handle[SELFTEST_GK_HANDLE_MAX], size_t *handle_size,
	uint64_t *sid)
{
	size_t pw_len = pin ? strlen(pin) : 0;
	if (!gk || uid == 941003u || !pw_len || pw_len > 1024u ||
	    !handle || !handle_size || !sid)
		return -EINVAL;

	*handle_size = SELFTEST_GK_HANDLE_MAX;
	*sid = 0;
	int32_t svc = 0;
	int ret = keymaster_qti_gatekeeper_enroll(qti_exchange, tee(gk), uid,
		NULL, 0, NULL, 0, (const uint8_t *)pin, pw_len,
		handle, handle_size, &svc);
	if (!ret) {
		*sid = handle_sid(handle, *handle_size);
		if (!*sid)
			ret = -EPROTO;
	}
	return ret;
}

int selftest_gk_verify(struct selftest_gk *gk, uint32_t uid,
	const uint8_t *handle, size_t handle_size, uint64_t challenge,
	const char *pin, uint8_t token[KEYMINT_HAT_SIZE], uint32_t *retry_ms)
{
	size_t pw_len = pin ? strlen(pin) : 0;
	if (retry_ms)
		*retry_ms = 0;
	if (!gk || uid == 941003u || !handle || !handle_size ||
	    handle_size > SELFTEST_GK_HANDLE_MAX || !pw_len || pw_len > 1024u)
		return -EINVAL;

	uint8_t local_tok[KEYMINT_HAT_SIZE] = { 0 };
	int32_t svc = 0;
	int ret = keymaster_qti_gatekeeper_verify(qti_exchange, tee(gk), uid,
		handle, handle_size, challenge, (const uint8_t *)pin, pw_len,
		local_tok, &svc);
	if (ret == -EAGAIN && svc > 0 && retry_ms)
		*retry_ms = (uint32_t)svc;
	if (!ret && token)
		memcpy(token, local_tok, KEYMINT_HAT_SIZE);
	keymint_clear(local_tok, sizeof(local_tok));
	return ret;
}
