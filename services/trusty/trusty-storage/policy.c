// SPDX-License-Identifier: Apache-2.0
#include "policy.h"
#include "storage-proto.h"
#include <stdio.h>
#include <string.h>

static int frames(const uint8_t *p, uint32_t size, bool data_part,
                  bool read_only, char *why, size_t why_len)
{
    for (uint32_t off = 0; off < size; off += RPMB_FRAME) {
        unsigned type = rpmb_frame_type(p + off);
        bool ok;

        if (type == RPMB_PROGRAM_KEY)
            ok = false;
        else if (data_part)
            ok = type == RPMB_WRITE_DATA && !read_only;
        else
            ok = type == RPMB_GET_COUNTER || type == RPMB_READ_DATA ||
                 (type == RPMB_RESULT_READ && !read_only);
        if (!ok) {
            snprintf(why, why_len, "%s frame type %#06x refused%s",
                     data_part ? "reliable-write" : "request", type,
                     type == RPMB_PROGRAM_KEY ? " (key programming)" :
                     read_only ? " (read-only)" : "");
            return type == RPMB_PROGRAM_KEY || read_only ?
                   STORAGE_ERR_ACCESS : STORAGE_ERR_NOT_VALID;
        }
    }
    return 0;
}

int rpmb_policy(const uint8_t *payload, uint32_t reliable_write_size,
                uint32_t write_size, uint32_t read_size, size_t read_max,
                bool read_only, char *why, size_t why_len)
{
    if (reliable_write_size % RPMB_FRAME || write_size % RPMB_FRAME ||
        read_size % RPMB_FRAME || read_size > read_max) {
        snprintf(why, why_len, "sizes %u/%u/%u are not whole frames within %zu",
                 reliable_write_size, write_size, read_size, read_max);
        return STORAGE_ERR_NOT_VALID;
    }
    if (!write_size && !reliable_write_size) {
        snprintf(why, why_len, "no request frame");
        return STORAGE_ERR_NOT_VALID;
    }
    int rc = frames(payload, reliable_write_size, true, read_only, why, why_len);
    if (rc)
        return rc;
    return frames(payload + reliable_write_size, write_size, false, read_only,
                  why, why_len);
}

static bool plain(const char *s, size_t n)
{
    if (!n || n > 64 || (n == 1 && s[0] == '.') ||
        (n == 2 && s[0] == '.' && s[1] == '.'))
        return false;
    for (size_t i = 0; i < n; i++) {
        char c = s[i];
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
              (c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-'))
            return false;
    }
    return true;
}

enum storage_root storage_name(const char *name, const char **leaf)
{
    const char *slash = strchr(name, '/');

    if (!slash) {
        *leaf = name;
        return plain(name, strlen(name)) ? ROOT_DATA : ROOT_INVALID;
    }
    enum storage_root root;
    if ((size_t)(slash - name) == 7 && !strncmp(name, "persist", 7))
        root = ROOT_PERSIST;
    else if ((size_t)(slash - name) == 9 && !strncmp(name, "alternate", 9))
        root = ROOT_ALTERNATE;
    else
        return ROOT_INVALID;
    *leaf = slash + 1;
    return plain(*leaf, strlen(*leaf)) ? root : ROOT_INVALID;
}

int open_policy(uint32_t flags, bool read_only)
{
    if (flags & ~STORAGE_FILE_OPEN_MASK)
        return STORAGE_ERR_NOT_VALID;
    /* Read-only, CREATE alone still opens an existing file; the daemon
     * refuses it only when the file is missing. */
    if (read_only && flags & (STORAGE_FILE_OPEN_CREATE_EXCLUSIVE |
                              STORAGE_FILE_OPEN_TRUNCATE))
        return STORAGE_ERR_ACCESS;
    return 0;
}
