// SPDX-License-Identifier: LGPL-2.1-or-later
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include <linux/fpc_qsee.h>

#include "fpc-files.h"

static void put_ok(uint8_t *buf, size_t len, uint32_t cmd, int ret)
{
	memset(buf, 0, len);
	memcpy(buf, &cmd, sizeof(cmd));
	memcpy(buf + 4, &ret, sizeof(ret));
}

static void put_fail(struct fpc_files *f, uint8_t *buf, size_t len, uint32_t cmd, int e)
{
	int minus = -1;

	f->last_errno = e;
	memset(buf, 0, len);
	memcpy(buf, &cmd, sizeof(cmd));
	memcpy(buf + 4, &minus, sizeof(minus));
}

/* A path under f->root built from the request's components: "." is skipped,
 * ".." may only cancel a component the request itself added, and absolute
 * paths are treated as relative to the root. */
static int path_of(struct fpc_files *f, const uint8_t *req, size_t req_len,
		   size_t off, char *out, size_t out_len)
{
	char raw[FPC_FS_NAME + 1];
	char *parts[32];
	size_t depth = 0, i;
	char *save = NULL, *token;
	char joined[PATH_MAX];

	if (off >= req_len)
		return EINVAL;
	snprintf(raw, sizeof(raw), "%s", (const char *)req + off);
	if (!raw[0])
		return EINVAL;
	for (token = strtok_r(raw, "/", &save); token;
	     token = strtok_r(NULL, "/", &save)) {
		if (!strcmp(token, "."))
			continue;
		if (!strcmp(token, "..")) {
			if (!depth)
				return EACCES;
			depth--;
			continue;
		}
		if (depth >= sizeof(parts) / sizeof(parts[0]))
			return ENAMETOOLONG;
		parts[depth++] = token;
	}
	joined[0] = '\0';
	strncat(joined, f->root, sizeof(joined) - 1);
	for (i = 0; i < depth; i++) {
		strncat(joined, "/", sizeof(joined) - strlen(joined) - 1);
		strncat(joined, parts[i], sizeof(joined) - strlen(joined) - 1);
	}
	snprintf(out, out_len, "%s", joined);
	return 0;
}

static int mkdir_parents(const char *path)
{
	char copy[PATH_MAX], *p;

	snprintf(copy, sizeof(copy), "%s", path);
	for (p = copy + 1; *p; p++) {
		if (*p != '/')
			continue;
		*p = '\0';
		if (mkdir(copy, 0700) && errno != EEXIST)
			return -errno;
		*p = '/';
	}
	return 0;
}

static int fd_of(struct fpc_files *f, int32_t tfd)
{
	return tfd >= 0 && tfd < FPC_FS_MAX_FDS ? f->fds[tfd] : -1;
}

size_t fpc_files_handle(struct fpc_files *f, const uint8_t *req, size_t req_len,
			uint8_t *buf, size_t buf_len)
{
	uint32_t cmd;

	if (req_len < 4 || buf_len < 8) {
		put_ok(buf, buf_len, 0, -1);
		return 8;
	}
	memcpy(&cmd, req, sizeof(cmd));

	if (cmd == FS_OPEN || cmd == FS_CREAT) {
		char path[PATH_MAX];
		int32_t v;
		int ofd, tfd, flags, e;

		e = path_of(f, req, req_len, 4, path, sizeof(path));
		if (e) {
			put_fail(f, buf, buf_len, cmd, e);
			return 8;
		}
		memcpy(&v, req + 4 + FPC_FS_NAME, sizeof(v));
		flags = cmd == FS_OPEN
			? v & (O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC | O_APPEND)
			: O_WRONLY | O_CREAT | O_TRUNC;
		if (flags & O_CREAT && mkdir_parents(path)) {
			put_fail(f, buf, buf_len, cmd, errno ? errno : EIO);
			return 8;
		}
		ofd = open(path, flags, 0600);
		if (ofd < 0) {
			put_fail(f, buf, buf_len, cmd, errno);
			return 8;
		}
		tfd = f->next_fd++;
		f->fds[tfd] = ofd;
		put_ok(buf, buf_len, cmd, tfd);
		return 8;
	}
	if (cmd == FS_READ) {
		int32_t tfd;
		uint32_t count;
		ssize_t n;

		memcpy(&tfd, req + 4, sizeof(tfd));
		memcpy(&count, req + 8, sizeof(count));
		memset(buf, 0, buf_len);
		memcpy(buf, &cmd, sizeof(cmd));
		n = read(fd_of(f, tfd), buf + 4,
			 count > FPC_FS_DATA ? FPC_FS_DATA : count);
		if (n < 0) {
			put_fail(f, buf, buf_len, cmd, errno);
			return 8;
		}
		memcpy(buf + 4 + FPC_FS_DATA, &n, sizeof(n));
		return 4 + FPC_FS_DATA + 4;
	}
	if (cmd == FS_WRITE) {
		int32_t tfd;
		uint32_t count;
		ssize_t n;

		memcpy(&tfd, req + 4, sizeof(tfd));
		memcpy(&count, req + 8 + FPC_FS_DATA, sizeof(count));
		n = write(fd_of(f, tfd), req + 8,
			  count > FPC_FS_DATA ? FPC_FS_DATA : count);
		if (n < 0) {
			put_fail(f, buf, buf_len, cmd, errno);
			return 8;
		}
		put_ok(buf, buf_len, cmd, (int)n);
		return 8;
	}
	if (cmd == FS_CLOSE) {
		int32_t tfd;
		int ofd;

		memcpy(&tfd, req + 4, sizeof(tfd));
		ofd = fd_of(f, tfd);
		if (ofd < 0 || close(ofd)) {
			put_fail(f, buf, buf_len, cmd, errno ? errno : EBADF);
			return 8;
		}
		f->fds[tfd] = -1;
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_LSEEK) {
		int32_t tfd, off, wh;
		off_t n;

		memcpy(&tfd, req + 4, sizeof(tfd));
		memcpy(&off, req + 8, sizeof(off));
		memcpy(&wh, req + 12, sizeof(wh));
		n = lseek(fd_of(f, tfd), off, wh);
		if (n < 0) {
			put_fail(f, buf, buf_len, cmd, errno);
			return 8;
		}
		put_ok(buf, buf_len, cmd, (int)n);
		return 8;
	}
	if (cmd == FS_UNLINK || cmd == FS_REMOVE) {
		char path[PATH_MAX];
		int e;

		e = path_of(f, req, req_len, 4, path, sizeof(path));
		if (!e && unlink(path))
			e = errno ? errno : ENOENT;
		if (e) {
			put_fail(f, buf, buf_len, cmd, e);
			return 8;
		}
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_MKDIR) {
		char path[PATH_MAX];
		int e;

		e = path_of(f, req, req_len, 4, path, sizeof(path));
		if (!e && mkdir(path, 0700))
			e = errno ? errno : ENOENT;
		if (e) {
			put_fail(f, buf, buf_len, cmd, e);
			return 8;
		}
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_TESTDIR) {
		char path[PATH_MAX];
		struct stat st;
		int e;

		e = path_of(f, req, req_len, 4, path, sizeof(path));
		if (!e && (stat(path, &st) || !S_ISDIR(st.st_mode)))
			e = errno ? errno : ENOENT;
		if (e) {
			put_fail(f, buf, buf_len, cmd, e);
			return 8;
		}
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_FSYNC) {
		int32_t tfd;

		memcpy(&tfd, req + 4, sizeof(tfd));
		if (fsync(fd_of(f, tfd))) {
			put_fail(f, buf, buf_len, cmd, errno);
			return 8;
		}
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_RENAME) {
		char from[PATH_MAX], to[PATH_MAX];
		int e;

		e = path_of(f, req, req_len, 4, from, sizeof(from));
		if (!e)
			e = path_of(f, req, req_len, 4 + FPC_FS_NAME, to, sizeof(to));
		if (!e && rename(from, to))
			e = errno ? errno : ENOENT;
		if (e) {
			put_fail(f, buf, buf_len, cmd, e);
			return 8;
		}
		put_ok(buf, buf_len, cmd, 0);
		return 8;
	}
	if (cmd == FS_GETERRNO) {
		put_ok(buf, buf_len, cmd, f->last_errno);
		return 8;
	}

	put_fail(f, buf, buf_len, cmd, ENOSYS);
	return 8;
}

static void *fpc_files_thread(void *arg)
{
	struct fpc_files *f = arg;
	uint8_t req[8 + FPC_QSEE_LISTENER_SIZE];
	uint8_t reply[8 + FPC_QSEE_LISTENER_SIZE];

	while (!*f->stop) {
		struct pollfd p = {.fd = f->fd, .events = POLLIN};
		struct fpc_qsee_listener_reply hdr = {
			.id = FPC_FS_LISTENER_ID, .status = 0,
		};
		ssize_t n;
		size_t len;

		if (poll(&p, 1, 100) <= 0)
			continue;
		n = read(f->fd, req, sizeof(req));
		if (n < 8)
			break;
		len = fpc_files_handle(f, req + 8, (size_t)n - 8, reply + 8,
				       sizeof(reply) - 8);
		/* The header tells the kernel the listener was served; the
		 * served call's own result travels in the buffer. */
		memcpy(reply, &hdr, sizeof(hdr));
		if (write(f->fd, reply, 8 + len) < 0)
			break;
	}
	return NULL;
}

int fpc_files_start(struct fpc_files *f, const char *node, const char *root,
		    volatile sig_atomic_t *stop)
{
	size_t i;

	f->fd = open(node, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
	if (f->fd < 0)
		return -errno;
	snprintf(f->root, sizeof(f->root), "%s", root);
	f->next_fd = 3;
	f->last_errno = 0;
	f->stop = stop;
	for (i = 0; i < FPC_FS_MAX_FDS; i++)
		f->fds[i] = -1;
	if (pthread_create(&f->thread, NULL, fpc_files_thread, f)) {
		close(f->fd);
		f->fd = -1;
		return -errno;
	}
	return 0;
}

void fpc_files_stop(struct fpc_files *f)
{
	size_t i;

	if (f->fd < 0)
		return;
	*f->stop = 1;
	pthread_join(f->thread, NULL);
	close(f->fd);
	f->fd = -1;
	for (i = 0; i < FPC_FS_MAX_FDS; i++)
		if (f->fds[i] >= 0) {
			close(f->fds[i]);
			f->fds[i] = -1;
		}
}
