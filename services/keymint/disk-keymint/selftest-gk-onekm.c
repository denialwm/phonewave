/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Qualcomm OneKeyMint Gatekeeper client for keymint-selftest, through the
 * Goodix Gatekeeper codec (services/fingerprint/goodix/gatekeeper.c) over
 * /dev/tee0 (libqcomtee), on isolated test UIDs only (never 941003). */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "selftest-gk.h"
#include "gatekeeper.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

struct selftest_gk {
	struct qcomtee_object *root;
	struct qcomtee_object *env;
	struct qcomtee_object *loader;
	struct qcomtee_object *app;
};

static struct qcomtee_param p_in(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_INPUT, .ubuf = { p, n } };
}

static struct qcomtee_param p_out(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_OUTPUT, .ubuf = { p, n } };
}

static struct qcomtee_param p_obj(void)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_INPUT, .object = NULL };
}

static struct qcomtee_param p_new(void)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_OUTPUT };
}

static int invoke_obj(struct qcomtee_object *obj, uint32_t op,
	struct qcomtee_param *p, unsigned count)
{
	qcomtee_result_t svc = UINT32_MAX;
	int ret = qcomtee_object_invoke(obj, op, p, count, &svc);
	return ret ? -EIO : svc ? -EACCES : 0;
}

static int exchange(void *context, const void *request, size_t size,
	void *reply, size_t *reply_size)
{
	if (size > GATEKEEPER_REQUEST_MAX || *reply_size > KEYMASTER_REPLY_CAPACITY)
		return -EMSGSIZE;
	uint8_t *request_out = calloc(1, size);
	if (!request_out)
		return -ENOMEM;
	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in((void *)request, size),
		p_in(reply, *reply_size),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(request_out, size),
		p_out(reply, *reply_size),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};
	int ret = invoke_obj(context, 0, p, 10);
	*reply_size = p[5].ubuf.size;
	keymint_clear(request_out, size);
	free(request_out);
	return ret;
}

int selftest_gk_open(struct selftest_gk **out)
{
	if (!out)
		return -EINVAL;
	*out = NULL;

	struct selftest_gk *gk = calloc(1, sizeof(*gk));
	if (!gk)
		return -ENOMEM;

	gk->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
	if (!gk->root) {
		selftest_gk_close(gk);
		return -ENODEV;
	}

	uint32_t uid = geteuid();
	uint8_t identity[] = {
		0xa2, 1, 0x1a,
		(uint8_t)(uid >> 24), (uint8_t)(uid >> 16),
		(uint8_t)(uid >> 8), (uint8_t)uid,
		3, 0x71, 's','e','l','f','t','e','s','t','-','g','k','-','o','n','e','k','m',
	};
	struct qcomtee_param reg[] = { p_in(identity, sizeof(identity)), p_new() };
	int ret = invoke_obj(gk->root, 1, reg, 2);
	if (ret) {
		selftest_gk_close(gk);
		return ret;
	}
	gk->env = reg[1].object;

	uint32_t loader_id = 122;
	struct qcomtee_param open_args[] = { p_in(&loader_id, 4), p_new() };
	ret = invoke_obj(gk->env, 0, open_args, 2);
	if (ret) {
		selftest_gk_close(gk);
		return ret;
	}
	gk->loader = open_args[1].object;

	char name[] = "keymaster64";
	uint32_t arch = 0;
	struct qcomtee_param find[] = {
		p_in(name, sizeof(name) - 1),
		p_out(&arch, 4),
		p_new(),
	};
	ret = invoke_obj(gk->loader, 2, find, 3);
	if (ret) {
		selftest_gk_close(gk);
		return ret;
	}
	gk->app = find[2].object;
	if (arch != 2) {
		selftest_gk_close(gk);
		return -EPROTO;
	}

	/* Gatekeeper signs tokens with the shared HMAC key; make sure it is
	 * agreed (a no-op when qcom-keymintd or the worker already did). */
	struct keymaster_agreement_result agreement = { 0 };
	ret = keymaster_shared_secret_agree_single_tee(exchange, gk->app,
						       &agreement);
	if (ret) {
		selftest_gk_close(gk);
		return ret;
	}

	*out = gk;
	return 0;
}

void selftest_gk_close(struct selftest_gk *gk)
{
	if (!gk)
		return;
	if (gk->app)
		qcomtee_object_refs_dec(gk->app);
	if (gk->loader)
		qcomtee_object_refs_dec(gk->loader);
	if (gk->env)
		qcomtee_object_refs_dec(gk->env);
	if (gk->root)
		qcomtee_object_refs_dec(gk->root);
	free(gk);
}

/* A Gatekeeper password handle starts with its version byte and the secure
 * user ID (host order). */
static uint64_t handle_sid(const uint8_t *handle, size_t size)
{
	uint64_t sid = 0;
	if (size >= 9u)
		for (unsigned i = 0; i < 8u; i++)
			sid |= (uint64_t)handle[1u + i] << (8u * i);
	return sid;
}

int selftest_gk_enroll(struct selftest_gk *gk, uint32_t uid, const char *pin,
	uint8_t handle[SELFTEST_GK_HANDLE_MAX], size_t *handle_size,
	uint64_t *sid)
{
	size_t pw_len = pin ? strlen(pin) : 0;
	if (!gk || uid == GATEKEEPER_NATIVE_UID || !pw_len ||
	    pw_len > GATEKEEPER_PASSWORD_MAX || !handle || !handle_size || !sid)
		return -EINVAL;
	*handle_size = 0;
	*sid = 0;

	struct gatekeeper_credential cred;
	struct gatekeeper_result result;
	int ret = gatekeeper_test_enroll(exchange, gk->app, uid,
		(const uint8_t *)pin, pw_len, &cred, &result);
	if (!ret && (cred.handle_size > SELFTEST_GK_HANDLE_MAX ||
		     handle_sid(cred.handle, cred.handle_size) != cred.secure_user_id))
		ret = -EPROTO;
	if (!ret) {
		memcpy(handle, cred.handle, cred.handle_size);
		*handle_size = cred.handle_size;
		*sid = cred.secure_user_id;
	}
	gatekeeper_clear(&cred, sizeof(cred));
	return ret;
}

int selftest_gk_verify(struct selftest_gk *gk, uint32_t uid,
	const uint8_t *handle, size_t handle_size, uint64_t challenge,
	const char *pin, uint8_t token[KEYMINT_HAT_SIZE], uint32_t *retry_ms)
{
	size_t pw_len = pin ? strlen(pin) : 0;
	if (retry_ms)
		*retry_ms = 0;
	if (!gk || uid == GATEKEEPER_NATIVE_UID || !handle || !handle_size ||
	    handle_size > SELFTEST_GK_HANDLE_MAX ||
	    handle_size > GATEKEEPER_HANDLE_MAX || !pw_len ||
	    pw_len > GATEKEEPER_PASSWORD_MAX)
		return -EINVAL;

	struct gatekeeper_credential cred = {
		.uid = uid,
		.secure_user_id = handle_sid(handle, handle_size),
		.handle_size = handle_size,
	};
	memcpy(cred.handle, handle, handle_size);
	uint8_t local_tok[KEYMINT_HAT_SIZE] = { 0 };
	struct gatekeeper_result result;
	int ret = gatekeeper_test_verify(exchange, gk->app, &cred, challenge,
		(const uint8_t *)pin, pw_len, local_tok, &result);
	if (ret == -EAGAIN && retry_ms)
		*retry_ms = result.retry_ms;
	if (!ret && token)
		memcpy(token, local_tok, KEYMINT_HAT_SIZE);
	keymint_clear(local_tok, sizeof(local_tok));
	gatekeeper_clear(&cred, sizeof(cred));
	return ret;
}
