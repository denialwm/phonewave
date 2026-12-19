// SPDX-License-Identifier: LGPL-2.1-or-later
// Phonewave Gatekeeper, Sony QTEE transport. Only the resident provider.
#include "version.h"
#include <linux/tee.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
static int call_object(struct qcomtee_object *handle, uint32_t op, struct qcomtee_param *args,
                       int n, struct qcomtee_object **out) {
    qcomtee_result_t result = UINT32_MAX;
    if (!handle || qcomtee_object_invoke(handle, op, args, n, &result) || result ||
        !args[n - 1].object)
        return -EIO;
    *out = args[n - 1].object;
    return 0;
}
static int sony_open(struct gatekeeper_backend *b) {
    uint8_t identity[] = {0xa2, 1,   0,   3,   0x71, 'g', 'a', 't', 'e', 'k', 'e',
                          'e',  'p', 'e', 'r', '-',  'w', 'o', 'r', 'k', 'e', 'r'};
    uint32_t loader = 122, arch = 0;
    char name[] = "keymaster64";
    const struct qcomtee_param obj = {.attr = QCOMTEE_OBJREF_OUTPUT};
    struct qcomtee_param reg[] = {{.attr = QCOMTEE_UBUF_INPUT, .ubuf = {identity, sizeof identity}},
                                  obj};
    struct qcomtee_param get[] = {{.attr = QCOMTEE_UBUF_INPUT, .ubuf = {&loader, 4}}, obj};
    struct qcomtee_param find[] = {{.attr = QCOMTEE_UBUF_INPUT, .ubuf = {name, sizeof name - 1}},
                                   {.attr = QCOMTEE_UBUF_OUTPUT, .ubuf = {&arch, 4}},
                                   obj};
    struct tee_ioctl_version_data v = {0};
    int fd = open("/dev/tee0", O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0)
        return -ENODEV;
    int ok = !ioctl(fd, TEE_IOC_VERSION, &v) && v.impl_id == TEE_IMPL_ID_QTEE &&
             (v.gen_caps & TEE_GEN_CAP_OBJREF);
    close(fd);
    if (!ok)
        return -EPROTONOSUPPORT;
    b->root = qcomtee_object_root_init("/dev/tee0", ioctl, NULL, NULL);
    if (call_object(b->root, 1, reg, 2, &b->env) || call_object(b->env, 0, get, 2, &b->loader) ||
        call_object(b->loader, 2, find, 3, &b->app) || arch != 2)
        return -ENODEV;
    struct sony_version version;
    if (sony_version_check(b->app, &version) || version.api_major != 4 || version.api_minor != 1 ||
        version.ta_major != 4 || version.ta_minor != 1012)
        return -EPROTONOSUPPORT;
    return 0;
}
void gatekeeper_backend_close(struct gatekeeper_backend *b) {
    if (!b)
        return;
    if (b->app)
        qcomtee_object_refs_dec(b->app);
    if (b->loader)
        qcomtee_object_refs_dec(b->loader);
    if (b->env)
        qcomtee_object_refs_dec(b->env);
    if (b->root)
        qcomtee_object_refs_dec(b->root);
    free(b);
}
int gatekeeper_backend_open(struct gatekeeper_backend **out) {
    if (!out)
        return -EINVAL;
    *out = NULL;
    if (getuid() || geteuid() || mlockall(MCL_CURRENT | MCL_FUTURE))
        return -EPERM;
    struct gatekeeper_backend *b = calloc(1, sizeof(*b));
    if (!b)
        return -ENOMEM;
    int err = sony_open(b);
    if (err) {
        gatekeeper_backend_close(b);
        return err;
    }
    b->exchange = sony_exchange;
    *out = b;
    return 0;
}
