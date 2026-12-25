/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* keymaster64 over /dev/tee0 (libqcomtee), for km-qti-transport.h. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "km-qti-messages.h"
#include "km-qti-transport.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

struct km_qti_transport {
	struct qcomtee_object *root;
	struct qcomtee_object *env;
	struct qcomtee_object *loader;
	struct qcomtee_object *app;
	uint8_t *req_out;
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

int km_qti_transport_open(struct km_qti_transport **transport)
{
	if (!transport)
		return -EINVAL;
	*transport = NULL;

	struct km_qti_transport *t = calloc(1, sizeof(*t));
	if (!t)
		return -ENOMEM;

	t->req_out = calloc(1, QTI_KM_MAX_MSG_SIZE);
	if (!t->req_out) {
		km_qti_transport_close(t);
		return -ENOMEM;
	}

	t->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
	if (!t->root) {
		km_qti_transport_close(t);
		return -ENODEV;
	}

	uint32_t uid = geteuid();
	uint8_t identity[] = {
		0xa2, 1, 0x1a,
		(uint8_t)(uid >> 24), (uint8_t)(uid >> 16),
		(uint8_t)(uid >> 8), (uint8_t)uid,
		3, 0x6c, 'd','i','s','k','-','k','e','y','m','i','n','t',
	};
	struct qcomtee_param reg[] = { p_in(identity, sizeof(identity)), p_new() };
	int ret = invoke_obj(t->root, 1, reg, 2);
	if (ret) {
		km_qti_transport_close(t);
		return ret;
	}
	t->env = reg[1].object;

	uint32_t loader_id = 122;
	struct qcomtee_param open_args[] = { p_in(&loader_id, 4), p_new() };
	ret = invoke_obj(t->env, 0, open_args, 2);
	if (ret) {
		km_qti_transport_close(t);
		return ret;
	}
	t->loader = open_args[1].object;

	char name[] = "keymaster64";
	uint32_t arch = 0;
	struct qcomtee_param find[] = {
		p_in(name, sizeof(name) - 1),
		p_out(&arch, 4),
		p_new(),
	};
	ret = invoke_obj(t->loader, 2, find, 3);
	if (ret) {
		km_qti_transport_close(t);
		return ret;
	}
	t->app = find[2].object;
	if (arch != 2) {
		km_qti_transport_close(t);
		return -EPROTO;
	}

	*transport = t;
	return 0;
}

void km_qti_transport_close(struct km_qti_transport *transport)
{
	if (!transport)
		return;
	/* Every QTEE object is borrowed; never unload keymaster64. */
	if (transport->app)
		qcomtee_object_refs_dec(transport->app);
	if (transport->loader)
		qcomtee_object_refs_dec(transport->loader);
	if (transport->env)
		qcomtee_object_refs_dec(transport->env);
	if (transport->root)
		qcomtee_object_refs_dec(transport->root);
	if (transport->req_out) {
		keymint_clear(transport->req_out, QTI_KM_MAX_MSG_SIZE);
		free(transport->req_out);
	}
	free(transport);
}

int km_qti_transport_send(struct km_qti_transport *transport,
	uint8_t *request, size_t request_size,
	uint8_t *reply, size_t *reply_size)
{
	if (request_size > QTI_KM_MAX_MSG_SIZE)
		return -EMSGSIZE;
	memset(transport->req_out, 0, request_size);

	uint32_t offsets[4] = { 0 }, is64 = 1;
	struct qcomtee_param p[] = {
		p_in(request, request_size),
		p_in(reply, *reply_size),
		p_in(offsets, sizeof(offsets)),
		p_in(&is64, 4),
		p_out(transport->req_out, request_size),
		p_out(reply, *reply_size),
		p_obj(), p_obj(), p_obj(), p_obj(),
	};
	int ret = invoke_obj(transport->app, 0, p, 10);
	*reply_size = p[5].ubuf.size;
	keymint_clear(transport->req_out, request_size);
	return ret;
}
