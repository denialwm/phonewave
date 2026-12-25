/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Chipone app's files, as QSEE's file listener (0xa) serves them.
 *
 * The app keeps one encrypted template database, user_data, and its backup
 * in the folder the worker names. It writes and reads them whole, through
 * GPFS (chipone-gpfs.h); sizes, checks and the final rename come here. Only plain names in that folder are served,
 * by descriptors of our own; every other path does not exist here. */
#ifndef CHIPONE_FILES_H
#define CHIPONE_FILES_H
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CF_NAME		256u
#define CF_DATA		20000u
#define CF_BUF		(20u * 1024u)
#define CF_HANDLES	8
#define CF_MAX_FILE	(16 * 1024 * 1024)

enum {
	CF_OPEN = 0x202, CF_CREAT = 0x206, CF_READ = 0x207, CF_WRITE = 0x208,
	CF_CLOSE = 0x209, CF_LSEEK = 0x20a, CF_UNLINK = 0x20c, CF_FSTAT = 0x20e,
	CF_LSTAT = 0x20f, CF_MKDIR = 0x210, CF_TESTDIR = 0x211,
	CF_REMOVE = 0x213, CF_SYNC = 0x216, CF_RENAME = 0x217,
	CF_FREE = 0x218, CF_DIR_OPEN = 0x219, CF_DIR_READ = 0x21a,
	CF_ERRNO = 0x21c,
};

struct cf_stat {
	uint64_t dev;
	uint8_t pad0[4];
	uint32_t ino32, mode, nlink, uid, gid;
	uint64_t rdev;
	uint8_t pad3[4];
	int64_t size;
	uint32_t blksize;
	uint64_t blocks;
	uint32_t atim, atim_ns, mtim, mtim_ns, ctim, ctim_ns;
	uint64_t ino;
} __attribute__((packed));

struct chipone_files {
	int dir;		/* the folder */
	const char *path;	/* its name, as the app was told */
	int error;
	int fd[CF_HANDLES];	/* open files, 0 for none */
};

static uint32_t cf_get(const uint8_t *b, size_t at)
{
	uint32_t v;
	memcpy(&v, b + at, 4);
	return v;
}

static void cf_put(uint8_t *b, size_t at, uint32_t v)
{
	memcpy(b + at, &v, 4);
}

/* The name after "<folder>/", or NULL. An empty one is the folder itself. */
static const char *cf_name(const struct chipone_files *f, const uint8_t *raw)
{
	const char *s = (const char *)raw;
	size_t base = strlen(f->path);

	if (!memchr(raw, 0, CF_NAME) || strncmp(s, f->path, base))
		return NULL;
	s += base;
	if (!*s)
		return s;
	if (*s++ != '/')
		return NULL;
	if (!*s)
		return s;
	if (*s == '.' || strlen(s) > 64)
		return NULL;
	for (const char *p = s; *p; p++)
		if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
		      (*p >= '0' && *p <= '9') || *p == '_' || *p == '-' || *p == '.'))
			return NULL;
	return s;
}

/* Whether a path is a folder above ours: the app looks at each on the way to a
 * file it is about to replace, and refuses links. */
static bool cf_above(const struct chipone_files *f, const uint8_t *raw)
{
	const char *s = (const char *)raw;

	if (!memchr(raw, 0, CF_NAME) || *s != '/')
		return false;
	size_t n = strlen(s);
	return !s[1] || (!strncmp(s, f->path, n) && f->path[n] == '/');
}

static int cf_fail(struct chipone_files *f, int error)
{
	f->error = error;
	return -1;
}

static int cf_result(struct chipone_files *f, int ret)
{
	return ret < 0 ? cf_fail(f, errno) : ret;
}

/* Handles start at 3, so that none looks like a standard stream. */
static int *cf_slot(struct chipone_files *f, uint32_t handle)
{
	if (handle < 3 || handle >= 3 + CF_HANDLES || !f->fd[handle - 3])
		return NULL;
	return &f->fd[handle - 3];
}

static int cf_open(struct chipone_files *f, const uint8_t *raw, int flags)
{
	const char *name = cf_name(f, raw);
	struct stat st;

	if (!name || !*name)
		return cf_fail(f, ENOENT);
	for (int i = 0; i < CF_HANDLES; i++) {
		if (f->fd[i])
			continue;
		flags &= O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | O_EXCL;
		int fd = openat(f->dir, name, flags | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0600);
		if (fd < 0)
			return cf_fail(f, errno);
		if (fstat(fd, &st) || !S_ISREG(st.st_mode)) {
			close(fd);
			return cf_fail(f, EACCES);
		}
		f->fd[i] = fd;
		return i + 3;
	}
	return cf_fail(f, EMFILE);
}

static void cf_fill_stat(struct cf_stat *o, const struct stat *st)
{
	memset(o, 0, sizeof(*o));
	o->dev = st->st_dev;
	o->ino32 = (uint32_t)st->st_ino;
	o->ino = st->st_ino;
	o->mode = st->st_mode;
	o->nlink = (uint32_t)st->st_nlink;
	o->uid = st->st_uid;
	o->gid = st->st_gid;
	o->size = st->st_size;
	o->blksize = (uint32_t)st->st_blksize;
	o->blocks = (uint64_t)st->st_blocks;
	o->atim = (uint32_t)st->st_atime;
	o->mtim = (uint32_t)st->st_mtime;
	o->ctim = (uint32_t)st->st_ctime;
}

/* Answers one request in place. b holds at least CF_BUF bytes. */
static void chipone_files_serve(struct chipone_files *f, uint8_t *b)
{
	uint32_t cmd = cf_get(b, 0), n;
	const char *name;
	struct stat st;
	struct cf_stat out;
	size_t at = 4;		/* where the result goes */
	int ret = -1, *fd;

	switch (cmd) {
	case CF_OPEN:
		ret = cf_open(f, b + 4, (int)cf_get(b, 4 + CF_NAME));
		break;
	case CF_CREAT:
		ret = cf_open(f, b + 4, O_WRONLY | O_CREAT | O_TRUNC);
		break;
	case CF_READ:
		fd = cf_slot(f, cf_get(b, 4));
		n = cf_get(b, 8);
		at = 4 + CF_DATA;
		if (n > CF_DATA)
			n = CF_DATA;
		memset(b + 4, 0, CF_DATA);
		ret = fd ? cf_result(f, (int)read(*fd, b + 4, n)) : cf_fail(f, EBADF);
		break;
	case CF_WRITE:
		fd = cf_slot(f, cf_get(b, 4));
		n = cf_get(b, 8 + CF_DATA);
		if (n > CF_DATA)
			n = CF_DATA;
		if (!fd)
			ret = cf_fail(f, EBADF);
		else if (lseek(*fd, 0, SEEK_CUR) > CF_MAX_FILE - (off_t)n)
			ret = cf_fail(f, EFBIG);
		else
			ret = cf_result(f, (int)write(*fd, b + 8, n));
		break;
	case CF_CLOSE:
		fd = cf_slot(f, cf_get(b, 4));
		if (!fd) {
			ret = cf_fail(f, EBADF);
			break;
		}
		/* A database is on the disk before the app hears so */
		ret = 0;
		if ((fcntl(*fd, F_GETFL) & O_ACCMODE) != O_RDONLY)
			ret = cf_result(f, fsync(*fd));
		close(*fd);
		*fd = 0;
		break;
	case CF_LSEEK:
		fd = cf_slot(f, cf_get(b, 4));
		n = cf_get(b, 12);
		if (!fd)
			ret = cf_fail(f, EBADF);
		else if (n > SEEK_END)
			ret = cf_fail(f, EINVAL);
		else
			ret = cf_result(f, (int)lseek(*fd, (int32_t)cf_get(b, 8), (int)n));
		break;
	case CF_SYNC:
		fd = cf_slot(f, cf_get(b, 4));
		ret = fd ? cf_result(f, fsync(*fd)) : cf_fail(f, EBADF);
		break;
	case CF_FSTAT:
	case CF_LSTAT:
		at = 4 + sizeof(out);
		memset(&st, 0, sizeof(st));
		if (cmd == CF_FSTAT) {
			fd = cf_slot(f, cf_get(b, 4));
			ret = fd ? cf_result(f, fstat(*fd, &st)) : cf_fail(f, EBADF);
		} else {
			name = cf_name(f, b + 4);
			if (cf_above(f, b + 4))
				ret = cf_result(f, lstat((const char *)b + 4, &st));
			else if (!name)
				ret = cf_fail(f, ENOENT);
			else if (!*name)
				ret = cf_result(f, fstat(f->dir, &st));
			else
				ret = cf_result(f, fstatat(f->dir, name, &st, AT_SYMLINK_NOFOLLOW));
		}
		cf_fill_stat(&out, &st);
		memcpy(b + 4, &out, sizeof(out));
		break;
	case CF_UNLINK:
	case CF_REMOVE:
		name = cf_name(f, b + 4);
		ret = name && *name ? cf_result(f, unlinkat(f->dir, name, 0)) :
				      cf_fail(f, ENOENT);
		break;
	case CF_MKDIR:
	case CF_TESTDIR:
		/* Only the folder, which the worker made */
		name = cf_name(f, b + 4);
		ret = name && !*name ? 0 : cf_fail(f, ENOENT);
		break;
	case CF_RENAME: {
		const char *to = cf_name(f, b + 4 + CF_NAME);
		name = cf_name(f, b + 4);
		ret = name && *name && to && *to ?
			cf_result(f, renameat(f->dir, name, f->dir, to)) :
			cf_fail(f, ENOENT);
		break;
	}
	case CF_ERRNO:
		ret = f->error;
		break;
	case CF_FREE:
	case CF_DIR_OPEN:
		at = 12;	/* after a 64-bit value */
		memset(b + 4, 0, 8);
		cf_fail(f, ENOSYS);
		break;
	case CF_DIR_READ:
		at = 4 + 19 + CF_NAME;
		memset(b + 4, 0, 19 + CF_NAME);
		cf_fail(f, ENOSYS);
		break;
	default:
		cf_fail(f, ENOSYS);
	}
	cf_put(b, at, (uint32_t)ret);
}

static void chipone_files_close(struct chipone_files *f)
{
	for (int i = 0; i < CF_HANDLES; i++) {
		if (f->fd[i])
			close(f->fd[i]);
		f->fd[i] = 0;
	}
}
#endif
