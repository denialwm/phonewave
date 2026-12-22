// SPDX-License-Identifier: LGPL-2.1-or-later
/* Host tests for the file service. Run: cc -std=gnu11 -D_GNU_SOURCE
 * -Wall -Wextra -Werror -I../uff/include -o /tmp/test-files
 * test-files.c fpc-files.c && /tmp/test-files */
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "fpc-files.h"

static char dir[] = "/tmp/fpc-files-XXXXXX";
static struct fpc_files f;
static uint8_t req[8 + 20480], reply[8 + 20480];

static uint32_t cmd_of(const uint8_t *r) { uint32_t c; memcpy(&c, r + 8, 4); return c; }
static int32_t ret_of(const uint8_t *r) { int32_t v; memcpy(&v, r + 12, 4); return v; }

static size_t call(uint32_t cmd, const void *tail, size_t tail_len)
{
	memset(req, 0, sizeof(req));
	memcpy(req + 8, &cmd, sizeof(cmd));
	if (tail_len)
		memcpy(req + 12, tail, tail_len);
	return fpc_files_handle(&f, req + 8, 4 + tail_len, reply + 8, sizeof(reply) - 8);
}

int main(void)
{
	char path[300], path2[300];
	int32_t tfd;
	ssize_t n;

	if (!mkdtemp(dir)) return 2;
	memset(&f, 0, sizeof(f));
	snprintf(f.root, sizeof(f.root), "%s/data", dir);
	mkdir(f.root, 0700);
	for (int i = 0; i < FPC_FS_MAX_FDS; i++)
		f.fds[i] = -1;

	/* Open a missing file: -1, and get-errno carries ENOENT. */
	snprintf(path, sizeof(path), "%s/missing.db", "");
	call(FS_OPEN, path, strlen(path) + 1);
	assert(ret_of(reply) == -1);
	call(FS_GETERRNO, NULL, 0);
	assert(ret_of(reply) == ENOENT);

	/* Create, write, read back, close. */
	snprintf(path, sizeof(path), "fpc/0/user.db");
	{
		uint8_t open_req[300];
		memset(open_req, 0, sizeof(open_req));
		memcpy(open_req, path, strlen(path) + 1);
		memcpy(open_req + FPC_FS_NAME, &(int32_t){O_RDWR | O_CREAT}, 4);
		memset(req, 0, sizeof(req));
		memcpy(req + 8, &(uint32_t){FS_OPEN}, 4);
		memcpy(req + 12, open_req, 4 + FPC_FS_NAME + 4);
		fpc_files_handle(&f, req + 8, 4 + FPC_FS_NAME + 4, reply + 8, sizeof(reply) - 8);
	}
	assert(cmd_of(reply) == FS_OPEN && ret_of(reply) == 3);
	tfd = ret_of(reply);

	memset(req, 0, sizeof(req));
	memcpy(req + 8, &(uint32_t){FS_WRITE}, 4);
	memcpy(req + 12, &(int32_t){tfd}, 4);
	memcpy(req + 16, "template", 8);
	memcpy(req + 16 + FPC_FS_DATA, &(uint32_t){8}, 4);
	fpc_files_handle(&f, req + 8, 8 + FPC_FS_DATA + 4, reply + 8, sizeof(reply) - 8);
	assert(ret_of(reply) == 8);

	/* The TA owns the file offset: seek back before reading. */
	memset(req, 0, sizeof(req));
	memcpy(req + 8, &(uint32_t){FS_LSEEK}, 4);
	memcpy(req + 12, &(int32_t){tfd}, 4);
	memcpy(req + 16, &(int32_t){0}, 4);
	memcpy(req + 20, &(int32_t){SEEK_SET}, 4);
	fpc_files_handle(&f, req + 8, 16, reply + 8, sizeof(reply) - 8);
	assert(ret_of(reply) == 0);

	memset(req, 0, sizeof(req));
	memcpy(req + 8, &(uint32_t){FS_READ}, 4);
	memcpy(req + 12, &(int32_t){tfd}, 4);
	memcpy(req + 16, &(uint32_t){64}, 4);
	{
		size_t len = fpc_files_handle(&f, req + 8, 12, reply + 8, sizeof(reply) - 8);
		assert(len == 4 + FPC_FS_DATA + 4);
		memcpy(&n, reply + 8 + 4 + FPC_FS_DATA, sizeof(n));
		assert(n == 8);
		assert(!memcmp(reply + 12, "template", 8));
	}

	memset(req, 0, sizeof(req));
	memcpy(req + 8, &(uint32_t){FS_CLOSE}, 4);
	memcpy(req + 12, &(int32_t){tfd}, 4);
	fpc_files_handle(&f, req + 8, 8, reply + 8, sizeof(reply) - 8);
	assert(ret_of(reply) == 0);

	/* Opens are bounded by the table and a closed slot is reused. */
	{
		int32_t opened[FPC_FS_MAX_FDS];
		int k = 0;

		for (;;) {
			uint8_t open_req[300] = { 0 };

			memcpy(open_req, path, strlen(path) + 1);
			memcpy(open_req + FPC_FS_NAME, &(int32_t){O_RDONLY}, 4);
			memset(req, 0, sizeof(req));
			memcpy(req + 8, &(uint32_t){FS_OPEN}, 4);
			memcpy(req + 12, open_req, 4 + FPC_FS_NAME + 4);
			fpc_files_handle(&f, req + 8, 4 + FPC_FS_NAME + 4, reply + 8,
					 sizeof(reply) - 8);
			if (ret_of(reply) < 0)
				break;
			assert(k < FPC_FS_MAX_FDS - 3);
			opened[k++] = ret_of(reply);
		}
		assert(k == FPC_FS_MAX_FDS - 3);
		call(FS_GETERRNO, NULL, 0);
		assert(ret_of(reply) == EMFILE);

		memset(req, 0, sizeof(req));
		memcpy(req + 8, &(uint32_t){FS_CLOSE}, 4);
		memcpy(req + 12, &opened[4], 4);
		fpc_files_handle(&f, req + 8, 8, reply + 8, sizeof(reply) - 8);
		assert(ret_of(reply) == 0);
		{
			uint8_t open_req[300] = { 0 };

			memcpy(open_req, path, strlen(path) + 1);
			memcpy(open_req + FPC_FS_NAME, &(int32_t){O_RDONLY}, 4);
			memset(req, 0, sizeof(req));
			memcpy(req + 8, &(uint32_t){FS_OPEN}, 4);
			memcpy(req + 12, open_req, 4 + FPC_FS_NAME + 4);
			fpc_files_handle(&f, req + 8, 4 + FPC_FS_NAME + 4, reply + 8,
					 sizeof(reply) - 8);
			assert(ret_of(reply) == opened[4]);
		}
		for (int i = 0; i < k; i++) {
			memset(req, 0, sizeof(req));
			memcpy(req + 8, &(uint32_t){FS_CLOSE}, 4);
			memcpy(req + 12, &opened[i], 4);
			fpc_files_handle(&f, req + 8, 8, reply + 8, sizeof(reply) - 8);
		}
	}

	/* The file is under the root, nowhere else. */
	snprintf(path2, sizeof(path2), "%s/data/fpc/0/user.db", dir);
	assert(access(path2, R_OK) == 0);

	/* ".." cannot leave the root. */
	call(FS_OPEN, "../escape.db", 12);
	assert(ret_of(reply) == -1);
	call(FS_GETERRNO, NULL, 0);
	assert(ret_of(reply) == EACCES);

	/* An absolute path is still rooted, never outside. */
	call(FS_OPEN, "/etc/passwd", 12);
	assert(ret_of(reply) == -1);

	/* Unknown opcodes fail with ENOSYS. */
	call(0x7fff, NULL, 0);
	assert(ret_of(reply) == -1);
	call(FS_GETERRNO, NULL, 0);
	assert(ret_of(reply) == ENOSYS);

	printf("test-files: OK\n");
	return 0;
}
