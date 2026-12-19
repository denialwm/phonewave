// SPDX-License-Identifier: LGPL-2.1-or-later
#pragma once
#include "qcomtee_object.h"
#include <errno.h>
#include <stdint.h>
#include <string.h>
struct sony_version {
    uint32_t api_major, api_minor, ta_major, ta_minor;
};
static int sony_version_check(struct qcomtee_object *provider, struct sony_version *v) {
    uint32_t request = 0x200, scratch = 0, reply[10239] = {0}, offsets[4] = {0}, arch = 1;
    const struct qcomtee_param empty = {.attr = QCOMTEE_OBJREF_INPUT};
    struct qcomtee_param args[] = {{.attr = QCOMTEE_UBUF_INPUT, .ubuf = {&request, 4}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {reply, sizeof reply}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {offsets, sizeof offsets}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {&arch, 4}},
                                   {.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {&scratch, 4}},
                                   {.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {reply, sizeof reply}},
                                   empty,
                                   empty,
                                   empty,
                                   empty};
    qcomtee_result_t service = UINT32_MAX;
    *v = (struct sony_version){0};
    int rc = qcomtee_object_invoke(provider, 0, args, 10, &service);
    if (rc || service)
        rc = -EIO;
    else if (args[5].ubuf.size < 20 || args[5].ubuf.size > sizeof(reply))
        rc = -EPROTO;
    else if (reply[0])
        rc = -EREMOTEIO;
    else if (reply[1] < 1 || reply[1] > 99 || reply[2] > 65535 || reply[3] < 1 || reply[3] > 99 ||
             reply[4] > 65535)
        rc = -EPROTO;
    else
        *v = (struct sony_version){reply[1], reply[2], reply[3], reply[4]};
    explicit_bzero(reply, sizeof reply);
    return rc;
}
