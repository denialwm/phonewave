/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Goodix GF3626 QSEE app's sealed-object requests, as QSEE's GPFS
 * listener (0x7000) receives them.
 *
 * Serves strictly the /data/vendor_de/0/fpdata/ namespace (also accepting
 * the optional data/vendor/tzstorage/ or vendor/tzstorage/ prefixes)
 * confined inside /var/lib/phonewave-fingerprint/gf3626-qsee/.
 * qseecom-secure-storage owns 0x7000 globally and dispatches these right
 * alongside chipone-gpfs.h. */
#ifndef GF3626_QSEE_GPFS_H
#define GF3626_QSEE_GPFS_H

#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include "gpfs_msg.h"

#define GF3626_QSEE_DB_DIR	"/var/lib/phonewave-fingerprint/gf3626-qsee"
#define GF3626_QSEE_GP_LIMIT	(16u * 1024u * 1024)

/* Plain leaf filename inside /data/vendor_de/0/fpdata/, or NULL. Rejects
 * path traversal, leading dots, slashes, and non-terminated buffers. */
static inline const char *gf3626_qsee_gp_name(const char *path)
{
	static const char *const prefixes[] = {
		"data/vendor/tzstorage/",
		"vendor/tzstorage/",
	};
	static const char fpdata[] = "data/vendor_de/0/fpdata/";

	if (!memchr(path, 0, TZ_CM_MAX_NAME_LEN))
		return NULL;
	const char *s = path;
	while (*s == '/')
		s++;
	for (size_t i = 0; i < sizeof(prefixes) / sizeof(*prefixes); i++) {
		size_t plen = strlen(prefixes[i]);
		if (!strncmp(s, prefixes[i], plen)) {
			s += plen;
			break;
		}
	}
	if (strncmp(s, fpdata, sizeof(fpdata) - 1))
		return NULL;
	s += sizeof(fpdata) - 1;
	if (!*s || *s == '.' || strlen(s) > 64)
		return NULL;
	for (const char *p = s; *p; p++) {
		if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
		      (*p >= '0' && *p <= '9') || *p == '_' || *p == '-' ||
		      *p == '.'))
			return NULL;
	}
	if (strstr(s, ".."))
		return NULL;
	return s;
}

/* Whether a GPFS 0x7000 request belongs to goodixfp. Commands 0..3 (auto) and
 * 4..7 (data partition) are accepted; persist commands (8..11) and version
 * (12) remain qseecom-secure-storage's. */
static inline bool gf3626_qsee_gp_request(const void *memory)
{
	uint32_t cmd;

	memcpy(&cmd, memory, sizeof(cmd));
	return cmd < 8u && gf3626_qsee_gp_name((const char *)memory + 4) != NULL;
}

static inline int gf3626_qsee_gp_open(int dir, const char *name, int flags)
{
	int fd = openat(dir, name,
			flags | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0600);
	struct stat st;

	if (fd < 0)
		return -1;
	if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_nlink != 1 ||
	    st.st_uid != geteuid() || (st.st_mode & 077)) {
		close(fd);
		errno = EACCES;
		return -1;
	}
	return fd;
}

/* Best-effort backup copy (<name> -> <name>.bak via .bak.tmp + renameat)
 * when the TA requests backup != 0. */
static inline void gf3626_qsee_gp_backup(int dir, const char *name)
{
	size_t nlen = strlen(name);
	char bak[72], tmp[76];
	struct stat st;

	if (nlen >= 4 && !strcmp(name + nlen - 4, ".bak"))
		return;
	if (snprintf(bak, sizeof(bak), "%s.bak", name) >= (int)sizeof(bak) ||
	    snprintf(tmp, sizeof(tmp), "%s.tmp", bak) >= (int)sizeof(tmp))
		return;
	if (!fstatat(dir, bak, &st, AT_SYMLINK_NOFOLLOW))
		return;
	int in = gf3626_qsee_gp_open(dir, name, O_RDONLY);
	if (in < 0)
		return;
	int out = openat(dir, tmp,
			 O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC,
			 0600);
	if (out < 0) {
		close(in);
		return;
	}
	uint8_t buf[4096];
	ssize_t rn;
	bool ok = true;
	while ((rn = read(in, buf, sizeof(buf))) > 0) {
		size_t off = 0;
		while (off < (size_t)rn) {
			ssize_t wn = write(out, buf + off, (size_t)rn - off);
			if (wn < 0 && errno == EINTR)
				continue;
			if (wn <= 0) {
				ok = false;
				break;
			}
			off += (size_t)wn;
		}
		if (!ok)
			break;
	}
	if (rn < 0 || fsync(out))
		ok = false;
	close(in);
	close(out);
	if (ok) {
		if (!renameat(dir, tmp, dir, bak))
			(void)fsync(dir);
		else
			(void)unlinkat(dir, tmp, 0);
	} else {
		(void)unlinkat(dir, tmp, 0);
	}
}

/* Answers one goodixfp GPFS request in place; dir is GF3626_QSEE_DB_DIR, or
 * negative with errno set. Returns the POSIX error given to the app. */
static inline int gf3626_qsee_gp_serve(int dir, void *memory, size_t size,
				       uint32_t *moved)
{
	const size_t head = offsetof(tz_gpfile_write_req_t, buf);
	uint8_t *b = memory;
	tz_gpfile_write_req_t w;
	tz_gpfile_rename_req_t names;
	int error = 0, fd = -1;

	*moved = 0;
	if (size < sizeof(tz_gpfile_write_req_t))
		return EINVAL;
	memcpy(&w, b, head);
	memcpy(&names, b, sizeof(names));
	const uint32_t kind = w.cmd_id % 4u;
	const char *name = w.cmd_id < 8u ? gf3626_qsee_gp_name(w.pathname) : NULL;

	if (dir < 0) {
		error = errno ? errno : EIO;
	} else if (!name) {
		error = EACCES;
	} else if (kind < 2u && (w.offset < 0 || w.count > size - head ||
				 (uint32_t)w.offset > GF3626_QSEE_GP_LIMIT - w.count)) {
		error = EINVAL;
	} else if (kind == 1u) {
		if (w.backup)
			gf3626_qsee_gp_backup(dir, name);
		fd = gf3626_qsee_gp_open(dir, name, O_WRONLY | O_CREAT);
		if (fd < 0 || (!w.offset && ftruncate(fd, 0)))
			error = errno;
		while (!error && *moved < w.count) {
			ssize_t n = pwrite(fd, b + head + *moved,
					   w.count - *moved,
					   (off_t)w.offset + *moved);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				error = n ? errno : EIO;
			else
				*moved += (uint32_t)n;
		}
		if (!error && (fsync(fd) || fsync(dir)))
			error = errno;
	} else if (kind == 0u) {
		fd = gf3626_qsee_gp_open(dir, name, O_RDONLY);
		if (fd < 0)
			error = errno;
		memset(b, 0, size);
		while (!error && *moved < w.count) {
			ssize_t n = pread(fd, b + offsetof(tz_gpfile_read_rsp_t, buf) + *moved,
					  w.count - *moved,
					  (off_t)w.offset + *moved);
			if (n < 0 && errno == EINTR)
				continue;
			if (n < 0)
				error = errno;
			if (n <= 0)
				break;
			*moved += (uint32_t)n;
		}
	} else if (kind == 2u) {
		/* Deleting a missing file reports success so the TA's pre-save
		 * unlink proceeds. */
		if (unlinkat(dir, name, 0)) {
			if (errno != ENOENT)
				error = errno;
		} else if (fsync(dir)) {
			error = errno;
		}
	} else {
		const char *to = gf3626_qsee_gp_name(names.to);
		if (!to)
			error = EACCES;
		else if (renameat(dir, name, dir, to) || fsync(dir))
			error = errno;
	}
	if (fd >= 0)
		close(fd);

	if (error)
		*moved = 0;
	if (error || kind)
		memset(b, 0, size);
	uint32_t reply[3] = { w.cmd_id, (uint32_t)error, *moved };
	memcpy(b, reply, sizeof(reply));
	return error;
}

#endif /* GF3626_QSEE_GPFS_H */
