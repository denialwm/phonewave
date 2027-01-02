/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Goodix GF3626 QSEE app's files, as QSEE's file listener (0x0a) serves
 * them, plus the persisted host-side enrolled template ID list (fids.list).
 *
 * The app stores its sealed objects under /data/vendor_de/0/fpdata/ (it does
 * not request /persist/data/gxfp/). Only plain filenames directly under
 * /data/vendor_de/0/fpdata are served, confined safely inside
 * /var/lib/phonewave-fingerprint/gf3626-qsee/ via openat(..., O_NOFOLLOW).
 * Every other path is rejected. */
#ifndef GF3626_QSEE_FILES_H
#define GF3626_QSEE_FILES_H

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define GF_FS_NAME		256u
#define GF_FS_DATA		20000u
#define GF_FS_BUF		(20u * 1024u)
#define GF_FS_HANDLES		8
#define GF_FS_MAX_FILE		(16 * 1024 * 1024)
#define GF_FS_VIRTUAL_DIR	"/data/vendor_de/0/fpdata"
#define GF_FIDS_FILE		"fids.list"
#define GF_FIDS_MAX		5u

enum {
	GF_FS_OPEN = 0x202,
	GF_FS_CREAT = 0x206,
	GF_FS_READ = 0x207,
	GF_FS_WRITE = 0x208,
	GF_FS_CLOSE = 0x209,
	GF_FS_LSEEK = 0x20a,
	GF_FS_UNLINK = 0x20c,
	GF_FS_FSTAT = 0x20e,
	GF_FS_LSTAT = 0x20f,
	GF_FS_MKDIR = 0x210,
	GF_FS_TESTDIR = 0x211,
	GF_FS_REMOVE = 0x213,
	GF_FS_SYNC = 0x216,
	GF_FS_RENAME = 0x217,
	GF_FS_FREE = 0x218,
	GF_FS_DIR_OPEN = 0x219,
	GF_FS_DIR_READ = 0x21a,
	GF_FS_ERRNO = 0x21c,
};

struct gf_fs_stat {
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

struct gf3626_qsee_files {
	int dir;		/* /var/lib/phonewave-fingerprint/gf3626-qsee */
	const char *path;	/* virtual folder, GF_FS_VIRTUAL_DIR */
	int error;
	int fd[GF_FS_HANDLES];	/* open files, 0 for none */
};

struct gf_fid_list {
	uint32_t ids[GF_FIDS_MAX];
	uint32_t count;
};

static inline uint32_t gf_fs_get(const uint8_t *b, size_t at)
{
	uint32_t v;
	memcpy(&v, b + at, 4);
	return v;
}

static inline void gf_fs_put(uint8_t *b, size_t at, uint32_t v)
{
	memcpy(b + at, &v, 4);
}

static inline bool gf_fs_plain_leaf(const char *s)
{
	if (!s || !*s || *s == '.' || strlen(s) > 64)
		return false;
	for (const char *p = s; *p; p++) {
		if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
		      (*p >= '0' && *p <= '9') || *p == '_' || *p == '-' ||
		      *p == '.'))
			return false;
	}
	return strstr(s, "..") == NULL;
}

/* The leaf name after "<folder>/", or NULL. An empty string is the folder
 * itself. Rejects path traversal, leading dots, slashes, and non-terminated
 * buffers. */
static inline const char *gf_fs_name(const struct gf3626_qsee_files *f,
				     const uint8_t *raw)
{
	const char *s = (const char *)raw;
	size_t base = strlen(f->path);

	if (!memchr(raw, 0, GF_FS_NAME) || strncmp(s, f->path, base))
		return NULL;
	s += base;
	if (!*s)
		return s;
	if (*s++ != '/')
		return NULL;
	if (!*s)
		return s;
	return gf_fs_plain_leaf(s) ? s : NULL;
}

/* Whether a path is a parent folder above ours: the app may lstat each
 * component on the way to /data/vendor_de/0/fpdata. */
static inline bool gf_fs_above(const struct gf3626_qsee_files *f,
			       const uint8_t *raw)
{
	const char *s = (const char *)raw;

	if (!memchr(raw, 0, GF_FS_NAME) || *s != '/')
		return false;
	size_t n = strlen(s);
	return !s[1] || (!strncmp(s, f->path, n) && f->path[n] == '/');
}

static inline int gf_fs_fail(struct gf3626_qsee_files *f, int error)
{
	f->error = error;
	return -1;
}

static inline int gf_fs_result(struct gf3626_qsee_files *f, int ret)
{
	return ret < 0 ? gf_fs_fail(f, errno) : ret;
}

/* Handles start at 3 so none resembles a standard stream. */
static inline int *gf_fs_slot(struct gf3626_qsee_files *f, uint32_t handle)
{
	if (handle < 3 || handle >= 3 + GF_FS_HANDLES || !f->fd[handle - 3])
		return NULL;
	return &f->fd[handle - 3];
}

static inline int gf_fs_open(struct gf3626_qsee_files *f, const uint8_t *raw,
			     int flags)
{
	const char *name = gf_fs_name(f, raw);
	struct stat st;

	if (!name || !*name)
		return gf_fs_fail(f, ENOENT);
	for (int i = 0; i < GF_FS_HANDLES; i++) {
		if (f->fd[i])
			continue;
		flags &= O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | O_EXCL;
		int fd = openat(f->dir, name,
				flags | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK,
				0600);
		if (fd < 0)
			return gf_fs_fail(f, errno);
		if (fstat(fd, &st) || !S_ISREG(st.st_mode)) {
			close(fd);
			return gf_fs_fail(f, EACCES);
		}
		f->fd[i] = fd;
		return i + 3;
	}
	return gf_fs_fail(f, EMFILE);
}

static inline void gf_fs_fill_stat(struct gf_fs_stat *o, const struct stat *st)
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

static inline ssize_t gf_fs_write_all(int fd, const uint8_t *data, size_t n)
{
	size_t total = 0;

	while (total < n) {
		ssize_t w = write(fd, data + total, n - total);
		if (w < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (!w)
			break;
		total += (size_t)w;
	}
	return (ssize_t)total;
}

/* Host-side known-fid list inside GF3626_QSEE_DB_DIR (used to fail-closed
 * verify and answer list when ENUMERATE returns a short response). */
static inline void gf_fids_load(int dir, struct gf_fid_list *list)
{
	list->count = 0;
	if (dir < 0)
		return;
	int fd = openat(dir, GF_FIDS_FILE, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return;
	struct stat st;
	if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size > 256) {
		close(fd);
		return;
	}
	char buf[257];
	ssize_t n = read(fd, buf, sizeof(buf) - 1);
	close(fd);
	if (n <= 0)
		return;
	buf[n] = '\0';
	char *save = NULL;
	for (char *tok = strtok_r(buf, "\n", &save);
	     tok && list->count < GF_FIDS_MAX;
	     tok = strtok_r(NULL, "\n", &save)) {
		char *end = NULL;
		errno = 0;
		unsigned long v = strtoul(tok, &end, 10);
		if (errno || !end || *end || !v || v > UINT32_MAX)
			continue;
		bool dup = false;
		for (uint32_t i = 0; i < list->count; i++)
			if (list->ids[i] == (uint32_t)v)
				dup = true;
		if (!dup)
			list->ids[list->count++] = (uint32_t)v;
	}
}

static inline int gf_fids_save(int dir, const struct gf_fid_list *list)
{
	if (dir < 0) {
		fprintf(stderr,
			"gf3626-qsee-worker: save %s failed: state directory unavailable\n",
			GF_FIDS_FILE);
		return -EBADF;
	}
	char tmp[40];
	snprintf(tmp, sizeof(tmp), "%s.tmp", GF_FIDS_FILE);
	int fd = openat(dir, tmp,
			O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC,
			0600);
	if (fd < 0) {
		int err = errno ? errno : EIO;
		fprintf(stderr,
			"gf3626-qsee-worker: save %s failed: open temp: %s\n",
			GF_FIDS_FILE, strerror(err));
		return -err;
	}
	char buf[160];
	size_t off = 0;
	for (uint32_t i = 0; i < list->count && off < sizeof(buf); i++) {
		int w = snprintf(buf + off, sizeof(buf) - off, "%u\n", list->ids[i]);
		if (w <= 0 || (size_t)w >= sizeof(buf) - off)
			break;
		off += (size_t)w;
	}
	errno = 0;
	bool ok = !off ||
		  gf_fs_write_all(fd, (const uint8_t *)buf, off) == (ssize_t)off;
	if (ok && fsync(fd) < 0)
		ok = false;
	int err = ok ? 0 : (errno ? errno : EIO);
	if (close(fd) < 0 && ok) {
		ok = false;
		err = errno ? errno : EIO;
	}
	if (!ok) {
		int rc = -(err ? err : EIO);
		(void)unlinkat(dir, tmp, 0);
		fprintf(stderr, "gf3626-qsee-worker: save %s failed: %s\n",
			GF_FIDS_FILE, strerror(-rc));
		return rc;
	}
	if (renameat(dir, tmp, dir, GF_FIDS_FILE) < 0) {
		int rerr = errno ? errno : EIO;
		(void)unlinkat(dir, tmp, 0);
		fprintf(stderr, "gf3626-qsee-worker: save %s failed: rename: %s\n",
			GF_FIDS_FILE, strerror(rerr));
		return -rerr;
	}
	if (fsync(dir) < 0) {
		int derr = errno ? errno : EIO;
		fprintf(stderr,
			"gf3626-qsee-worker: save %s failed: directory fsync: %s\n",
			GF_FIDS_FILE, strerror(derr));
		return -derr;
	}
	return 0;
}

static inline bool gf_fid_known(const struct gf_fid_list *list, uint32_t fid)
{
	if (!fid)
		return false;
	for (uint32_t i = 0; i < list->count; i++)
		if (list->ids[i] == fid)
			return true;
	return false;
}

/* Adds fid and persists fids.list; rolls back and returns < 0 if saving fails
 * so enrollment fails instead of leaving an un-unlockable finger after reboot. */
static inline int gf_fid_add(int dir, struct gf_fid_list *list, uint32_t fid)
{
	if (!fid)
		return -EINVAL;
	if (gf_fid_known(list, fid))
		return 0;
	if (list->count >= GF_FIDS_MAX)
		return -ENOSPC;
	list->ids[list->count++] = fid;
	int rc = gf_fids_save(dir, list);
	if (rc < 0)
		list->count--;
	return rc;
}

static inline int gf_fid_remove(int dir, struct gf_fid_list *list, uint32_t fid)
{
	for (uint32_t i = 0; i < list->count; i++) {
		if (list->ids[i] == fid) {
			uint32_t saved = list->ids[i];
			list->ids[i] = list->ids[--list->count];
			int rc = gf_fids_save(dir, list);
			if (rc < 0) {
				list->ids[list->count++] = list->ids[i];
				list->ids[i] = saved;
			}
			return rc;
		}
	}
	return 0;
}

/* Answers one request in place. b holds at least GF_FS_BUF bytes. */
static inline void gf3626_qsee_files_serve(struct gf3626_qsee_files *f,
					   uint8_t *b)
{
	uint32_t cmd = gf_fs_get(b, 0), n;
	const char *name;
	struct stat st;
	struct gf_fs_stat out;
	size_t at = 4;
	int ret = -1, *fd;

	switch (cmd) {
	case GF_FS_OPEN:
		ret = gf_fs_open(f, b + 4, (int)gf_fs_get(b, 4 + GF_FS_NAME));
		break;
	case GF_FS_CREAT:
		ret = gf_fs_open(f, b + 4, O_WRONLY | O_CREAT | O_TRUNC);
		break;
	case GF_FS_READ:
		fd = gf_fs_slot(f, gf_fs_get(b, 4));
		n = gf_fs_get(b, 8);
		at = 4 + GF_FS_DATA;
		if (n > GF_FS_DATA)
			n = GF_FS_DATA;
		memset(b + 4, 0, GF_FS_DATA);
		ret = fd ? gf_fs_result(f, (int)read(*fd, b + 4, n)) :
			   gf_fs_fail(f, EBADF);
		break;
	case GF_FS_WRITE:
		fd = gf_fs_slot(f, gf_fs_get(b, 4));
		n = gf_fs_get(b, 8 + GF_FS_DATA);
		if (n > GF_FS_DATA)
			n = GF_FS_DATA;
		if (!fd)
			ret = gf_fs_fail(f, EBADF);
		else if (lseek(*fd, 0, SEEK_CUR) > GF_FS_MAX_FILE - (off_t)n)
			ret = gf_fs_fail(f, EFBIG);
		else
			ret = gf_fs_result(f, (int)gf_fs_write_all(*fd, b + 8, n));
		break;
	case GF_FS_CLOSE:
		fd = gf_fs_slot(f, gf_fs_get(b, 4));
		if (!fd) {
			ret = gf_fs_fail(f, EBADF);
			break;
		}
		ret = 0;
		if ((fcntl(*fd, F_GETFL) & O_ACCMODE) != O_RDONLY)
			ret = gf_fs_result(f, fsync(*fd));
		if (close(*fd) < 0 && !ret)
			ret = gf_fs_fail(f, errno);
		*fd = 0;
		break;
	case GF_FS_LSEEK:
		fd = gf_fs_slot(f, gf_fs_get(b, 4));
		n = gf_fs_get(b, 12);
		if (!fd)
			ret = gf_fs_fail(f, EBADF);
		else if (n > SEEK_END)
			ret = gf_fs_fail(f, EINVAL);
		else
			ret = gf_fs_result(f, (int)lseek(*fd, (int32_t)gf_fs_get(b, 8), (int)n));
		break;
	case GF_FS_SYNC:
		fd = gf_fs_slot(f, gf_fs_get(b, 4));
		ret = fd ? gf_fs_result(f, fsync(*fd)) : gf_fs_fail(f, EBADF);
		break;
	case GF_FS_FSTAT:
	case GF_FS_LSTAT:
		at = 4 + sizeof(out);
		memset(&st, 0, sizeof(st));
		if (cmd == GF_FS_FSTAT) {
			fd = gf_fs_slot(f, gf_fs_get(b, 4));
			ret = fd ? gf_fs_result(f, fstat(*fd, &st)) :
				   gf_fs_fail(f, EBADF);
		} else {
			name = gf_fs_name(f, b + 4);
			if (gf_fs_above(f, b + 4)) {
				/* Virtual parent dir: never expose host /data */
				st.st_mode = S_IFDIR | 0700;
				st.st_nlink = 2;
				st.st_blksize = 4096;
				ret = 0;
			} else if (!name) {
				ret = gf_fs_fail(f, ENOENT);
			} else if (!*name) {
				ret = gf_fs_result(f, fstat(f->dir, &st));
			} else {
				ret = gf_fs_result(f, fstatat(f->dir, name, &st,
							      AT_SYMLINK_NOFOLLOW));
			}
		}
		gf_fs_fill_stat(&out, &st);
		memcpy(b + 4, &out, sizeof(out));
		break;
	case GF_FS_UNLINK:
	case GF_FS_REMOVE:
		name = gf_fs_name(f, b + 4);
		ret = name && *name ? gf_fs_result(f, unlinkat(f->dir, name, 0)) :
				      gf_fs_fail(f, ENOENT);
		break;
	case GF_FS_MKDIR:
	case GF_FS_TESTDIR:
		name = gf_fs_name(f, b + 4);
		ret = name && !*name ? 0 : gf_fs_fail(f, ENOENT);
		break;
	case GF_FS_RENAME: {
		const char *to = gf_fs_name(f, b + 4 + GF_FS_NAME);
		name = gf_fs_name(f, b + 4);
		ret = name && *name && to && *to ?
			gf_fs_result(f, renameat(f->dir, name, f->dir, to)) :
			gf_fs_fail(f, ENOENT);
		break;
	}
	case GF_FS_ERRNO:
		ret = f->error;
		break;
	case GF_FS_FREE:
	case GF_FS_DIR_OPEN:
		at = 12;
		memset(b + 4, 0, 8);
		gf_fs_fail(f, ENOSYS);
		break;
	case GF_FS_DIR_READ:
		at = 4 + 19 + GF_FS_NAME;
		memset(b + 4, 0, 19 + GF_FS_NAME);
		gf_fs_fail(f, ENOSYS);
		break;
	default:
		gf_fs_fail(f, ENOSYS);
	}
	gf_fs_put(b, at, (uint32_t)ret);
}

static inline void gf3626_qsee_files_close(struct gf3626_qsee_files *f)
{
	for (int i = 0; i < GF_FS_HANDLES; i++) {
		if (f->fd[i])
			close(f->fd[i]);
		f->fd[i] = 0;
	}
}

#endif /* GF3626_QSEE_FILES_H */
