/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Gatekeeper worker's backend for the Qualcomm TEE: Gatekeeper inside
 * keymaster64, borrowed through qcomtee with the worker's real identity, and
 * the native shared-secret agreement before any operation. */
#define _GNU_SOURCE
#include "gatekeeper.h"
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <unistd.h>

static struct qcomtee_param input(void *p, size_t n)
{ return (struct qcomtee_param){.attr = QCOMTEE_UBUF_INPUT, .ubuf = {p, n}}; }
static struct qcomtee_param output(void *p, size_t n)
{ return (struct qcomtee_param){.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {p, n}}; }
static struct qcomtee_param object(void)
{ return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_INPUT, .object = NULL}; }
static struct qcomtee_param new_object(void)
{ return (struct qcomtee_param){.attr = QCOMTEE_OBJREF_OUTPUT}; }

static int invoke(struct qcomtee_object *object_ref, uint32_t op, struct qcomtee_param *p, unsigned count)
{
    qcomtee_result_t service = UINT32_MAX;
    int ret = qcomtee_object_invoke(object_ref, op, p, count, &service);
    return ret ? -EIO : service ? -EACCES : 0;
}

static int exchange(void *context, const void *request, size_t size, void *reply, size_t *reply_size)
{
    if (size > GATEKEEPER_REQUEST_MAX || *reply_size > KEYMASTER_REPLY_CAPACITY) return -EMSGSIZE;
    uint8_t *request_out = calloc(1, size);
    if (!request_out) return -ENOMEM;
    uint32_t offsets[4] = {0}, is64 = 1;
    struct qcomtee_param p[] = {
        input((void *)request, size), input(reply, *reply_size), input(offsets, sizeof(offsets)), input(&is64, 4),
        output(request_out, size), output(reply, *reply_size), object(), object(), object(), object()
    };
    int ret = invoke(context, 0, p, 10);
    *reply_size = p[5].ubuf.size;
    gatekeeper_clear(request_out, size); free(request_out);
    return ret;
}

struct transport { struct qcomtee_object *root, *env, *loader, *app; };

static int connect_keymaster(struct transport *t)
{
    t->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
    if (!t->root) return -ENODEV;
    uint32_t uid = geteuid();
    uint8_t identity[] = {0xa2, 1, 0x1a, uid >> 24, uid >> 16, uid >> 8, uid,
        3, 0x71, 'g','a','t','e','k','e','e','p','e','r','-','w','o','r','k','e','r'};
    struct qcomtee_param reg[] = {input(identity, sizeof(identity)), new_object()};
    int ret = invoke(t->root, 1, reg, 2);
    if (ret) return ret;
    t->env = reg[1].object;
    uint32_t loader_id = 122;
    struct qcomtee_param open[] = {input(&loader_id, 4), new_object()};
    if ((ret = invoke(t->env, 0, open, 2))) return ret;
    t->loader = open[1].object;
    char name[] = "keymaster64"; uint32_t arch = 0;
    struct qcomtee_param find[] = {input(name, sizeof(name) - 1), output(&arch, 4), new_object()};
    if ((ret = invoke(t->loader, 2, find, 3))) return ret;
    t->app = find[2].object;
    if (arch != 2) { fprintf(stderr,"Gatekeeper keymaster architecture=%u\n",arch); return -EPROTO; }
    struct keymaster_agreement_result agreement;
    ret = keymaster_shared_secret_agree_single_tee(exchange, t->app, &agreement);
    fprintf(stderr,"Gatekeeper readiness stage=%s result=%d exchange=%d keymint=%d\n",
        agreement.stage,ret,agreement.exchange_status,agreement.keymint_status);
    return ret;
}

static void disconnect_keymaster(struct transport *t)
{
    /* Every object is borrowed. In particular, never unload Keymaster. */
    if (t->app) qcomtee_object_refs_dec(t->app);
    if (t->loader) qcomtee_object_refs_dec(t->loader);
    if (t->env) qcomtee_object_refs_dec(t->env);
    if (t->root) qcomtee_object_refs_dec(t->root);
}


struct gatekeeper_backend { struct transport t; };

int gatekeeper_backend_open(struct gatekeeper_backend **backend)
{
    *backend = calloc(1, sizeof(**backend));
    if (!*backend) return -ENOMEM;
    int ret = connect_keymaster(&(*backend)->t);
    if (ret) { gatekeeper_backend_close(*backend); *backend = NULL; }
    return ret;
}

void gatekeeper_backend_close(struct gatekeeper_backend *backend)
{
    if (!backend) return;
    disconnect_keymaster(&backend->t);
    free(backend);
}

int gatekeeper_backend_enroll(struct gatekeeper_backend *backend, uint32_t uid,
    const struct gatekeeper_credential *current,
    const uint8_t *password, size_t password_size,
    const uint8_t *desired, size_t desired_size,
    struct gatekeeper_credential *output, struct gatekeeper_result *result)
{
    return gatekeeper_enroll(exchange, backend->t.app, uid, current, password,
        password_size, desired, desired_size, output, result);
}

int gatekeeper_backend_verify(struct gatekeeper_backend *backend,
    const struct gatekeeper_credential *credential, uint64_t challenge,
    const uint8_t *password, size_t password_size,
    uint8_t token[GATEKEEPER_HAT_SIZE], struct gatekeeper_result *result)
{
    return gatekeeper_verify(exchange, backend->t.app, credential, challenge,
        password, password_size, token, result);
}
