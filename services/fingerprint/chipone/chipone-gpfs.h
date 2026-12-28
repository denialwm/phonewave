/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The Chipone app's whole-file requests, as QSEE's GPFS listener (0x7000)
 * gets them.
 *
 * The app writes and reads its encrypted database with qsee_fts_write_file and
 * qsee_fts_read_file, which send absolute paths with the commands 0 to 3
 * (read, write, remove, rename); everything else it does goes to the file
 * listener (chipone-files.h). qseecom-secure-storage owns 0x7000, so it serves
 * these, for the database and its backup alone. */
#ifndef CHIPONE_GPFS_H
#define CHIPONE_GPFS_H
#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include "gpfs_msg.h"

#define CHIPONE_DB_DIR		"/var/lib/phonewave-fingerprint/chipone"
#define CHIPONE_GP_LIMIT	(16u * 1024 * 1024)

/* "user_data" or "user_data.bak" for one of the app's paths, or NULL. */
static const char *chipone_gp_name(const char *path)
{
	static const char *const names[] = { "user_data", "user_data.bak" };
	size_t base = sizeof(CHIPONE_DB_DIR) - 1;

	if (!memchr(path, 0, TZ_CM_MAX_NAME_LEN) ||
	    strncmp(path, CHIPONE_DB_DIR "/", base + 1))
		return NULL;
	for (size_t i = 0; i < 2; i++)
		if (!strcmp(path + base + 1, names[i]))
			return names[i];
	return NULL;
}

/* Whether a request is the app's. Every layout has a path at offset 4. */
static bool chipone_gp_request(const void *memory)
{
	uint32_t cmd;

	memcpy(&cmd, memory, sizeof(cmd));
	return cmd <= 3 && chipone_gp_name((const char *)memory + 4);
}

static int chipone_gp_open(int dir, const char *name, int flags)
{
	int fd = openat(dir, name, flags | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0600);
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

/* Answers one of the app's requests in place; dir is CHIPONE_DB_DIR, or
 * negative with errno set. Returns the error the app is given. */
static int chipone_gp_serve(int dir, void *memory, size_t size, uint32_t *moved)
{
	const size_t head = offsetof(tz_gpfile_write_req_t, buf);
	uint8_t *b = memory;
	tz_gpfile_read_req_t r;
	tz_gpfile_rename_req_t names;
	int error = 0, fd = -1;

	*moved = 0;
	if (size < sizeof(tz_gpfile_write_req_t))
		return EINVAL;
	memcpy(&r, b, sizeof(r));
	memcpy(&names, b, sizeof(names));
	const char *name = chipone_gp_name(r.pathname);

	if (dir < 0) {
		error = errno ? errno : EIO;
	} else if (!name) {
		error = EACCES;
	} else if (r.cmd_id < 2 && (r.offset < 0 || r.count > size - head ||
				    (uint32_t)r.offset > CHIPONE_GP_LIMIT - r.count)) {
		error = EINVAL;
	} else if (r.cmd_id == 1) {
		/* From the start is a new file, as stock's service has it. The
		 * backup flag goes unused: the app keeps its own. */
		fd = chipone_gp_open(dir, name, O_WRONLY | O_CREAT);
		if (fd < 0 || (!r.offset && ftruncate(fd, 0)))
			error = errno;
		while (!error && *moved < r.count) {
			ssize_t n = pwrite(fd, b + head + *moved, r.count - *moved,
					   (off_t)r.offset + *moved);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				error = n ? errno : EIO;
			else
				*moved += (uint32_t)n;
		}
		if (!error && (fsync(fd) || fsync(dir)))
			error = errno;
	} else if (r.cmd_id == 0) {
		fd = chipone_gp_open(dir, name, O_RDONLY);
		if (fd < 0)
			error = errno;
		memset(b, 0, size);
		while (!error && *moved < r.count) {
			ssize_t n = pread(fd, b + offsetof(tz_gpfile_read_rsp_t, buf) + *moved,
					  r.count - *moved, (off_t)r.offset + *moved);
			if (n < 0 && errno == EINTR)
				continue;
			if (n < 0)
				error = errno;
			if (n <= 0)
				break;
			*moved += (uint32_t)n;
		}
	} else {
		const char *to = r.cmd_id == 3 ? chipone_gp_name(names.to) : NULL;
		if (r.cmd_id == 3 && !to)
			error = EACCES;
		else if (to ? renameat(dir, name, dir, to) : unlinkat(dir, name, 0))
			error = errno;
		else if (fsync(dir))
			error = errno;
	}
	if (fd >= 0)
		close(fd);

	if (error)
		*moved = 0;
	if (error || r.cmd_id)
		memset(b, 0, size);
	uint32_t reply[3] = { r.cmd_id, (uint32_t)error, *moved };
	memcpy(b, reply, sizeof(reply));
	return error;
}
#endif
