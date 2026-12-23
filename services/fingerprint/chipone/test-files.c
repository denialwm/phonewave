/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host test of the Chipone app's file service: made-up bytes only. */
#include "chipone-files.h"
#include <stdlib.h>

#define check(x) do { if (!(x)) { \
	fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)

static uint8_t b[CF_BUF];
static struct chipone_files f;
static char dir[] = "/tmp/chipone-files.XXXXXX";

static int32_t name(uint32_t cmd, const char *path, uint32_t flags)
{
	memset(b, 0xa5, sizeof(b));
	cf_put(b, 0, cmd);
	snprintf((char *)b + 4, CF_NAME, "%s", path);
	cf_put(b, 4 + CF_NAME, flags);
	chipone_files_serve(&f, b);
	return (int32_t)cf_get(b, 4);
}

static int32_t child(uint32_t cmd, const char *leaf, uint32_t flags)
{
	char path[CF_NAME];
	snprintf(path, sizeof(path), "%s/%s", dir, leaf);
	return name(cmd, path, flags);
}

static int32_t handle(uint32_t cmd, uint32_t h, uint32_t a, uint32_t c, size_t at)
{
	cf_put(b, 0, cmd);
	cf_put(b, 4, h);
	cf_put(b, 8, a);
	cf_put(b, 12, c);
	chipone_files_serve(&f, b);
	return (int32_t)cf_get(b, at);
}

static int32_t put(uint32_t h, const void *data, uint32_t n, uint32_t claim)
{
	cf_put(b, 0, CF_WRITE);
	cf_put(b, 4, h);
	memcpy(b + 8, data, n);
	cf_put(b, 8 + CF_DATA, claim);
	chipone_files_serve(&f, b);
	return (int32_t)cf_get(b, 4);
}

int main(void)
{
	struct cf_stat st;
	int h;

	check(sizeof(struct cf_stat) == 96);
	check(mkdtemp(dir));
	f.path = dir;
	f.dir = open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	check(f.dir >= 0);

	/* Nothing there yet; the reason is kept */
	check(child(CF_OPEN, "user_data", O_RDONLY) == -1);
	check(handle(CF_ERRNO, 0, 0, 0, 4) == ENOENT);

	h = child(CF_OPEN, "user_data", O_RDWR | O_CREAT);
	check(h >= 3);
	check(put((uint32_t)h, "hello", 5, 5) == 5);
	check(handle(CF_LSEEK, (uint32_t)h, 0, SEEK_SET, 4) == 0);
	check(handle(CF_READ, (uint32_t)h, 100, 0, 4 + CF_DATA) == 5);
	check(!memcmp(b + 4, "hello", 5) && !b[9]);
	check(handle(CF_FSTAT, (uint32_t)h, 0, 0, 4 + sizeof(st)) == 0);
	memcpy(&st, b + 4, sizeof(st));
	check(st.size == 5 && (st.mode & 0777) == 0600);
	check(handle(CF_SYNC, (uint32_t)h, 0, 0, 4) == 0);
	/* Longer than a message holds: cut, never read past */
	check(put((uint32_t)h, "x", 1, UINT32_MAX) == (int32_t)CF_DATA);
	check(handle(CF_READ, (uint32_t)h, UINT32_MAX, 0, 4 + CF_DATA) == 0);
	check(handle(CF_LSEEK, (uint32_t)h, 0, 9, 4) == -1);
	/* Sparse growth past the limit is refused */
	check(handle(CF_LSEEK, (uint32_t)h, CF_MAX_FILE, SEEK_SET, 4) == CF_MAX_FILE);
	check(put((uint32_t)h, "x", 1, 1) == -1);
	check(handle(CF_CLOSE, (uint32_t)h, 0, 0, 4) == 0);
	check(handle(CF_CLOSE, (uint32_t)h, 0, 0, 4) == -1);

	/* Not our descriptors */
	for (uint32_t i = 0; i < 3; i++)
		check(handle(CF_READ, i, 1, 0, 4 + CF_DATA) == -1);
	check(put(UINT32_MAX, "x", 1, 1) == -1);
	check(handle(CF_FSTAT, 99, 0, 0, 4 + sizeof(st)) == -1);

	/* Only plain names in the folder */
	check(name(CF_OPEN, "/etc/passwd", O_RDONLY) == -1);
	check(child(CF_OPEN, "../passwd", O_RDONLY) == -1);
	check(child(CF_OPEN, "a/b", O_RDWR | O_CREAT) == -1);
	check(child(CF_OPEN, ".hidden", O_RDWR | O_CREAT) == -1);
	check(name(CF_OPEN, dir, O_RDONLY) == -1);
	char beside[64];
	snprintf(beside, sizeof(beside), "%sx/user_data", dir);
	check(name(CF_OPEN, beside, O_RDWR | O_CREAT) == -1);
	check(!symlinkat("/etc/passwd", f.dir, "link"));
	check(child(CF_OPEN, "link", O_RDONLY) == -1);
	check(child(CF_REMOVE, "link", 0) == 0);
	/* No terminator */
	memset(b, 'a', sizeof(b));
	cf_put(b, 0, CF_OPEN);
	chipone_files_serve(&f, b);
	check((int32_t)cf_get(b, 4) == -1);

	check(name(CF_TESTDIR, dir, 0) == 0);
	check(name(CF_MKDIR, dir, 0700) == 0);
	check(name(CF_TESTDIR, "/data", 0) == -1);

	/* Backup */
	memset(b, 0, sizeof(b));
	cf_put(b, 0, CF_RENAME);
	snprintf((char *)b + 4, CF_NAME, "%s/user_data", dir);
	snprintf((char *)b + 4 + CF_NAME, CF_NAME, "%s/user_data.bak", dir);
	chipone_files_serve(&f, b);
	check(cf_get(b, 4) == 0);
	child(CF_LSTAT, "user_data", 0);
	check((int32_t)cf_get(b, 4 + sizeof(st)) == -1);

	/* Handles run out, and all close */
	for (int i = 0; i < CF_HANDLES; i++)
		check(child(CF_OPEN, "user_data.bak", O_RDONLY) == i + 3);
	check(child(CF_OPEN, "user_data.bak", O_RDONLY) == -1);
	chipone_files_close(&f);
	check(child(CF_OPEN, "user_data.bak", O_RDONLY) == 3);
	chipone_files_close(&f);
	check(child(CF_UNLINK, "user_data.bak", 0) == 0);

	check(handle(0x999, 0, 0, 0, 4) == -1);
	close(f.dir);
	check(!rmdir(dir));
	puts("chipone files: ok");
	return 0;
}
