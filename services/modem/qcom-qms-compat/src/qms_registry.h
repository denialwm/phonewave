// SPDX-License-Identifier: MIT
// A minimal Binder registry for two dedicated, disposable binderfs devices.
// Only the radio uid can publish, only its own local objects are returned.
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <linux/android/binderfs.h>
#include <stdint.h>
struct qentry {
    char name[128];
    unsigned handle, stability;
};
static struct qentry entries[8];
static int qsend(int fd, unsigned cmd, const void *payload)
{
    unsigned char b[128];
    size_t len = _IOC_SIZE(cmd);
    if (len + 4 > sizeof b)
        return -1;
    memcpy(b, &cmd, 4);
    if (len)
        memcpy(b + 4, payload, len);
    struct binder_write_read wr = {.write_buffer = (uintptr_t)b, .write_size = 4 + len};
    int r;
    do
        r = ioctl(fd, BINDER_WRITE_READ, &wr);
    while (r < 0 && errno == EINTR);
    return r < 0 || wr.write_consumed != 4 + len ? -1 : 0;
}
static int qstr(const unsigned char *data, size_t len, size_t *pos, char *out, size_t cap)
{
    unsigned n;
    if (*pos > len || len - *pos < 4)
        return -1;
    memcpy(&n, data + *pos, 4);
    *pos += 4;
    if (n >= cap || !n || (n + 1) * 2 > len - *pos)
        return -1;
    for (unsigned i = 0; i <= n; i++) {
        unsigned v = data[*pos + 2 * i] + 256 * data[*pos + 2 * i + 1];
        if (i == n ? v != 0 : (v < 33 || v > 126))
            return -1;
        out[i] = v;
    }
    *pos = (*pos + (n + 1) * 2 + 3) & ~(size_t)3;
    return *pos > len ? -1 : 0;
}
static int qresponse(int fd, struct binder_transaction_data *tx, int log)
{
    const unsigned char *data = (void *)(uintptr_t)tx->data.ptr.buffer;
    size_t pos = 12, len = tx->data_size;
    unsigned code = tx->code;
    char desc[96], name[128];
    unsigned char reply[64] = {0};
    binder_size_t offset = 4;
    struct binder_transaction_data r = {.data_size = 4, .data.ptr.buffer = (uintptr_t)reply};
    int status = -1;
    if (tx->sender_euid != 1001)
        goto out;
    if (code == 0x5f504e47) {
        status = 0;
        goto out;
    }
    if (qstr(data, len, &pos, desc, sizeof desc) || strcmp(desc, "android.os.IServiceManager") ||
        qstr(data, len, &pos, name, sizeof name))
        goto out;
    struct qentry *s = NULL;
    for (int i = 0; i < 8; i++)
        if (!entries[i].handle || !strcmp(entries[i].name, name)) {
            s = &entries[i];
            break;
        }
    if (!s)
        goto out;
    if (code == 3) {
        binder_size_t off;
        struct flat_binder_object obj;
        if (s->handle || tx->offsets_size != sizeof off)
            goto out;
        memcpy(&off, (void *)(uintptr_t)tx->data.ptr.offsets, sizeof off);
        if (off != pos || len - pos < sizeof obj + 4)
            goto out;
        memcpy(&obj, data + pos, sizeof obj);
        if (obj.hdr.type != BINDER_TYPE_HANDLE || !obj.handle || qsend(fd, BC_ACQUIRE, &obj.handle))
            goto out;
        s->handle = obj.handle;
        strcpy(s->name, name);
        memcpy(&s->stability, data + pos + sizeof obj, 4);
        status = 0;
    } else if (code == 1 || code == 2) {
        struct flat_binder_object obj = {
            .hdr.type = s->handle ? BINDER_TYPE_HANDLE : BINDER_TYPE_BINDER, .handle = s->handle};
        if (s->handle) {
            r.offsets_size = sizeof offset;
            r.data.ptr.offsets = (uintptr_t)&offset;
        }
        memcpy(reply + 4, &obj, sizeof obj);
        memcpy(reply + 4 + sizeof obj, &s->stability, 4);
        r.data_size = 8 + sizeof obj;
        status = 0;
    } else if (code == 7) { // isDeclared, no VINTF manifest in the test ramdisk
        r.data_size = 8;
        status = 0;
    }
out:
    if (code < 100)
        dprintf(log, "%u.%d ", code, status);
    memcpy(reply, &status, 4);
    if (!(tx->flags & TF_ONE_WAY) && qsend(fd, BC_REPLY, &r))
        return -1;
    return qsend(fd, BC_FREE_BUFFER, &tx->data.ptr.buffer);
}
static int qmanager(const char *node, int log)
{
    int fd = open(node, O_RDWR | O_CLOEXEC);
    int zero = 0;
    if (fd < 0)
        return 11;
    if (mmap(NULL, 128 * 1024, PROT_READ, MAP_PRIVATE | MAP_NORESERVE, fd, 0) == MAP_FAILED)
        return 12;
    if (ioctl(fd, BINDER_SET_CONTEXT_MGR, &zero))
        return 13;
    if (qsend(fd, BC_ENTER_LOOPER, NULL))
        return 14;
    dprintf(log, "ok ");
    for (;;) {
        unsigned char buf[4096];
        struct binder_write_read wr = {.read_buffer = (uintptr_t)buf, .read_size = sizeof buf};
        if (ioctl(fd, BINDER_WRITE_READ, &wr) < 0) {
            if (errno == EINTR)
                continue;
            return 15;
        }
        for (size_t i = 0; i < wr.read_consumed;) {
            unsigned op;
            if (wr.read_consumed - i < 4)
                return 16;
            memcpy(&op, buf + i, 4);
            i += 4;
            if (_IOC_SIZE(op) > wr.read_consumed - i)
                return 17;
            if (op == BR_TRANSACTION) {
                struct binder_transaction_data tx;
                memcpy(&tx, buf + i, sizeof tx);
                if (qresponse(fd, &tx, log))
                    return 18;
            } else if (op == BR_ERROR || op == BR_FAILED_REPLY)
                return 19;
            i += _IOC_SIZE(op);
        }
    }
}
