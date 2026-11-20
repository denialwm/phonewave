// SPDX-License-Identifier: Apache-2.0
/* trusty-apploader: loads signed trusted apps into Trusty, the job of the
 * Android Open Source Project's trusty_apploader
 * (system/core/trusty/apploader, Apache License 2.0), whose protocol this
 * follows. Trusty checks each package's signature and its own policy; this
 * only hands the package over, in a dma-buf from the system heap.
 *
 * trusty-apploader FILE|DIR...: every regular file given, and every *.app
 * file in a directory given. Exits 1 if any package failed. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/dma-heap.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define TIPC_IOC_CONNECT _IOW('r', 0x80, char *)
#define TIPC_IOC_SEND_MSG _IOW('r', 0x81, struct tipc_send_msg_req)
#define APPLOADER_PORT "com.android.trusty.apploader"
#define MAX_PACKAGE (64u << 20)

struct trusty_shm { int32_t fd; uint32_t transfer; };
struct tipc_send_msg_req { uint64_t iov, shm, iov_cnt, shm_cnt; };

enum { CMD_LOAD = 0, RESP_BIT = 1, TRUSTY_SHARE = 0 };
static const char *const errors[] = {
    "no error", "unknown command", "invalid command", "out of Trusty memory",
    "package verification failed", "loading failed", "already loaded",
    "internal error", "invalid version", "denied by policy",
    "not encrypted as required",
};

static const char *trusty = "/dev/trusty-ipc-dev0";
static const char *heap = "/dev/dma_heap/system";

static int load(const char *path)
{
    int fd = -1, buf = -1, hfd = -1, tipc = -1, ret = 1;
    void *map = MAP_FAILED;
    struct stat st;
    size_t size = 0;

    fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0 || fstat(fd, &st) < 0 || !S_ISREG(st.st_mode) ||
        !st.st_size || st.st_size > MAX_PACKAGE) {
        fprintf(stderr, "%s: not a package\n", path);
        goto out;
    }
    long page = sysconf(_SC_PAGESIZE);
    size = (st.st_size + page - 1) / page * page;

    struct dma_heap_allocation_data alloc = {
        .len = size, .fd_flags = O_RDWR | O_CLOEXEC,
    };
    hfd = open(heap, O_RDWR | O_CLOEXEC);
    if (hfd < 0 || ioctl(hfd, DMA_HEAP_IOCTL_ALLOC, &alloc) < 0) {
        fprintf(stderr, "%s: %s\n", heap, strerror(errno));
        goto out;
    }
    buf = alloc.fd;
    map = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, buf, 0);
    if (map == MAP_FAILED) {
        fprintf(stderr, "%s: mmap: %s\n", path, strerror(errno));
        goto out;
    }
    for (off_t got = 0; got < st.st_size;) {
        ssize_t n = pread(fd, (char *)map + got, st.st_size - got, got);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0) {
            fprintf(stderr, "%s: read: %s\n", path, n ? strerror(errno) : "short");
            goto out;
        }
        got += n;
    }
    munmap(map, size);
    map = MAP_FAILED;

    tipc = open(trusty, O_RDWR | O_CLOEXEC);
    char port[] = APPLOADER_PORT;
    if (tipc < 0 || ioctl(tipc, TIPC_IOC_CONNECT, port) < 0) {
        fprintf(stderr, "%s: %s\n", APPLOADER_PORT, strerror(errno));
        goto out;
    }
    uint32_t hdr = CMD_LOAD;
    uint64_t package_size = st.st_size;
    struct iovec iov[2] = {{&hdr, sizeof(hdr)}, {&package_size, sizeof(package_size)}};
    struct trusty_shm shm = {buf, TRUSTY_SHARE};
    struct tipc_send_msg_req msg = {
        (uintptr_t)iov, (uintptr_t)&shm, 2, 1,
    };
    if (ioctl(tipc, TIPC_IOC_SEND_MSG, &msg) < 0) {
        fprintf(stderr, "%s: send: %s\n", path, strerror(errno));
        goto out;
    }
    uint32_t resp[2];
    ssize_t n = read(tipc, resp, sizeof(resp));
    if (n != sizeof(resp) || resp[0] != (CMD_LOAD | RESP_BIT)) {
        fprintf(stderr, "%s: bad response\n", path);
        goto out;
    }
    if (resp[1] && resp[1] != 6) {
        fprintf(stderr, "%s: %s\n", path,
                resp[1] < sizeof(errors) / sizeof(*errors) ? errors[resp[1]] : "unknown error");
        goto out;
    }
    printf("%s: %s\n", path, resp[1] ? "already loaded" : "loaded");
    ret = 0;
out:
    if (map != MAP_FAILED)
        munmap(map, size);
    if (tipc >= 0)
        close(tipc);
    if (buf >= 0)
        close(buf);
    if (hfd >= 0)
        close(hfd);
    if (fd >= 0)
        close(fd);
    return ret;
}

static int by_name(const struct dirent **a, const struct dirent **b)
{
    return strcmp((*a)->d_name, (*b)->d_name);
}

static int app(const struct dirent *d)
{
    size_t n = strlen(d->d_name);
    return n > 4 && !strcmp(d->d_name + n - 4, ".app");
}

int main(int argc, char **argv)
{
    int failed = 0;

    if (argc < 2) {
        fprintf(stderr, "usage: trusty-apploader FILE|DIR...\n");
        return 2;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    for (int i = 1; i < argc; i++) {
        struct stat st;
        if (stat(argv[i], &st) < 0) {
            fprintf(stderr, "%s: %s\n", argv[i], strerror(errno));
            failed = 1;
        } else if (S_ISDIR(st.st_mode)) {
            struct dirent **list;
            int n = scandir(argv[i], &list, app, by_name);
            for (int j = 0; j < n; j++) {
                char *path;
                if (asprintf(&path, "%s/%s", argv[i], list[j]->d_name) < 0)
                    return 1;
                failed |= load(path);
                free(path);
                free(list[j]);
            }
            if (n < 0)
                failed = 1;
            else
                free(list);
        } else {
            failed |= load(argv[i]);
        }
    }
    return failed;
}
