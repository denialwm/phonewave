// SPDX-License-Identifier: Apache-2.0
#include "../policy.h"
#include "../storage-proto.h"
#include <stdio.h>
#include <string.h>

static int failures;
#define CHECK(cond) do { if (!(cond)) { \
    fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #cond); failures++; } } while (0)

static uint8_t buf[4 * RPMB_FRAME];

static void frame(int i, unsigned type)
{
    memset(buf + i * RPMB_FRAME, 0xa5, RPMB_FRAME);
    buf[i * RPMB_FRAME + RPMB_FRAME - 2] = type >> 8;
    buf[i * RPMB_FRAME + RPMB_FRAME - 1] = type;
}

static int pol(uint32_t rel, uint32_t wr, uint32_t rd, int ro)
{
    char why[96];
    return rpmb_policy(buf, rel, wr, rd, 4096, ro, why, sizeof(why));
}

int main(void)
{
    const char *leaf;

    /* Reads pass in both modes. */
    frame(0, RPMB_GET_COUNTER);
    CHECK(pol(0, 512, 512, 1) == 0);
    CHECK(pol(0, 512, 512, 0) == 0);
    frame(0, RPMB_READ_DATA);
    CHECK(pol(0, 512, 2048, 1) == 0);

    /* Key programming never passes, in either part or mode. */
    frame(0, RPMB_PROGRAM_KEY); frame(1, RPMB_RESULT_READ);
    CHECK(pol(512, 512, 512, 0) == STORAGE_ERR_ACCESS);
    CHECK(pol(512, 512, 512, 1) == STORAGE_ERR_ACCESS);
    frame(0, RPMB_PROGRAM_KEY);
    CHECK(pol(0, 512, 512, 0) == STORAGE_ERR_ACCESS);

    /* An authenticated write passes only read-write, and only as data. */
    frame(0, RPMB_WRITE_DATA); frame(1, RPMB_RESULT_READ);
    CHECK(pol(512, 512, 512, 0) == 0);
    CHECK(pol(512, 512, 512, 1) == STORAGE_ERR_ACCESS);
    frame(0, RPMB_WRITE_DATA);
    CHECK(pol(0, 512, 512, 0) == STORAGE_ERR_NOT_VALID);
    /* A key frame hidden after a write frame is still found. */
    frame(0, RPMB_WRITE_DATA); frame(1, RPMB_PROGRAM_KEY); frame(2, RPMB_RESULT_READ);
    CHECK(pol(1024, 512, 512, 0) == STORAGE_ERR_ACCESS);
    /* A result read alone is a request read-write, refused read-only. */
    frame(0, RPMB_RESULT_READ);
    CHECK(pol(0, 512, 512, 0) == 0);
    CHECK(pol(0, 512, 512, 1) == STORAGE_ERR_ACCESS);

    /* Sizes: whole frames, within the read buffer, at least one request. */
    frame(0, RPMB_GET_COUNTER);
    CHECK(pol(0, 511, 512, 1) == STORAGE_ERR_NOT_VALID);
    CHECK(pol(0, 512, 8192, 1) == STORAGE_ERR_NOT_VALID);
    CHECK(pol(0, 0, 512, 1) == STORAGE_ERR_NOT_VALID);

    /* Names: one plain component, at the root or under persist/. */
    CHECK(storage_name("0", &leaf) == ROOT_DATA && !strcmp(leaf, "0"));
    CHECK(storage_name("persist/0", &leaf) == ROOT_PERSIST && !strcmp(leaf, "0"));
    CHECK(storage_name("persist/nsp", &leaf) == ROOT_PERSIST);
    CHECK(storage_name("..", &leaf) == ROOT_INVALID);
    CHECK(storage_name("persist/..", &leaf) == ROOT_INVALID);
    CHECK(storage_name("persist/a/b", &leaf) == ROOT_INVALID);
    CHECK(storage_name("alternate/0", &leaf) == ROOT_ALTERNATE && !strcmp(leaf, "0"));
    CHECK(storage_name("alternate/../0", &leaf) == ROOT_INVALID);
    CHECK(storage_name("other/0", &leaf) == ROOT_INVALID);
    CHECK(storage_name("/etc/passwd", &leaf) == ROOT_INVALID);
    CHECK(storage_name("", &leaf) == ROOT_INVALID);
    CHECK(storage_name("persist/", &leaf) == ROOT_INVALID);
    CHECK(storage_name("a b", &leaf) == ROOT_INVALID);

    /* Opens: read-only refuses truncation and exclusive creation. */
    CHECK(open_policy(0, 1) == 0);
    CHECK(open_policy(STORAGE_FILE_OPEN_CREATE, 1) == 0);
    CHECK(open_policy(STORAGE_FILE_OPEN_TRUNCATE, 1) == STORAGE_ERR_ACCESS);
    CHECK(open_policy(STORAGE_FILE_OPEN_CREATE | STORAGE_FILE_OPEN_CREATE_EXCLUSIVE, 1)
          == STORAGE_ERR_ACCESS);
    CHECK(open_policy(STORAGE_FILE_OPEN_TRUNCATE, 0) == 0);
    CHECK(open_policy(8, 0) == STORAGE_ERR_NOT_VALID);

    if (failures)
        return 1;
    puts("policy: ok");
    return 0;
}
