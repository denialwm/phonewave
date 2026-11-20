// SPDX-License-Identifier: Apache-2.0
/* trusty-storage: serves Trusty's secure storage its files and the UFS RPMB,
 * the job of the Android Open Source Project's storageproxyd
 * (system/core/trusty/storage/proxy, Apache License 2.0), whose protocol
 * handling this follows. Without it Trusty's storage service does not start,
 * and neither does anything that needs it, such as loading trusted apps.
 *
 * Read-only unless --write: RPMB counter and authenticated reads, and file
 * reads. RPMB key programming is never sent. */
#define _GNU_SOURCE
#include "policy.h"
#include "storage-proto.h"
#include <errno.h>
#include <stddef.h>
#include <fcntl.h>
#include <getopt.h>
#include <linux/bsg.h>
#include <linux/fs.h>
#include <scsi/sg.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <unistd.h>

#define TIPC_IOC_CONNECT _IOW('r', 0x80, char *)
#define MSG_MAX 4096
#define READ_MAX 4096
#define HANDLES 64
#define SCSI_TIMEOUT_MS 20000
#define MAX_FILE_SIZE 0x10000000000ULL

static bool read_only = true, verbose;
static int tipc = -1, rpmb = -1, roots[4] = {-1, -1, -1, -1};
static struct handle { int fd; bool dirty; } handles[HANDLES];
static uint8_t req_buf[MSG_MAX + 1];
static uint8_t out_buf[READ_MAX];

static void say(const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    vfprintf(stderr, fmt, ap);
    va_end(ap);
    fputc('\n', stderr);
}

static int respond(struct storage_msg *msg, const void *out, size_t n)
{
    struct iovec iov[2] = {{msg, sizeof(*msg)}, {(void *)out, n}};

    msg->cmd |= STORAGE_RESP_BIT;
    if (writev(tipc, iov, out && n ? 2 : 1) < 0) {
        say("respond %#x: %s", msg->cmd, strerror(errno));
        return -1;
    }
    return 0;
}

static int fail(struct storage_msg *msg, int err)
{
    msg->result = err;
    return respond(msg, NULL, 0);
}

static int errno_err(int e)
{
    switch (e) {
    case 0: return STORAGE_NO_ERROR;
    case EBADF: case EINVAL: case ENOTDIR: case EISDIR: case ENAMETOOLONG:
        return STORAGE_ERR_NOT_VALID;
    case ENOENT: return STORAGE_ERR_NOT_FOUND;
    case EEXIST: return STORAGE_ERR_EXIST;
    case EPERM: case EACCES: case EROFS: return STORAGE_ERR_ACCESS;
    default: return STORAGE_ERR_GENERIC;
    }
}

static struct handle *lookup(uint32_t h)
{
    return h < HANDLES && handles[h].fd >= 0 ? &handles[h] : NULL;
}

static int sync_dirty(void)
{
    for (int i = 0; i < HANDLES; i++)
        if (handles[i].fd >= 0 && handles[i].dirty) {
            if (fdatasync(handles[i].fd) < 0)
                return -1;
            handles[i].dirty = false;
        }
    return 0;
}

/* --- files ------------------------------------------------------------ */

/* alternate/ is storageproxyd's directory for a second data set (Android
 * uses it while a GSI runs); it is made on its first file. */
static int name_at(const char *name, const char **leaf, bool create)
{
    enum storage_root r = storage_name(name, leaf);

    if (r == ROOT_ALTERNATE && roots[r] < 0 && roots[ROOT_DATA] >= 0) {
        if (create && !read_only && mkdirat(roots[ROOT_DATA], "alternate", 0700) == 0)
            fsync(roots[ROOT_DATA]);
        roots[r] = openat(roots[ROOT_DATA], "alternate",
                          O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    }
    return r == ROOT_INVALID || roots[r] < 0 ? -1 : roots[r];
}

static int file_open(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_open_req *r = (const void *)req;
    const char *name = (const char *)req + sizeof(*r), *leaf;
    struct storage_file_open_resp resp;
    int dir, fd, slot, err;

    if (len < sizeof(*r) || strlen(name) != len - sizeof(*r))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    if (storage_name(name, &leaf) == ROOT_INVALID) {
        say("open \"%s\": name refused", name);
        return fail(msg, STORAGE_ERR_NOT_VALID);
    }
    dir = name_at(name, &leaf, r->flags & (STORAGE_FILE_OPEN_CREATE |
                                           STORAGE_FILE_OPEN_CREATE_EXCLUSIVE));
    if (dir < 0) {
        say("open \"%s\": no such directory%s", name, read_only ? " (read-only)" : "");
        return fail(msg, read_only ? STORAGE_ERR_ACCESS : STORAGE_ERR_NOT_FOUND);
    }
    err = open_policy(r->flags, read_only);
    if (err) {
        say("open \"%s\" flags %#x refused (read-only)", name, r->flags);
        return fail(msg, err);
    }
    for (slot = 0; slot < HANDLES && handles[slot].fd >= 0; slot++)
        ;
    if (slot == HANDLES)
        return fail(msg, STORAGE_ERR_GENERIC);

    int base = (read_only ? O_RDONLY : O_RDWR) | O_CLOEXEC | O_NOFOLLOW;
    if (r->flags & STORAGE_FILE_OPEN_TRUNCATE)
        base |= O_TRUNC;
    if (r->flags & STORAGE_FILE_OPEN_CREATE_EXCLUSIVE)
        fd = openat(dir, leaf, base | O_CREAT | O_EXCL, 0600);
    else {
        fd = openat(dir, leaf, base);
        if (fd < 0 && errno == ENOENT && r->flags & STORAGE_FILE_OPEN_CREATE) {
            if (read_only) {
                say("open \"%s\": would create (read-only)", name);
                return fail(msg, STORAGE_ERR_ACCESS);
            }
            fd = openat(dir, leaf, base | O_CREAT, 0600);
        }
    }
    if (fd < 0) {
        err = errno;
        say("open \"%s\" flags %#x: %s", name, r->flags, strerror(err));
        return fail(msg, errno_err(err));
    }
    if (!read_only && r->flags & (STORAGE_FILE_OPEN_CREATE |
                                  STORAGE_FILE_OPEN_CREATE_EXCLUSIVE))
        fsync(dir);
    handles[slot] = (struct handle){fd, false};
    resp.handle = slot;
    say("open \"%s\" flags %#x -> %d", name, r->flags, slot);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, &resp, sizeof(resp));
}

static int file_delete(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const char *name = (const char *)req + sizeof(struct storage_file_delete_req), *leaf;
    int dir;

    if (len < sizeof(struct storage_file_delete_req) ||
        strlen(name) != len - sizeof(struct storage_file_delete_req))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    dir = name_at(name, &leaf, false);
    if (dir < 0)
        return fail(msg, storage_name(name, &leaf) == ROOT_INVALID ?
                         STORAGE_ERR_NOT_VALID : STORAGE_ERR_NOT_FOUND);
    if (read_only) {
        say("delete \"%s\" refused (read-only)", name);
        return fail(msg, STORAGE_ERR_ACCESS);
    }
    if (unlinkat(dir, leaf, 0) < 0) {
        int err = errno;
        say("delete \"%s\": %s", name, strerror(err));
        return fail(msg, errno_err(err));
    }
    fsync(dir);
    say("delete \"%s\"", name);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, NULL, 0);
}

static int file_close(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_close_req *r = (const void *)req;
    struct handle *h;

    if (len != sizeof(*r) || !(h = lookup(r->handle)))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    if (h->dirty && fdatasync(h->fd) < 0)
        say("close %u: sync: %s", r->handle, strerror(errno));
    close(h->fd);
    h->fd = -1;
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, NULL, 0);
}

static int file_read(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_read_req *r = (const void *)req;
    struct handle *h;
    size_t got = 0;

    if (len != sizeof(*r) || r->size > READ_MAX || !(h = lookup(r->handle)))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    while (got < r->size) {
        ssize_t n = pread(h->fd, out_buf + got, r->size - got, r->offset + got);
        if (n < 0 && errno == EINTR)
            continue;
        if (n < 0)
            return fail(msg, errno_err(errno));
        if (!n)
            break;
        got += n;
    }
    if (verbose)
        say("read %u @%llu: %zu", r->handle, (unsigned long long)r->offset, got);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, out_buf, got);
}

static int file_write(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_write_req *r = (const void *)req;
    const uint8_t *data = req + sizeof(*r);
    size_t n = len - sizeof(*r), put = 0;
    struct handle *h;

    if (len < sizeof(*r) || !(h = lookup(r->handle)))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    if (read_only) {
        say("write %u refused (read-only)", r->handle);
        return fail(msg, STORAGE_ERR_ACCESS);
    }
    while (put < n) {
        ssize_t w = pwrite(h->fd, data + put, n - put, r->offset + put);
        if (w < 0 && errno == EINTR)
            continue;
        if (w < 0)
            return fail(msg, errno_err(errno));
        put += w;
    }
    h->dirty = true;
    if (msg->flags & STORAGE_MSG_FLAG_POST_COMMIT && sync_dirty() < 0)
        return fail(msg, STORAGE_ERR_SYNC_FAILURE);
    if (verbose)
        say("write %u @%llu: %zu", r->handle, (unsigned long long)r->offset, n);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, NULL, 0);
}

static int file_get_size(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_get_size_req *r = (const void *)req;
    struct storage_file_get_size_resp resp;
    struct handle *h;
    struct stat st;

    if (len != sizeof(*r) || !(h = lookup(r->handle)))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    if (fstat(h->fd, &st) < 0)
        return fail(msg, errno_err(errno));
    resp.size = st.st_size;
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, &resp, sizeof(resp));
}

static int file_set_size(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_set_size_req *r = (const void *)req;
    struct handle *h;

    if (len != sizeof(*r) || !(h = lookup(r->handle)))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    if (read_only) {
        say("set size %u to %llu refused (read-only)", r->handle,
            (unsigned long long)r->size);
        return fail(msg, STORAGE_ERR_ACCESS);
    }
    if (ftruncate(h->fd, r->size) < 0)
        return fail(msg, errno_err(errno));
    h->dirty = true;
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, NULL, 0);
}

static int file_get_max_size(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_file_get_max_size_req *r = (const void *)req;
    struct storage_file_get_max_size_resp resp = {MAX_FILE_SIZE};

    if (len != sizeof(*r) || !lookup(r->handle))
        return fail(msg, STORAGE_ERR_NOT_VALID);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, &resp, sizeof(resp));
}

/* --- RPMB ------------------------------------------------------------- */

/* SECURITY PROTOCOL IN (A2h) / OUT (B5h), protocol ECh, RPMB region 0
 * (JESD220, after storageproxyd's sec_proto_cdb). */
static int sec_proto(bool out, void *buf, uint32_t n, int retries)
{
    uint8_t cdb[12] = {out ? 0xB5 : 0xA2, 0xEC, 0x00, 0x01, 0, 0,
                       n >> 24, n >> 16, n >> 8, n, 0, 0};
    uint8_t sense[32];

    for (;;) {
        struct sg_io_v4 io = {
            .guard = 'Q',
            .protocol = BSG_PROTOCOL_SCSI,
            .subprotocol = BSG_SUB_PROTOCOL_SCSI_CMD,
            .request_len = sizeof(cdb),
            .request = (uintptr_t)cdb,
            .max_response_len = sizeof(sense),
            .response = (uintptr_t)sense,
            .timeout = SCSI_TIMEOUT_MS,
        };
        if (out) {
            io.dout_xfer_len = n;
            io.dout_xferp = (uintptr_t)buf;
        } else {
            io.din_xfer_len = n;
            io.din_xferp = (uintptr_t)buf;
        }
        if (ioctl(rpmb, SG_IO, &io) < 0) {
            say("rpmb %s: SG_IO: %s", out ? "out" : "in", strerror(errno));
            return -1;
        }
        if (!io.device_status && !io.transport_status && !io.driver_status)
            return 0;
        /* UFS reports one UNIT ATTENTION (power on or reset, ASC 29h)
         * after boot; a request write may be repeated then, a request that
         * follows a data write may not, its answer would be lost. */
        unsigned code = io.response_len ? sense[0] & 0x7f : 0, key, asc;
        if (code < 0x70 || code > 0x73) {
            say("rpmb %s: status %#x/%#x/%#x, no sense", out ? "out" : "in",
                io.device_status, io.transport_status, io.driver_status);
            return -1;
        }
        if (code >= 0x72) {
            key = io.response_len > 1 ? sense[1] & 0xf : 0;
            asc = io.response_len > 2 ? sense[2] : 0;
        } else {
            key = io.response_len > 2 ? sense[2] & 0xf : 0;
            asc = io.response_len > 12 ? sense[12] : 0;
        }
        if (key == 0 || key == 0xf)
            return 0;
        if (!(key == 6 && asc == 0x29 && retries-- > 0)) {
            say("rpmb %s: sense key %#x asc %#x", out ? "out" : "in", key, asc);
            break;
        }
        say("rpmb: unit attention, retrying");
    }
    say("rpmb %s: SCSI failure", out ? "out" : "in");
    return -1;
}

static int rpmb_send(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    const struct storage_rpmb_send_req *r = (const void *)req;
    const uint8_t *payload = req + sizeof(*r);
    char why[96] = "";
    int err;

    if (len < sizeof(*r) ||
        len != sizeof(*r) + (size_t)r->reliable_write_size + r->write_size)
        return fail(msg, STORAGE_ERR_NOT_VALID);
    err = rpmb_policy(payload, r->reliable_write_size, r->write_size,
                      r->read_size, READ_MAX, read_only, why, sizeof(why));
    if (err) {
        say("rpmb: %s", why);
        return fail(msg, err);
    }
    if (verbose || r->reliable_write_size)
        say("rpmb: reliable %u write %u read %u, first request type %#06x",
            r->reliable_write_size, r->write_size, r->read_size,
            rpmb_frame_type(payload + r->reliable_write_size));
    /* Retries as storageproxyd: a data write once; a request three times,
     * unless it asks for a data write's result; a read never. */
    if (r->reliable_write_size &&
        sec_proto(true, (void *)payload, r->reliable_write_size, 1) < 0)
        return fail(msg, STORAGE_ERR_GENERIC);
    if (r->write_size &&
        sec_proto(true, (void *)(payload + r->reliable_write_size), r->write_size,
                  r->reliable_write_size ? 0 : 3) < 0)
        return fail(msg, STORAGE_ERR_GENERIC);
    if (r->read_size && sec_proto(false, out_buf, r->read_size, 0) < 0)
        return fail(msg, STORAGE_ERR_GENERIC);
    msg->result = STORAGE_NO_ERROR;
    return respond(msg, out_buf, r->read_size);
}

/* --- loop ------------------------------------------------------------- */

static int handle(struct storage_msg *msg, const uint8_t *req, size_t len)
{
    if (msg->flags & STORAGE_MSG_FLAG_POST_COMMIT &&
        msg->cmd != STORAGE_RPMB_SEND && msg->cmd != STORAGE_FILE_WRITE)
        return fail(msg, STORAGE_ERR_UNIMPLEMENTED);
    if (msg->flags & STORAGE_MSG_FLAG_PRE_COMMIT && sync_dirty() < 0)
        return fail(msg, STORAGE_ERR_SYNC_FAILURE);

    switch (msg->cmd) {
    case STORAGE_FILE_DELETE: return file_delete(msg, req, len);
    case STORAGE_FILE_OPEN: return file_open(msg, req, len);
    case STORAGE_FILE_CLOSE: return file_close(msg, req, len);
    case STORAGE_FILE_READ: return file_read(msg, req, len);
    case STORAGE_FILE_WRITE: return file_write(msg, req, len);
    case STORAGE_FILE_GET_SIZE: return file_get_size(msg, req, len);
    case STORAGE_FILE_SET_SIZE: return file_set_size(msg, req, len);
    case STORAGE_FILE_GET_MAX_SIZE: return file_get_max_size(msg, req, len);
    case STORAGE_RPMB_SEND: return rpmb_send(msg, req, len);
    default:
        say("unhandled command %#x", msg->cmd);
        return fail(msg, STORAGE_ERR_UNIMPLEMENTED);
    }
}

/* Tells systemd the proxy serves Trusty (Type=notify), so trusted apps load
 * only after their storage is there: a load that starts first never ends. */
static void notify_ready(void)
{
    const char *path = getenv("NOTIFY_SOCKET");
    struct sockaddr_un sa = {.sun_family = AF_UNIX};
    size_t n;
    int fd;

    if (!path || (path[0] != '/' && path[0] != '@') ||
        (n = strlen(path)) >= sizeof(sa.sun_path))
        return;
    memcpy(sa.sun_path, path, n);
    if (sa.sun_path[0] == '@')
        sa.sun_path[0] = 0;
    fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return;
    if (sendto(fd, "READY=1", 7, 0, (struct sockaddr *)&sa,
               offsetof(struct sockaddr_un, sun_path) + n) < 0)
        say("notify: %s", strerror(errno));
    close(fd);
}

static int open_root(const char *path)
{
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (fd < 0)
        say("%s: %s", path, strerror(errno));
    return fd;
}

static void usage(void)
{
    say("usage: trusty-storage --data DIR [--persist DIR] [--rpmb BSG]\n"
        "                      [--trusty DEV] [--write] [--verbose]");
    exit(2);
}

int main(int argc, char **argv)
{
    static const struct option opts[] = {
        {"data", required_argument, NULL, 'p'},
        {"persist", required_argument, NULL, 'P'},
        {"rpmb", required_argument, NULL, 'r'},
        {"trusty", required_argument, NULL, 'd'},
        {"write", no_argument, NULL, 'w'},
        {"verbose", no_argument, NULL, 'v'},
        {0}};
    const char *data = NULL, *persist = NULL;
    const char *rpmb_dev = "/dev/bsg/0:0:0:49476", *trusty = "/dev/trusty-ipc-dev0";
    int c;

    while ((c = getopt_long(argc, argv, "p:P:r:d:wv", opts, NULL)) != -1) {
        switch (c) {
        case 'p': data = optarg; break;
        case 'P': persist = optarg; break;
        case 'r': rpmb_dev = optarg; break;
        case 'd': trusty = optarg; break;
        case 'w': read_only = false; break;
        case 'v': verbose = true; break;
        default: usage();
        }
    }
    if (!data || optind != argc)
        usage();
    setvbuf(stderr, NULL, _IOLBF, 0);
    umask(077);
    for (int i = 0; i < HANDLES; i++)
        handles[i].fd = -1;

    if ((roots[ROOT_DATA] = open_root(data)) < 0 ||
        (persist && (roots[ROOT_PERSIST] = open_root(persist)) < 0))
        return 1;
    struct stat st;
    rpmb = open(rpmb_dev, O_RDWR | O_CLOEXEC);
    if (rpmb < 0 || fstat(rpmb, &st) < 0 || !S_ISCHR(st.st_mode)) {
        say("%s: not an RPMB bsg device", rpmb_dev);
        return 1;
    }
    tipc = open(trusty, O_RDWR | O_CLOEXEC);
    if (tipc < 0) {
        say("%s: %s", trusty, strerror(errno));
        return 1;
    }
    char port[] = STORAGE_DISK_PROXY_PORT;
    if (ioctl(tipc, TIPC_IOC_CONNECT, port) < 0) {
        say("connect %s: %s", port, strerror(errno));
        return 1;
    }
    say("serving %s (%s), data %s, persist %s", port,
        read_only ? "read-only" : "read-write", data, persist ? persist : "none");
    notify_ready();

    for (;;) {
        struct storage_msg msg;
        struct iovec iov[2] = {{&msg, sizeof(msg)}, {req_buf, MSG_MAX}};
        ssize_t n = readv(tipc, iov, 2);

        if (n < 0 && errno == EINTR)
            continue;
        if (n < (ssize_t)sizeof(msg) || msg.size != (uint32_t)n) {
            say("bad message (%zd bytes): %s", n, n < 0 ? strerror(errno) : "size");
            return 1;
        }
        n -= sizeof(msg);
        req_buf[n] = 0;
        if (handle(&msg, req_buf, n) < 0)
            return 1;
    }
}
