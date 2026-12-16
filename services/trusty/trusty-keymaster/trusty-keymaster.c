// SPDX-License-Identifier: Apache-2.0
/* trusty-keymaster: brings Trusty's Keymaster to the state Android's
 * Keymaster HAL leaves it in at boot, the job of the Android Open Source
 * Project's trusty keymaster HAL (system/core/trusty/keymaster, Apache
 * License 2.0), whose protocol and messages (system/keymaster
 * android_keymaster_messages) this follows:
 *
 * - Configure: the OS version and patch level that keys are bound to;
 * - ConfigureVendorPatchlevel: the vendor patch level;
 * - the shared HMAC agreement, with Keymaster its only participant. Trusty's
 *   Gatekeeper and the other trusted apps take the agreed key from
 *   Keymaster; without it they cannot sign or check auth tokens.
 *
 * trusty-keymaster [OS_VERSION OS_PATCHLEVEL VENDOR_PATCHLEVEL], e.g. 160000
 * 202604 20260405. Without them, the phone's boot image tail names them in
 * trusty-keymaster.conf (os_version=, os_patchlevel=, vendor_patchlevel=).
 * Keys are bound to these: keep them, or raise them only. Nothing here is
 * kept in Trusty; it is needed once each boot. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/utsname.h>
#include <unistd.h>

#include "keymaster-proto.h"

#define TIPC_IOC_CONNECT _IOW('r', 0x80, char *)
#define KEYMASTER_PORT "com.android.trusty.keymaster"
#define REPLY_TIMEOUT_MS 10000

static const char *trusty = "/dev/trusty-ipc-dev0";

/* One request, its reply gathered from every chunk up to the STOP bit. */
static int call(int fd, uint32_t cmd, const uint8_t *body, size_t size,
                uint8_t *reply, size_t *reply_size)
{
    uint8_t request[KM_MAX_MESSAGE];
    uint8_t chunk[KM_MAX_MESSAGE];
    size_t have = 0;

    if (size > sizeof(request) - 4)
        return -EMSGSIZE;
    km_put32(request, cmd);
    memcpy(request + 4, body, size);
    if (write(fd, request, size + 4) != (ssize_t)(size + 4))
        return -errno ?: -EIO;

    for (;;) {
        struct pollfd p = { .fd = fd, .events = POLLIN };
        int n = poll(&p, 1, REPLY_TIMEOUT_MS);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0)
            return n ? -errno : -ETIMEDOUT;
        ssize_t got = read(fd, chunk, sizeof(chunk));
        if (got < 0 && errno == EINTR)
            continue;
        if (got < 4)
            return got < 0 ? -errno : -EPROTO;
        uint32_t header = km_get32(chunk);
        if ((header & ~KM_STOP_BIT) != (cmd | KM_RESP_BIT))
            return -EPROTO;
        if (have + got - 4 > *reply_size)
            return -EMSGSIZE;
        memcpy(reply + have, chunk + 4, got - 4);
        have += got - 4;
        if (header & KM_STOP_BIT)
            break;
    }
    *reply_size = have;
    return 0;
}

/* Sends cmd and checks the reply's keymaster error; 0, -errno, or the
 * keymaster error (negative too) with *km_error set. */
static int step(int fd, const char *name, uint32_t cmd, const uint8_t *body,
                size_t size, uint8_t *reply, size_t *reply_size)
{
    int32_t km_error;
    int ret = call(fd, cmd, body, size, reply, reply_size);

    if (ret) {
        fprintf(stderr, "%s: %s\n", name, strerror(-ret));
        return ret;
    }
    ret = km_reply_error(reply, *reply_size, &km_error);
    if (ret) {
        fprintf(stderr, "%s: malformed reply\n", name);
        return ret;
    }
    if (km_error) {
        fprintf(stderr, "%s: keymaster error %d\n", name, km_error);
        return -EREMOTEIO;
    }
    return 0;
}

static int number(const char *s, uint32_t *v)
{
    char *end;
    unsigned long n;

    errno = 0;
    n = strtoul(s, &end, 10);
    if (errno || !*s || *end || n > UINT32_MAX)
        return -EINVAL;
    *v = n;
    return 0;
}

/* The three numbers from the tail's trusty-keymaster.conf: key=value lines,
 * # comments. */
static int read_conf(uint32_t *os_version, uint32_t *os_patchlevel,
                     uint32_t *vendor_patchlevel)
{
    struct utsname u;
    char path[512], line[256];
    unsigned found = 0;
    FILE *f;

    if (uname(&u))
        return -errno;
    snprintf(path, sizeof(path), "/usr/lib/modules/%s/trusty-keymaster.conf", u.release);
    f = fopen(path, "re");
    if (!f) {
        fprintf(stderr, "%s: %m\n", path);
        return -ENOENT;
    }
    while (fgets(line, sizeof(line), f)) {
        char *key = line, *value, *end;

        line[strcspn(line, "#\n")] = 0;
        key += strspn(key, " \t");
        if (!*key)
            continue;
        value = strchr(key, '=');
        if (!value)
            goto bad;
        for (end = value; end > key && strchr(" \t", end[-1]); end--)
            ;
        *end = 0;
        value++;
        value += strspn(value, " \t");
        value[strcspn(value, " \t")] = 0;
        if (!strcmp(key, "os_version") && !number(value, os_version))
            found |= 1;
        else if (!strcmp(key, "os_patchlevel") && !number(value, os_patchlevel))
            found |= 2;
        else if (!strcmp(key, "vendor_patchlevel") && !number(value, vendor_patchlevel))
            found |= 4;
        else
            goto bad;
    }
    fclose(f);
    if (found == 7)
        return 0;
    fprintf(stderr, "%s: needs os_version, os_patchlevel and vendor_patchlevel\n", path);
    return -EINVAL;
bad:
    fclose(f);
    fprintf(stderr, "%s: not understood: %s\n", path, line);
    return -EINVAL;
}

int main(int argc, char **argv)
{
    uint8_t body[KM_MAX_MESSAGE], reply[KM_MAX_REPLY];
    struct km_version version;
    struct km_hmac_params params;
    uint32_t os_version, os_patchlevel, vendor_patchlevel;
    size_t size, reply_size;
    int fd, ret;

    if (argc == 1) {
        if (read_conf(&os_version, &os_patchlevel, &vendor_patchlevel))
            return 2;
    } else if (argc != 4 || number(argv[1], &os_version) ||
               number(argv[2], &os_patchlevel) || number(argv[3], &vendor_patchlevel)) {
        fprintf(stderr, "usage: trusty-keymaster [OS_VERSION OS_PATCHLEVEL VENDOR_PATCHLEVEL]\n");
        return 2;
    }

    fd = open(trusty, O_RDWR | O_CLOEXEC);
    if (fd < 0 || ioctl(fd, TIPC_IOC_CONNECT, KEYMASTER_PORT) < 0) {
        fprintf(stderr, "%s: %s: %m\n", trusty, KEYMASTER_PORT);
        return 1;
    }

    size = km_get_version2_request(body);
    reply_size = sizeof(reply);
    ret = step(fd, "GetVersion2", KM_GET_VERSION_2, body, size, reply, &reply_size);
    if (!ret && km_get_version2_reply(reply, reply_size, &version))
        ret = -EPROTO;
    if (ret)
        goto out;
    printf("Keymaster %u, %u, messages up to version %u\n",
           version.km_version, version.km_date, version.max_message_version);

    size = km_configure_request(body, os_version, os_patchlevel);
    reply_size = sizeof(reply);
    ret = step(fd, "Configure", KM_CONFIGURE, body, size, reply, &reply_size);
    if (ret)
        goto out;

    size = km_vendor_patchlevel_request(body, vendor_patchlevel);
    reply_size = sizeof(reply);
    ret = step(fd, "ConfigureVendorPatchlevel", KM_CONFIGURE_VENDOR_PATCHLEVEL,
               body, size, reply, &reply_size);
    if (ret)
        goto out;

    reply_size = sizeof(reply);
    ret = step(fd, "GetHmacSharingParameters", KM_GET_HMAC_SHARING_PARAMETERS,
               NULL, 0, reply, &reply_size);
    if (!ret && km_hmac_params_reply(reply, reply_size, &params))
        ret = -EPROTO;
    if (ret)
        goto out;

    size = km_compute_shared_hmac_request(body, sizeof(body), &params);
    reply_size = sizeof(reply);
    ret = size ? step(fd, "ComputeSharedHmac", KM_COMPUTE_SHARED_HMAC,
                      body, size, reply, &reply_size) : -EMSGSIZE;
    if (!ret && km_shared_hmac_reply(reply, reply_size))
        ret = -EPROTO;
    if (!ret)
        printf("Configured (OS %u, patch level %u, vendor %u); shared HMAC key agreed\n",
               os_version, os_patchlevel, vendor_patchlevel);
out:
    close(fd);
    return ret ? 1 : 0;
}
