// SPDX-License-Identifier: LGPL-2.1-or-later
// Internal to the Phonewave Gatekeeper codec. No IPC, TA loading or PIN policy.
// The owner supplies an already initialized, borrowed QTEE application object.
static int sony_exchange(struct gatekeeper_backend *backend, const uint8_t *request, size_t size,
                         uint8_t *reply, size_t *reply_size) {
    if (!backend || !backend->app || !request || !reply || !reply_size || size < 5 ||
        size > GATEKEEPER_REQUEST_MAX || *reply_size != QSEECOM_GK_REPLY_CAP)
        return -EINVAL;
    uint32_t cmd = le32_get(request);
    if (cmd != QSEECOM_GK_ENROLL && cmd != QSEECOM_GK_VERIFY)
        return -EPERM;
    size_t cap = *reply_size;
    *reply_size = 0;
    gatekeeper_clear(reply, cap);
    uint8_t *scratch = calloc(1, size);
    if (!scratch)
        return -ENOMEM;
    uint32_t offsets[4] = {0}, arch64 = 1;
    const struct qcomtee_param empty = {.attr = QCOMTEE_OBJREF_INPUT};
    struct qcomtee_param args[] = {{.attr = QCOMTEE_UBUF_INPUT, .ubuf = {(void *)request, size}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {reply, cap}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {offsets, sizeof(offsets)}},
                                   {.attr = QCOMTEE_UBUF_INPUT, .ubuf = {&arch64, sizeof(arch64)}},
                                   {.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {scratch, size}},
                                   {.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {reply, cap}},
                                   empty,
                                   empty,
                                   empty,
                                   empty};
    qcomtee_result_t service = UINT32_MAX;
    int err = qcomtee_object_invoke(backend->app, 0, args, 10, &service);
    gatekeeper_clear(scratch, size);
    free(scratch);
    if (err)
        err = -EIO;
    else if (service)
        err = -EACCES;
    else if (args[4].ubuf.size > size || args[5].ubuf.size > cap || args[5].ubuf.size < 8)
        err = -EPROTO;
    if (err)
        gatekeeper_clear(reply, cap);
    else
        *reply_size = args[5].ubuf.size;
    return err;
}
