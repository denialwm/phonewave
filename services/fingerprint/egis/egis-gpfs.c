/* SPDX-License-Identifier: LGPL-2.1-or-later */
#define _GNU_SOURCE
#include "egis-gpfs.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define GP_NAME		256
#define STOCK_DIR	"/data/vendor_de/0/fpdata/"

static void put32(uint8_t *p, uint32_t v) { memcpy(p, &v, 4); }
static uint32_t get32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return v; }

/* Stock keeps its files in STOCK_DIR; keep them, by base name, in store. */
static int store_name(const char *path, char *name, size_t cap)
{
	if (!memchr(path, 0, GP_NAME) || strncmp(path, STOCK_DIR, strlen(STOCK_DIR)))
		return -EACCES;
	const char *base = path + strlen(STOCK_DIR);
	if (!*base || strlen(base) >= cap || strchr(base, '/') || base[0] == '.')
		return -EACCES;
	strcpy(name, base);
	return 0;
}

bool egis_gpfs_request(const uint8_t *m)
{
	return get32(m) <= EGIS_GPFS_LAST_CMD &&
	       !strncmp((const char *)m + 4, STOCK_DIR, strlen(STOCK_DIR));
}

int egis_gpfs(int store, uint8_t *m, size_t size, int verbose)
{
	uint32_t cmd = get32(m);
	char name[NAME_MAX + 1], to[NAME_MAX + 1];
	int32_t err = 0;
	uint32_t done = 0;
	uint8_t *data = NULL;
	int r = store_name((char *)m + 4, name, sizeof(name));

	if (cmd == 0xc) {			/* GPFS version */
		memset(m, 0, 12); put32(m, cmd); put32(m + 4, 2);
		return 0;
	}
	if (r) {
		err = EACCES;
		goto reply;
	}
	switch (cmd) {
	case 0: {				/* read */
		int32_t off = (int32_t)get32(m + 4 + GP_NAME);
		uint32_t count = get32(m + 8 + GP_NAME);
		if (off < 0 || count > size - 12) { err = EINVAL; break; }
		int fd = openat(store, name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
		if (fd < 0) { err = errno; break; }
		data = malloc(count ? count : 1);
		ssize_t n = data ? pread(fd, data, count, off) : -1;
		if (n < 0) err = data ? errno : ENOMEM; else done = n;
		close(fd);
		break;
	}
	case 1: {				/* write */
		int32_t off = (int32_t)get32(m + 4 + GP_NAME);
		uint32_t count = get32(m + 8 + GP_NAME);
		if (off < 0 || count > size - (16 + GP_NAME)) { err = EINVAL; break; }
		char tmp[NAME_MAX + 8];
		snprintf(tmp, sizeof(tmp), ".%s.new", name);
		/* Whole-file writes at offset 0 replace the file atomically. */
		int fd = off ? openat(store, name, O_WRONLY | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600)
			     : openat(store, tmp, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0600);
		if (fd < 0) { err = errno; break; }
		ssize_t n = pwrite(fd, m + 16 + GP_NAME, count, off);
		/* A short write fails: a partial file must not replace the old one. */
		if (n < 0 || fsync(fd)) err = errno;
		else if ((uint32_t)n != count) err = EIO;
		else done = n;
		close(fd);
		if (!err && !off && renameat(store, tmp, store, name)) err = errno;
		if (err && !off) unlinkat(store, tmp, 0);
		if (!err && fsync(store)) err = errno;
		if (err) done = 0;
		break;
	}
	case 2:					/* remove */
		if (unlinkat(store, name, 0) && errno != ENOENT) err = errno;
		else if (fsync(store)) err = errno;
		break;
	case 3:					/* rename */
		if (store_name((char *)m + 4 + GP_NAME, to, sizeof(to))) { err = EACCES; break; }
		if (renameat(store, name, store, to) || fsync(store)) err = errno;
		break;
	default:
		err = ENOSYS;
	}
reply:
	if (verbose)
		fprintf(stderr, "egis: gp cmd %u %s -> err %d bytes %u\n", cmd,
			r ? "(refused path)" : name, err, done);
	memset(m, 0, 12);
	put32(m, cmd); put32(m + 4, err); put32(m + 8, done);
	if (data) {
		memcpy(m + 12, data, done);
		free(data);
	}
	return 0;
}
