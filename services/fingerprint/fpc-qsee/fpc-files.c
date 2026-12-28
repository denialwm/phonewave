// SPDX-License-Identifier: LGPL-2.1-or-later
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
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
	i = strnlen(f->root, sizeof(f->root));
	if (i >= sizeof(joined))
		return ENAMETOOLONG;
	memcpy(joined, f->root, i);
	joined[i] = '\0';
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
		/* The lowest free slot; 0-2 stay unused as in a process. */
		for (tfd = 3; tfd < FPC_FS_MAX_FDS && f->fds[tfd] >= 0; tfd++)
			;
		if (tfd >= FPC_FS_MAX_FDS) {
			close(ofd);
			put_fail(f, buf, buf_len, cmd, EMFILE);
			return 8;
		}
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

/* ---- The GlobalPlatform secure-file service (listener 0x7000) ----
 *
 * The application's gpFileIO/SFS layer speaks Qualcomm's gpfs_msg.h: the
 * request is {cmd, path[256], offset, count, backup?, data}, the response
 * {cmd, err, count, data}. Operations repeat by modulo four (read, write,
 * remove, rename); 12 asks for the SFS version. Paths arrive absolute and are
 * rooted, sandboxed, exactly like the plain file service's. */
#define GP_PATH_OFF	4
#define GP_OFFSET_OFF	0x104
#define GP_COUNT_OFF	0x108
#define GP_BACKUP_OFF	0x10c
#define GP_DATA_OFF	0x110
#define GP_RSP_DATA	0x0c
#define GP_OP_VERSION	12

static int copy_file(const char *from, const char *to)
{
	char data[4096];
	ssize_t n;
	int in, out;

	in = open(from, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (in < 0)
		return -1;
	out = open(to, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW,
		   0600);
	if (out < 0) {
		close(in);
		return -1;
	}
	while ((n = read(in, data, sizeof(data))) > 0) {
		ssize_t done = 0;

		while (done < n) {
			ssize_t w = write(out, data + done, (size_t)(n - done));

			if (w <= 0) {
				close(in);
				close(out);
				return -1;
			}
			done += w;
		}
	}
	close(in);
	if (n < 0 || fsync(out)) {
		close(out);
		return -1;
	}
	return close(out);
}

static size_t fpc_gpfs_handle(struct fpc_files *f, const uint8_t *req,
			      size_t req_len, uint8_t *buf, size_t buf_len)
{
	uint32_t cmd, count = 0;
	int32_t offset, err = 0;
	char path[PATH_MAX];
	int e;

	if (req_len < GP_PATH_OFF || buf_len < 12)
		return 0;
	memcpy(&cmd, req, sizeof(cmd));

	if (cmd == GP_OP_VERSION) {
		uint32_t version = 2;

		memset(buf, 0, buf_len);
		memcpy(buf, &cmd, sizeof(cmd));
		memcpy(buf + 4, &version, sizeof(version));
		return 12;
	}
	if (cmd > 11) {
		err = EINVAL;
		goto reply;
	}

	e = path_of(f, req, req_len, GP_PATH_OFF, path, sizeof(path));
	if (e) {
		err = e;
		goto reply;
	}

	switch (cmd % 4) {
	case 0: {			/* read */
		int fd;
		ssize_t n;

		if (req_len < GP_COUNT_OFF + 4 || buf_len < GP_RSP_DATA) {
			err = EINVAL;
			break;
		}
		memcpy(&offset, req + GP_OFFSET_OFF, sizeof(offset));
		memcpy(&count, req + GP_COUNT_OFF, sizeof(count));
		if (offset < 0 || count > buf_len - GP_RSP_DATA) {
			err = EINVAL;
			break;
		}
		fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
		if (fd < 0) {
			err = errno;
			break;
		}
		n = pread(fd, buf + GP_RSP_DATA, count, offset);
		if (n < 0)
			err = errno;
		close(fd);
		if (err)
			break;
		count = (uint32_t)n;
		memset(buf, 0, GP_RSP_DATA);
		memcpy(buf, &cmd, sizeof(cmd));
		memcpy(buf + 8, &count, sizeof(count));
		return GP_RSP_DATA + count;
	}
	case 1: {			/* write */
		uint32_t backup;
		int fd;
		ssize_t n;

		if (req_len < GP_DATA_OFF + 4) {
			err = EINVAL;
			break;
		}
		memcpy(&offset, req + GP_OFFSET_OFF, sizeof(offset));
		memcpy(&count, req + GP_COUNT_OFF, sizeof(count));
		memcpy(&backup, req + GP_BACKUP_OFF, sizeof(backup));
		if (offset < 0 || count > req_len - GP_DATA_OFF) {
			err = EINVAL;
			break;
		}
		if (mkdir_parents(path)) {
			err = errno ? errno : EIO;
			break;
		}
		if (backup) {
			char bak[PATH_MAX + 4];

			snprintf(bak, sizeof(bak), "%s.bak", path);
			copy_file(path, bak);	/* best effort */
		}
		fd = open(path, O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
		if (fd < 0) {
			err = errno;
			break;
		}
		n = pwrite(fd, req + GP_DATA_OFF, count, offset);
		if (n < 0)
			err = errno;
		else if ((uint32_t)n != count)
			err = EIO;
		if (!err && fsync(fd))
			err = errno;
		close(fd);
		if (err)
			break;
		if (backup) {
			char bak[PATH_MAX + 4];

			snprintf(bak, sizeof(bak), "%s.bak", path);
			copy_file(path, bak);
		}
		break;
	}
	case 2:				/* remove */
		if (unlink(path) && errno != ENOENT)
			err = errno;
		break;
	case 3: {			/* rename */
		char to[PATH_MAX];

		e = path_of(f, req, req_len, GP_OFFSET_OFF, to, sizeof(to));
		if (e) {
			err = e;
			break;
		}
		if (rename(path, to))
			err = errno;
		break;
	}
	default:
		err = EINVAL;
		break;
	}

reply:
	memset(buf, 0, buf_len < 12 ? buf_len : 12);
	memcpy(buf, &cmd, sizeof(cmd));
	memcpy(buf + 4, &err, sizeof(err));
	if (!err)
		memcpy(buf + 8, &count, sizeof(count));
	return 12;
}

static void *fpc_files_thread(void *arg)
{
	struct fpc_files *f = arg;
	uint8_t *req, *reply;

	req = malloc(8 + FPC_LISTENER_MAX_BUF);
	reply = malloc(8 + FPC_LISTENER_MAX_BUF);
	if (!req || !reply) {
		free(req);
		free(reply);
		return NULL;
	}

	while (!*f->stop) {
		struct pollfd p = {.fd = f->fd, .events = POLLIN};
		struct fpc_qsee_listener_hdr in;
		struct fpc_qsee_listener_reply hdr;
		ssize_t n;
		size_t cap, len;

		int ready = poll(&p, 1, 100);

		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || p.revents & (POLLERR | POLLHUP | POLLNVAL)) {
			fprintf(stderr, "fpc-files: listener poll failed (%s)\n",
				ready < 0 ? strerror(errno) : "hangup");
			goto fail;
		}
		if (!ready)
			continue;
		/* The driver hands a request over only on a complete read; a
		 * failed one leaves it pending for the next. */
		n = read(f->fd, req, 8 + FPC_LISTENER_MAX_BUF);
		if (n < 0 && (errno == EINTR || errno == EAGAIN))
			continue;
		if (n < 8) {
			fprintf(stderr, "fpc-files: listener read failed (%s)\n",
				n < 0 ? strerror(errno) : "short");
			goto fail;
		}
		memcpy(&in, req, sizeof(in));
		cap = in.size;
		if (cap > FPC_LISTENER_MAX_BUF)
			cap = FPC_LISTENER_MAX_BUF;
		if (in.id == FPC_GPFS_LISTENER_ID)
			len = fpc_gpfs_handle(f, req + 8, (size_t)n - 8,
					      reply + 8, cap);
		else
			len = fpc_files_handle(f, req + 8, (size_t)n - 8,
					       reply + 8,
					       cap < FPC_QSEE_LISTENER_SIZE ?
					       cap : FPC_QSEE_LISTENER_SIZE);
		hdr.id = in.id;
		hdr.status = 0;
		memcpy(reply, &hdr, sizeof(hdr));
		if (write(f->fd, reply, 8 + len) < 0) {
			fprintf(stderr, "fpc-files: listener answer failed (%s)\n",
				strerror(errno));
			goto fail;
		}
	}
	goto out;
fail:
	/* Without the file service the application cannot work: stop the
	 * worker, so the helper starts a fresh one. */
	*f->stop = 1;
out:
	free(req);
	free(reply);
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
