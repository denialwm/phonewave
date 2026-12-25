/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for FPC sensors on Qualcomm QSEECOM
 * (/dev/fpc_qsee). The kernel already loaded the TA; this process only
 * sends TAC pages, pulses reset, waits for the interrupt GPIO, and serves
 * listeners 0xa, 0x7000 and 0x0b on /dev/fpc_qsee_listener *before*
 * bio_init so QSEE never wedges. Template DB lives under
 * /var/lib/phonewave-fingerprint/fpc/. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fpc_qsee.h>
#include <linux/qcom_qseecom.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define GOODIX_NATIVE_GROUP	941003u

static volatile sig_atomic_t worker_stopping;

#include "goodix-authorization.h"

#define FPC_QSEE_DEVICE		"/dev/fpc_qsee"
#define FPC_LISTENER_DEVICE	"/dev/fpc_qsee_listener"
#define FPC_QSEECOM_DEVICE	"/dev/qseecom_app"
#define FPC_KEYMASTER_APP	"keymaster64"
#define FPC_KM_GET_AUTH_KEY	0x205u
#define FPC_AUTH_TYPE_FP	2u

#define FPC_DB_DIR		"/var/lib/phonewave-fingerprint/fpc"
#define FPC_DB_PATH		FPC_DB_DIR "/user_0.db"
#define FPC_SFS_DIR		FPC_DB_DIR "/sfs"
#define FPC_POSIX_DIR		FPC_DB_DIR "/posix"
#define FPC_RUNTIME		"/run/phonewave-fingerprint"
#define FPC_SOCKET		FPC_RUNTIME "/worker.sock"
#define FPC_CMD_DEFAULT_LEN	0x70u
/*
 * /dev/fpc_qsee ioctl data[] is FPC_QSEE_PAGE_SIZE (4 KiB). Linux _IOWR
 * size is 14 bits, so the 512 KiB QSEE shared page cannot be copied in
 * one ioctl. fpc_ta_db cmd 16/17 copy min(chunk, remaining) at +12 and
 * return the new remaining as TAC; chunk+12 must fit in the ioctl page.
 */
#define FPC_DB_HDR		12u
#define FPC_DB_CHUNK_MAX	(FPC_QSEE_PAGE_SIZE - FPC_DB_HDR)
#define FPC_MAX_TEMPLATES	20u
#define FPC_FS_ID		0xau
#define FPC_GPFS_ID		0x7000u
#define FPC_TIME_ID		0x0bu
#define FPC_FS_HANDLES		16
#define FPC_NAME_MAX		256
#define FPC_GPFS_FILE_MAX	(4u * 1024u * 1024u)

struct fpc_ctx {
	int fp_fd;
	int lst_fd;
	int ctrl_fd;
	pthread_t lst_thread;
	bool lst_started;
	int posix_root;
	int sfs_root;
	int posix_fds[FPC_FS_HANDLES];
	int last_fs_errno;
	bool powered;
	bool sensor_ready;
	bool bio_ready;
	bool db_loaded;
	bool db_dirty;
	bool broken;
	bool resident;
	FILE *records;
};

static int64_t monotonic_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void resident_notify(const char *msg)
{
	const char *path = getenv("NOTIFY_SOCKET");
	struct sockaddr_un addr = { .sun_family = AF_UNIX };

	if (!path || !*path || strlen(path) >= sizeof(addr.sun_path))
		return;
	size_t len = strlen(path);
	memcpy(addr.sun_path, path, len + 1);
	if (path[0] == '@')
		addr.sun_path[0] = '\0';
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		sendto(fd, msg, strlen(msg), MSG_NOSIGNAL,
		       (const struct sockaddr *)&addr,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len +
				   (path[0] != '@')));
		close(fd);
	}
}

static void on_signal(int sig)
{
	(void)sig;
	worker_stopping = 1;
}

static void put32(uint8_t *p, uint32_t v)
{
	memcpy(p, &v, 4);
}

static uint32_t get32(const uint8_t *p)
{
	uint32_t v;
	memcpy(&v, p, 4);
	return v;
}

static uint64_t get64(const uint8_t *p)
{
	uint64_t v;
	memcpy(&v, p, 8);
	return v;
}

static int emit_line(struct fpc_ctx *f, const char *line)
{
	return fprintf(f->records, "%s\n", line) < 0 || fflush(f->records) ? -EPIPE : 0;
}

static int ensure_dir(const char *path)
{
	if (!mkdir(path, 0700) || errno == EEXIST)
		return 0;
	return -errno;
}

static int open_private_dir(const char *path)
{
	int fd;
	if (ensure_dir("/var/lib/phonewave-fingerprint") || ensure_dir(FPC_DB_DIR) ||
	    ensure_dir(path))
		return -1;
	fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0)
		return -1;
	struct stat st;
	if (fstat(fd, &st) || !S_ISDIR(st.st_mode) || st.st_uid || (st.st_mode & 077)) {
		close(fd);
		errno = EACCES;
		return -1;
	}
	return fd;
}

static int name_ok_comp(const char *s, size_t n)
{
	if (!n || n >= FPC_NAME_MAX)
		return 0;
	for (size_t i = 0; i < n; i++) {
		unsigned char c = (unsigned char)s[i];
		if ((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
		    (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '+' || c == '.')
			continue;
		return 0;
	}
	if (s[0] == '.' && (n == 1 || (n == 2 && s[1] == '.')))
		return 0;
	return 1;
}

/* GPFS paths are two components: dir/file. Persist vs data is the command. */
static int gpfs_names(const char *path, char dir[FPC_NAME_MAX], char file[FPC_NAME_MAX])
{
	size_t n = strnlen(path, FPC_NAME_MAX);
	if (!n || n == FPC_NAME_MAX)
		return -EINVAL;
	const char *slash = memchr(path, '/', n);
	if (!slash || slash == path || memchr(slash + 1, '/', n - (size_t)(slash - path) - 1))
		return -EACCES;
	size_t a = (size_t)(slash - path), b = n - a - 1;
	if (!name_ok_comp(path, a) || !name_ok_comp(slash + 1, b))
		return -EACCES;
	memcpy(dir, path, a);
	dir[a] = 0;
	memcpy(file, slash + 1, b);
	file[b] = 0;
	return 0;
}

static int sfs_dir(struct fpc_ctx *f, const char *name, int create)
{
	if (create && mkdirat(f->sfs_root, name, 0700) && errno != EEXIST)
		return -1;
	int fd = openat(f->sfs_root, name, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	struct stat st;
	if (fd >= 0 && (fstat(fd, &st) || st.st_uid || (st.st_mode & 077))) {
		close(fd);
		errno = EACCES;
		return -1;
	}
	return fd;
}

static int time_dispatch(uint8_t *b, uint32_t size)
{
	if (size < 44)
		return -EINVAL;
	uint32_t cmd = get32(b);
	memset(b, 0, size);
	put32(b, cmd);
	struct timespec ts = { 0, 0 };
	if (clock_gettime(CLOCK_REALTIME, &ts) || ts.tv_sec < 0 ||
	    ts.tv_nsec < 0 || ts.tv_nsec >= 1000000000L) {
		put32(b + 4, (uint32_t)-1);
		put32(b + 12, (uint32_t)-1);
		fprintf(stderr, "fpc-qsee-worker: TIME cmd=0x%x clock invalid\n", cmd);
		return 0;
	}
	if (cmd == 0x303u) {
		struct tm gm;
		if (gmtime_r(&ts.tv_sec, &gm)) {
			int32_t fields[9] = { gm.tm_sec, gm.tm_min, gm.tm_hour, gm.tm_mday,
					      gm.tm_mon, gm.tm_year, gm.tm_wday, gm.tm_yday,
					      gm.tm_isdst };
			for (unsigned i = 0; i < 9; i++)
				put32(b + 4 + i * 4, (uint32_t)fields[i]);
			put32(b + 40, 0);
		} else {
			put32(b + 40, (uint32_t)-1);
		}
	} else if (cmd == 0x304u) {
		uint64_t ms = (uint64_t)ts.tv_sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
		memcpy(b + 4, &ms, 8);
	} else if (cmd == 0x306u) {
		put32(b + 4, 0);
	} else {
		put32(b + 4, (uint32_t)ts.tv_sec);
		put32(b + 8, (uint32_t)ts.tv_nsec);
		put32(b + 12, 0);
	}
	return 0;
}

static int gpfs_dispatch(struct fpc_ctx *f, uint8_t *b, uint32_t size)
{
	if (size < 16)
		return -EINVAL;
	uint32_t cmd = get32(b);
	/* TZ_GPFS_MSG_CMD_GPFS_VERSION = 12 */
	if (cmd == 12) {
		memset(b, 0, size);
		put32(b, cmd);
		put32(b + 4, 2);
		return 0;
	}
	char dir[FPC_NAME_MAX], file[FPC_NAME_MAX];
	const char *path = (const char *)(b + 4);
	int err = ENOSYS;
	uint32_t moved = 0;
	int src = -1, d = -1;
	int write = (cmd == 5 || cmd == 9);

	uint8_t *req = malloc(size);
	if (!req)
		return -ENOMEM;
	memcpy(req, b, size);
	memset(b, 0, size);
	put32(b, cmd);
	path = (const char *)(req + 4);

	if (cmd == 6 || cmd == 7 || cmd == 10 || cmd == 11) {
		int ret = gpfs_names(path, dir, file);
		if (ret) {
			err = -ret;
			goto done;
		}
		d = sfs_dir(f, dir, 0);
		if (d < 0) {
			err = errno;
			goto done;
		}
		if (cmd == 6 || cmd == 10) {
			if (unlinkat(d, file, 0) && errno != ENOENT) {
				err = errno;
				goto done;
			}
			(void)fsync(d);
			err = 0;
			goto done;
		}
		char to_dir[FPC_NAME_MAX], to_file[FPC_NAME_MAX];
		ret = gpfs_names((const char *)(req + 4 + FPC_NAME_MAX), to_dir, to_file);
		if (ret) {
			err = -ret;
			goto done;
		}
		if (strcmp(dir, to_dir)) {
			err = EXDEV;
			goto done;
		}
		if (renameat(d, file, d, to_file) || fsync(d)) {
			err = errno;
			goto done;
		}
		err = 0;
		goto done;
	}
	if (cmd != 4 && cmd != 5 && cmd != 8 && cmd != 9)
		goto done;
	int ret = gpfs_names(path, dir, file);
	if (ret) {
		err = -ret;
		goto done;
	}
	int32_t offset = (int32_t)get32(req + 4 + FPC_NAME_MAX);
	uint32_t count = get32(req + 4 + FPC_NAME_MAX + 4);
	if (offset < 0 || (uint64_t)offset + count > FPC_GPFS_FILE_MAX) {
		err = EINVAL;
		goto done;
	}
	d = sfs_dir(f, dir, write);
	if (d < 0) {
		err = errno;
		goto done;
	}
	src = openat(d, file, (write ? O_RDWR : O_RDONLY) | O_CLOEXEC | O_NOFOLLOW |
				      (write ? O_CREAT : 0),
		     0600);
	if (src < 0) {
		err = errno;
		goto done;
	}
	if (write) {
		const uint8_t *payload = req + 4 + FPC_NAME_MAX + 12;
		if (4u + FPC_NAME_MAX + 12u + count > size) {
			err = EINVAL;
			goto done;
		}
		size_t left = count;
		off_t off = offset;
		while (left) {
			ssize_t n = pwrite(src, payload, left, off);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0) {
				err = n < 0 ? errno : EIO;
				goto done;
			}
			payload += (size_t)n;
			off += n;
			left -= (size_t)n;
			moved += (uint32_t)n;
		}
		(void)fsync(src);
		(void)fsync(d);
	} else {
		while (moved < count) {
			ssize_t n = pread(src, b + 12 + moved, count - moved,
					  (off_t)offset + moved);
			if (n < 0 && errno == EINTR)
				continue;
			if (n < 0) {
				err = errno;
				goto done;
			}
			if (!n)
				break;
			moved += (uint32_t)n;
		}
	}
	err = 0;
done:
	if (src >= 0)
		close(src);
	if (d >= 0)
		close(d);
	put32(b, cmd);
	put32(b + 4, (uint32_t)err);
	if (!err)
		put32(b + 8, moved);
	if (err)
		fprintf(stderr, "fpc-qsee-worker: GPFS cmd=%u err=%d bytes=%u\n", cmd, err,
			err ? 0 : moved);
	explicit_bzero(req, size);
	free(req);
	return 0;
}

static int posix_resolve(struct fpc_ctx *f, const char *path, int create_dirs, char *out,
			 size_t out_len)
{
	if (!path || path[0] != '/' || !memchr(path, 0, FPC_NAME_MAX))
		return -EACCES;
	char tmp[FPC_NAME_MAX];
	snprintf(tmp, sizeof(tmp), "%s", path);
	char *save = NULL;
	char *tok = strtok_r(tmp, "/", &save);
	int dir = dup(f->posix_root);
	if (dir < 0)
		return -errno;
	char rel[FPC_NAME_MAX] = { 0 };
	while (tok) {
		char *next = strtok_r(NULL, "/", &save);
		if (!name_ok_comp(tok, strlen(tok))) {
			close(dir);
			return -EACCES;
		}
		if (rel[0])
			strncat(rel, "/", sizeof(rel) - strlen(rel) - 1);
		strncat(rel, tok, sizeof(rel) - strlen(rel) - 1);
		if (next && create_dirs)
			(void)mkdirat(dir, tok, 0700);
		if (next) {
			int nd = openat(dir, tok, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
			close(dir);
			if (nd < 0)
				return -errno;
			dir = nd;
		} else {
			snprintf(out, out_len, "%s", tok);
			close(dir);
			return 0;
		}
		tok = next;
	}
	close(dir);
	return -EINVAL;
}

static int posix_open_leaf(struct fpc_ctx *f, const char *path, int flags, int mode)
{
	char leaf[FPC_NAME_MAX];
	int create = (flags & O_CREAT) != 0;
	int e = posix_resolve(f, path, create, leaf, sizeof(leaf));
	if (e)
		return e;
	/* Walk again to the parent. */
	char tmp[FPC_NAME_MAX];
	snprintf(tmp, sizeof(tmp), "%s", path);
	char *save = NULL, *tok = strtok_r(tmp, "/", &save);
	int dir = dup(f->posix_root);
	if (dir < 0)
		return -errno;
	while (tok) {
		char *next = strtok_r(NULL, "/", &save);
		if (!next)
			break;
		if (create)
			(void)mkdirat(dir, tok, 0700);
		int nd = openat(dir, tok, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
		close(dir);
		if (nd < 0)
			return -errno;
		dir = nd;
		tok = next;
	}
	int fd = openat(dir, leaf, flags | O_CLOEXEC | O_NOFOLLOW, mode);
	int err = fd < 0 ? -errno : 0;
	close(dir);
	if (err)
		return err;
	return fd;
}

static int posix_slot(struct fpc_ctx *f)
{
	for (int i = 0; i < FPC_FS_HANDLES; i++)
		if (f->posix_fds[i] < 0)
			return i;
	errno = EMFILE;
	return -1;
}

static int posix_fd(struct fpc_ctx *f, int handle)
{
	int idx = handle - 100;
	if (idx < 0 || idx >= FPC_FS_HANDLES || f->posix_fds[idx] < 0) {
		errno = EBADF;
		return -1;
	}
	return f->posix_fds[idx];
}

static int fs_dispatch(struct fpc_ctx *f, uint8_t *b, uint32_t size)
{
	if (size < 8)
		return -EINVAL;
	uint32_t cmd = get32(b);
	int ret = -1;
	size_t result_off = 4;
	uint8_t *req = malloc(size);
	if (!req)
		return -ENOMEM;
	memcpy(req, b, size);
	memset(b, 0, size);
	put32(b, cmd);

	switch (cmd) {
	case 0x202: { /* OPEN */
		const char *path = (const char *)(req + 4);
		int flags = (int)get32(req + 4 + FPC_NAME_MAX);
		int slot = posix_slot(f);
		if (slot < 0)
			break;
		int fd = posix_open_leaf(f, path, flags, 0600);
		if (fd < 0)
			break;
		f->posix_fds[slot] = fd;
		ret = slot + 100;
		break;
	}
	case 0x204: { /* CREAT */
		const char *path = (const char *)(req + 4);
		uint32_t mode = get32(req + 4 + FPC_NAME_MAX);
		int slot = posix_slot(f);
		if (slot < 0)
			break;
		int fd = posix_open_leaf(f, path, O_CREAT | O_WRONLY | O_TRUNC, (int)mode);
		if (fd < 0)
			break;
		f->posix_fds[slot] = fd;
		ret = slot + 100;
		break;
	}
	case 0x205: { /* READ */
		int handle = (int)get32(req + 4);
		uint32_t count = get32(req + 8);
		int fd = posix_fd(f, handle);
		result_off = 4 + 20000; /* TZ_CM_MAX_DATA_LEN then ret; clamp below */
		if (result_off + 4 > size)
			result_off = size - 4;
		if (fd < 0)
			break;
		if (count > size - 8)
			count = size - 8;
		ret = (int)read(fd, b + 4, count);
		break;
	}
	case 0x206: { /* WRITE */
		int handle = (int)get32(req + 4);
		int fd = posix_fd(f, handle);
		if (fd < 0)
			break;
		/* pathname-less: fd, buf[20000], count. Too large to parse strictly;
		 * count is last u32. */
		uint32_t count = get32(req + size - 4);
		if (count > 20000)
			count = 20000;
		if (8 + count > size)
			count = size > 8 ? size - 8 : 0;
		ret = (int)write(fd, req + 8, count);
		break;
	}
	case 0x207: { /* CLOSE */
		int handle = (int)get32(req + 4);
		int fd = posix_fd(f, handle);
		if (fd < 0)
			break;
		ret = close(fd);
		f->posix_fds[handle - 100] = -1;
		break;
	}
	case 0x208: { /* LSEEK */
		int handle = (int)get32(req + 4);
		int32_t offset = (int32_t)get32(req + 8);
		int whence = (int)get32(req + 12);
		int fd = posix_fd(f, handle);
		if (fd < 0)
			break;
		ret = (int)lseek(fd, offset, whence);
		break;
	}
	case 0x20c: { /* FSTAT */
		int handle = (int)get32(req + 4);
		int fd = posix_fd(f, handle);
		struct stat st;
		if (fd < 0)
			break;
		ret = fstat(fd, &st);
		if (!ret) {
			put32(b + 8, st.st_mode);
			put32(b + 12, 1);
			memcpy(b + 24, &st.st_size, 8);
		}
		break;
	}
	case 0x210: { /* MKDIR */
		const char *path = (const char *)(req + 4);
		char leaf[FPC_NAME_MAX];
		int e = posix_resolve(f, path, 1, leaf, sizeof(leaf));
		if (e) {
			errno = -e;
			break;
		}
		char tmp[FPC_NAME_MAX];
		snprintf(tmp, sizeof(tmp), "%s", path);
		char *save = NULL, *tok = strtok_r(tmp, "/", &save);
		int dir = dup(f->posix_root);
		if (dir < 0)
			break;
		while (tok) {
			char *next = strtok_r(NULL, "/", &save);
			if (!next) {
				ret = mkdirat(dir, tok, 0700);
				if (ret && errno == EEXIST)
					ret = 0;
				close(dir);
				tok = NULL;
				break;
			}
			(void)mkdirat(dir, tok, 0700);
			int nd = openat(dir, tok, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
			close(dir);
			if (nd < 0) {
				ret = -1;
				break;
			}
			dir = nd;
			tok = next;
		}
		break;
	}
	case 0x20a: /* UNLINK */
	case 0x211: { /* REMOVE */
		const char *path = (const char *)(req + 4);
		char leaf[FPC_NAME_MAX];
		int e = posix_resolve(f, path, 0, leaf, sizeof(leaf));
		if (e) {
			errno = -e;
			break;
		}
		char tmp[FPC_NAME_MAX];
		snprintf(tmp, sizeof(tmp), "%s", path);
		char *save = NULL, *tok = strtok_r(tmp, "/", &save);
		int dir = dup(f->posix_root);
		if (dir < 0)
			break;
		while (tok) {
			char *next = strtok_r(NULL, "/", &save);
			if (!next) {
				ret = unlinkat(dir, tok, 0);
				close(dir);
				break;
			}
			int nd = openat(dir, tok, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
			close(dir);
			if (nd < 0) {
				ret = -1;
				break;
			}
			dir = nd;
			tok = next;
		}
		break;
	}
	case 0x216: /* GET_ERRNO */
		ret = f->last_fs_errno;
		break;
	default:
		fprintf(stderr, "fpc-qsee-worker: FS cmd=0x%x unsupported\n", cmd);
		free(req);
		return 0;
	}
	if (ret < 0)
		f->last_fs_errno = errno;
	if (result_off + 4 <= size)
		put32(b + result_off, (uint32_t)ret);
	else
		put32(b + 4, (uint32_t)ret);
	if (ret < 0)
		fprintf(stderr, "fpc-qsee-worker: FS cmd=0x%x ret=%d errno=%d\n", cmd, ret,
			f->last_fs_errno);
	free(req);
	return 0;
}

static void *listener_thread(void *arg)
{
	struct fpc_ctx *f = arg;
	int fd = f->lst_fd;
	/* GPFS messages are 504 KiB; FS is 20 KiB. Kernel copies the registered
	 * TZ buffer out to userspace. */
	size_t cap = sizeof(struct fpc_qsee_listener_hdr) + 504u * 1024u;
	uint8_t *buf = malloc(cap);
	if (!buf) {
		fprintf(stderr, "fpc-qsee-worker: listener buffer alloc failed\n");
		return NULL;
	}
	prctl(PR_SET_NAME, "fpc-qsee-lst");
	while (!worker_stopping && f->lst_fd >= 0) {
		struct pollfd p = { .fd = fd, .events = POLLIN };
		int pr = poll(&p, 1, 200);
		if (pr < 0) {
			if (errno == EINTR)
				continue;
			if (!worker_stopping)
				fprintf(stderr, "fpc-qsee-worker: listener poll: %s\n",
					strerror(errno));
			break;
		}
		if (!pr)
			continue;
		if (p.revents & (POLLERR | POLLHUP | POLLNVAL))
			break;
		ssize_t n = read(fd, buf, cap);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			if (!worker_stopping)
				fprintf(stderr, "fpc-qsee-worker: listener read: %s\n",
					strerror(errno));
			break;
		}
		if ((size_t)n < sizeof(struct fpc_qsee_listener_hdr))
			continue;
		struct fpc_qsee_listener_hdr hdr;
		memcpy(&hdr, buf, sizeof(hdr));
		if (hdr.size > cap - sizeof(hdr) || sizeof(hdr) + hdr.size > (size_t)n) {
			fprintf(stderr, "fpc-qsee-worker: listener %#x short/oversize %u\n",
				hdr.id, hdr.size);
			continue;
		}
		uint8_t *payload = buf + sizeof(hdr);
		int st = 0;
		if (hdr.id == FPC_GPFS_ID)
			st = gpfs_dispatch(f, payload, hdr.size);
		else if (hdr.id == FPC_FS_ID)
			st = fs_dispatch(f, payload, hdr.size);
		else if (hdr.id == FPC_TIME_ID)
			st = time_dispatch(payload, hdr.size);
		else {
			fprintf(stderr, "fpc-qsee-worker: listener %#x unsupported\n", hdr.id);
			st = -EINVAL;
		}

		size_t reply_len = sizeof(struct fpc_qsee_listener_reply) + hdr.size;
		uint8_t *reply = malloc(reply_len);
		if (!reply)
			break;
		struct fpc_qsee_listener_reply rh = { .id = hdr.id, .status = st };
		memcpy(reply, &rh, sizeof(rh));
		memcpy(reply + sizeof(rh), payload, hdr.size);
		ssize_t w;
		do {
			w = write(fd, reply, reply_len);
		} while (w < 0 && errno == EINTR);
		if (w < 0)
			fprintf(stderr, "fpc-qsee-worker: listener write: %s\n", strerror(errno));
		free(reply);
	}
	free(buf);
	return NULL;
}

static void fpc_stop_listener(struct fpc_ctx *f)
{
	int fd = f->lst_fd;
	f->lst_fd = -1;
	if (fd >= 0)
		close(fd);
	if (f->lst_started) {
		struct timespec ts;
		if (clock_gettime(CLOCK_REALTIME, &ts) == 0) {
			ts.tv_sec += 1;
			if (pthread_timedjoin_np(f->lst_thread, NULL, &ts))
				pthread_detach(f->lst_thread);
		} else {
			pthread_detach(f->lst_thread);
		}
		f->lst_started = false;
	}
}

static int fpc_start_listener(struct fpc_ctx *f)
{
	if (f->lst_started)
		return 0;
	f->lst_fd = open(FPC_LISTENER_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->lst_fd < 0) {
		int err = -errno;
		fprintf(stderr, "fpc-qsee-worker: open %s: %s\n", FPC_LISTENER_DEVICE,
			strerror(-err));
		return err;
	}
	int err = pthread_create(&f->lst_thread, NULL, listener_thread, f);
	if (err) {
		close(f->lst_fd);
		f->lst_fd = -1;
		fprintf(stderr, "fpc-qsee-worker: listener thread: %s\n", strerror(err));
		return -err;
	}
	f->lst_started = true;
	/* Give the thread a chance to block in read() before TAC. */
	usleep(20000);
	return 0;
}

static void fpc_close_session(struct fpc_ctx *f)
{
	fpc_stop_listener(f);
	if (f->fp_fd >= 0) {
		close(f->fp_fd);
		f->fp_fd = -1;
	}
	for (int i = 0; i < FPC_FS_HANDLES; i++) {
		if (f->posix_fds[i] >= 0) {
			close(f->posix_fds[i]);
			f->posix_fds[i] = -1;
		}
	}
	if (f->posix_root >= 0) {
		close(f->posix_root);
		f->posix_root = -1;
	}
	if (f->sfs_root >= 0) {
		close(f->sfs_root);
		f->sfs_root = -1;
	}
}

static int fpc_open_session(struct fpc_ctx *f, const char *firmware_path)
{
	/* Kernel already loaded the TA. firmware_path is optional; we only
	 * require the char devices. */
	(void)firmware_path;
	for (int i = 0; i < FPC_FS_HANDLES; i++)
		f->posix_fds[i] = -1;
	f->posix_root = open_private_dir(FPC_POSIX_DIR);
	f->sfs_root = open_private_dir(FPC_SFS_DIR);
	if (f->posix_root < 0 || f->sfs_root < 0) {
		fprintf(stderr, "fpc-qsee-worker: cannot create template dirs\n");
		fpc_close_session(f);
		return -EACCES;
	}
	f->fp_fd = open(FPC_QSEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->fp_fd < 0) {
		int err = -errno;
		fprintf(stderr, "fpc-qsee-worker: open %s: %s\n", FPC_QSEE_DEVICE,
			strerror(-err));
		fpc_close_session(f);
		return err;
	}
	if (fpc_start_listener(f)) {
		fpc_close_session(f);
		return -EIO;
	}
	return 0;
}

static int fpc_transfer(struct fpc_ctx *f, void *inner, uint32_t inner_len)
{
	if (f->fp_fd < 0 || !inner || !inner_len || inner_len > FPC_QSEE_PAGE_SIZE)
		return -EINVAL;

	struct fpc_qsee_cmd *c = calloc(1, sizeof(*c));
	if (!c)
		return -ENOMEM;
	c->size = FPC_QSEE_PAGE_SIZE;
	memcpy(c->data, inner, inner_len);
	int rc = ioctl(f->fp_fd, FPC_QSEE_IOC_CMD, c);
	if (rc < 0) {
		int err = -errno;
		fprintf(stderr, "fpc-qsee-worker: TAC ioctl failed: %s (group=%u cmd=%u)\n",
			strerror(-err), get32(c->data), get32(c->data + 4));
		f->broken = true;
		explicit_bzero(c, sizeof(*c));
		free(c);
		return err;
	}
	memcpy(inner, c->data, inner_len);
	/* QSEE rsp[0] is ioctl status. BIO_ENROLL writes samples_remaining
	 * at data[+8]; END_ENROL and IDENTIFY write the template id there.
	 * Enroll TAC 6/8 mean progress, not fpc_enrol_status_t. */
	int32_t st = c->status;
	explicit_bzero(c, sizeof(*c));
	free(c);
	return st;
}

static int fpc_simple_cmd(struct fpc_ctx *f, uint32_t target, uint32_t cmd,
			  uint8_t out_buf[FPC_CMD_DEFAULT_LEN])
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, target);
	put32(buf + 4, cmd);
	int rc = fpc_transfer(f, buf, sizeof(buf));
	if (out_buf)
		memcpy(out_buf, buf, sizeof(buf));
	return rc;
}

static int fpc_sensor_cmd(struct fpc_ctx *f, uint32_t cmd)
{
	int rc = fpc_simple_cmd(f, 10, cmd, NULL);
	if (rc < 0) {
		uint32_t u = (uint32_t)rc;
		uint32_t dom = (u >> 26) & 0x1fu;
		int code = rc;
		if (dom != 0 && dom != 0x1fu)
			code = -(int)((u >> 20) & 0x3fu);
		if (code == -17 || code == -14 || code == -13) {
			usleep(10000);
			rc = fpc_simple_cmd(f, 10, cmd, NULL);
		}
	}
	return rc;
}

static int fpc_reset(struct fpc_ctx *f, uint32_t assert)
{
	struct fpc_qsee_reset r = { .assert = assert };
	if (ioctl(f->fp_fd, FPC_QSEE_IOC_RESET, &r) < 0)
		return -errno;
	return 0;
}

static int fpc_wait_irq(struct fpc_ctx *f, uint32_t timeout_ms, int32_t *pending)
{
	struct fpc_qsee_irq q = { .timeout_ms = timeout_ms, .pending = 0 };
	int rc = ioctl(f->fp_fd, FPC_QSEE_IOC_WAIT_IRQ, &q);
	if (pending)
		*pending = q.pending;
	return rc < 0 ? -errno : 0;
}

static void fpc_power_off(struct fpc_ctx *f)
{
	if (!f->powered)
		return;
	if (!f->broken)
		(void)fpc_sensor_cmd(f, 5); /* deep sleep */
	if (!f->broken)
		(void)fpc_reset(f, 1);
	f->powered = false;
}

static int fpc_power_on(struct fpc_ctx *f)
{
	if (f->powered)
		return 0;
	if (fpc_reset(f, 1))
		return -EIO;
	usleep(20000);
	if (fpc_reset(f, 0))
		return -EIO;
	usleep(50000);
	(void)fpc_wait_irq(f, 0, NULL); /* clear idle-high / reset bounce */
	f->powered = true;
	(void)fpc_simple_cmd(f, 12, 0, NULL); /* fpc_ta_common_init; empty build is fine */
	int rc = fpc_sensor_cmd(f, 0); /* sensor_init */
	if (rc) {
		/*
		 * 0x88A2802A: SPI HWID is not 0x1611/0x1621 (fpctuc's two
		 * capacitive entries). Probe/list still work; enroll must not
		 * call bio_init — that path NULL-derefs and SCM -EINVAL wedges QSEE.
		 */
		fprintf(stderr, "fpc-qsee-worker: sensor_init TAC %d (0x%x); enroll unavailable\n",
			rc, (unsigned)rc);
		f->sensor_ready = false;
	} else {
		f->sensor_ready = true;
		rc = fpc_sensor_cmd(f, 5); /* deep sleep */
		if (rc) {
			fpc_power_off(f);
			return -EIO;
		}
	}
	return 0;
}

static void fpc_drain_irq(struct fpc_ctx *f)
{
	(void)fpc_wait_irq(f, 0, NULL);
}

static int read_control_line(struct fpc_ctx *f, char *line, size_t cap, int timeout_ms)
{
	size_t used = 0;
	struct timespec start, now;

	if (clock_gettime(CLOCK_MONOTONIC, &start) < 0)
		return -EIO;

	while (used + 1 < cap) {
		if (worker_stopping)
			return -ECANCELED;
		if (f->resident)
			resident_notify("WATCHDOG=1");
		int wait = timeout_ms;
		if (timeout_ms >= 0) {
			if (clock_gettime(CLOCK_MONOTONIC, &now) < 0)
				return -EIO;
			long elapsed = (now.tv_sec - start.tv_sec) * 1000L +
				       (now.tv_nsec - start.tv_nsec) / 1000000L;
			if (elapsed >= timeout_ms)
				return -ETIMEDOUT;
			wait = (int)(timeout_ms - elapsed);
			if (wait > 500)
				wait = 500;
		} else {
			wait = 500;
		}
		struct pollfd p = { .fd = f->ctrl_fd, .events = POLLIN };
		int r = poll(&p, 1, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;
		if (p.revents & (POLLERR | POLLNVAL))
			return -EIO;
		char c;
		ssize_t n = read(f->ctrl_fd, &c, 1);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -ECANCELED;
		if (c == '\n') {
			line[used] = '\0';
			return 0;
		}
		if ((unsigned char)c < ' ' || (unsigned char)c > '~')
			return -EPROTO;
		line[used++] = c;
	}
	return -EOVERFLOW;
}

static int fpc_qualified_touch(struct fpc_ctx *f)
{
	/* After reset the interrupt line can sit idle-high. WAIT_IRQ pending
	 * is not enough: only sensor status_irq > 0 is a finger. */
	int qual = fpc_sensor_cmd(f, 11);
	if (qual < 0) {
		fprintf(stderr, "fpc-qsee-worker: status_irq failed: %d\n", qual);
		return -EIO;
	}
	return qual > 0 ? 1 : 0;
}

static int fpc_wait_finger_down(struct fpc_ctx *f, bool allow_suspend)
{
	while (!worker_stopping) {
		int rc = fpc_sensor_cmd(f, 3); /* wait_finger_down_arm */
		if (rc != 0) {
			fprintf(stderr, "fpc-qsee-worker: arm finger down failed: %d\n", rc);
			return -EIO;
		}
		fpc_drain_irq(f);
		int32_t pending = 0;
		if (fpc_wait_irq(f, 1, &pending) == 0 && pending) {
			int q = fpc_qualified_touch(f);
			if (q < 0)
				return -EIO;
			if (q > 0)
				return 0;
		}

		while (!worker_stopping) {
			if (f->resident)
				resident_notify("WATCHDOG=1");
			struct pollfd p = { .fd = f->ctrl_fd, .events = POLLIN };
			int r = poll(&p, 1, 0);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0)
				return -errno;
			if (r && (p.revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL))) {
				char cmd[64];
				int cr = read_control_line(f, cmd, sizeof(cmd), 100);
				if (cr < 0)
					return -ECANCELED;
				if (allow_suspend && !strcmp(cmd, "suspend")) {
					fpc_power_off(f);
					if (emit_line(f, "UFW1 suspended") < 0)
						return -EPIPE;
					while (!worker_stopping) {
						cr = read_control_line(f, cmd, sizeof(cmd), -1);
						if (cr < 0)
							return -ECANCELED;
						if (!strcmp(cmd, "resume")) {
							if (fpc_power_on(f) < 0)
								return -EIO;
							if (emit_line(f, "UFW1 resumed") < 0)
								return -EPIPE;
							break;
						}
					}
					break;
				}
				return -ECANCELED;
			}

			if (fpc_wait_irq(f, 400, &pending))
				continue;
			if (!pending)
				continue;
			int q = fpc_qualified_touch(f);
			if (q < 0)
				return -EIO;
			if (q > 0)
				return 0;
			usleep(10000);
			break;
		}
	}
	return -ECANCELED;
}

static int fpc_wait_finger_lost(struct fpc_ctx *f, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;
	int rc = fpc_sensor_cmd(f, 1); /* check_finger_lost */
	if (rc > 0)
		return 0;
	if (rc < 0)
		return -EIO;

	while (!worker_stopping) {
		if (f->resident)
			resident_notify("WATCHDOG=1");
		if (monotonic_ms() >= deadline)
			return -ETIMEDOUT;
		rc = fpc_sensor_cmd(f, 2); /* wait_finger_lost_arm */
		if (rc != 0)
			return -EIO;
		fpc_drain_irq(f);
		{
			struct pollfd p = { .fd = f->ctrl_fd, .events = POLLIN };
			int r = poll(&p, 1, 0);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0)
				return -errno;
			if (r && (p.revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)))
				return -ECANCELED;
			int32_t pending = 0;
			(void)fpc_wait_irq(f, 200, &pending);
		}
		rc = fpc_sensor_cmd(f, 11);
		if (rc < 0)
			return -EIO;
		rc = fpc_sensor_cmd(f, 1);
		if (rc > 0)
			return 0;
		if (rc < 0)
			return -EIO;
		usleep(10000);
	}
	return -ECANCELED;
}

static int fpc_capture_image(struct fpc_ctx *f)
{
	int rc = 1;
	for (int attempt = 0; attempt < 3 && !worker_stopping; attempt++) {
		uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
		put32(buf + 0, 10);
		put32(buf + 4, 4);
		buf[8] = 0;
		put32(buf + 12, 0);
		put32(buf + 20, 1);
		rc = fpc_transfer(f, buf, sizeof(buf));
		if (rc != 1)
			break;
		usleep(15000);
	}
	(void)fpc_sensor_cmd(f, 5);
	return rc;
}

static int fpc_set_gid(struct fpc_ctx *f, uint32_t gid)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, 11);
	put32(buf + 4, 10);
	put32(buf + 8, gid);
	return fpc_transfer(f, buf, sizeof(buf));
}

static int fpc_init_hw_auth(struct fpc_ctx *f)
{
	int qfd = open(FPC_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	if (qfd < 0) {
		/* /dev/qseecom_app is optional (CONFIG_QCOM_QSEECOM_APP).
		 * Probe/list still work; enroll needs a hardware auth token
		 * from keymaster64. */
		fprintf(stderr, "fpc-qsee-worker: %s missing, skipping init_hw_auth\n",
			FPC_QSEECOM_DEVICE);
		return 0;
	}

	struct qcom_qseecom_lookup lk = { 0 };
	memcpy(lk.name, FPC_KEYMASTER_APP, sizeof(FPC_KEYMASTER_APP));
	if (ioctl(qfd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0 || !lk.app_id) {
		int err = errno ? -errno : -ENOENT;
		close(qfd);
		fprintf(stderr, "fpc-qsee-worker: lookup %s failed\n", FPC_KEYMASTER_APP);
		return err;
	}

	uint32_t km_req[16] = { FPC_KM_GET_AUTH_KEY, FPC_AUTH_TYPE_FP };
	uint8_t km_rsp[960] = { 0 };
	struct qcom_qseecom_send s = {
		.app_id = lk.app_id,
		.req_len = sizeof(km_req),
		.rsp_len = sizeof(km_rsp),
		.req_ptr = (uintptr_t)km_req,
		.rsp_ptr = (uintptr_t)km_rsp,
	};
	int rc = ioctl(qfd, QCOM_QSEECOM_IOC_SEND, &s);
	close(qfd);
	if (rc < 0) {
		int err = -errno;
		explicit_bzero(km_rsp, sizeof(km_rsp));
		fprintf(stderr, "fpc-qsee-worker: get_auth_token_key ioctl failed: %d\n", err);
		return err;
	}

	int32_t km_st = (int32_t)get32(km_rsp + 0);
	uint32_t off = get32(km_rsp + 4);
	uint32_t klen = get32(km_rsp + 8);
	if (km_st != 0 || off < 12 || !klen || klen > 512 || off + klen > sizeof(km_rsp)) {
		explicit_bzero(km_rsp, sizeof(km_rsp));
		fprintf(stderr, "fpc-qsee-worker: get_auth_token_key st=%d off=%u klen=%u\n",
			km_st, off, klen);
		return -EIO;
	}

	uint8_t cmd[12 + 512] = { 0 };
	put32(cmd + 0, 3);
	put32(cmd + 4, 5); /* init_hw_auth */
	put32(cmd + 8, klen);
	memcpy(cmd + 12, km_rsp + off, klen);
	explicit_bzero(km_rsp, sizeof(km_rsp));

	rc = fpc_transfer(f, cmd, 12u + klen);
	explicit_bzero(cmd, sizeof(cmd));
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: init_hw_auth failed: %d (0x%x)\n",
			rc, (unsigned)rc);
		return -EIO;
	}
	return 0;
}

/*
 * fpcswt hw_auth cmd 6: set_token_validation_enabled. fpcswe has no
 * disable (cmd 6 is a stub 0xE8A34066) and END_ENROL's
 * validate_incoming_token returns 0xE9134072 when the HMAC key was
 * never installed. Linux fprintd has no Gatekeeper HAT; +8 = FALSE.
 */
static int fpc_disable_token_validation(struct fpc_ctx *f)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, 3);
	put32(buf + 4, 6);
	buf[8] = 0; /* enabled = FALSE */
	int rc = fpc_transfer(f, buf, sizeof(buf));
	if (rc == 0) {
		fprintf(stderr, "fpc-qsee-worker: token validation disabled\n");
		return 0;
	}
	/* Non-fatal: TAC 0 disabled it; stub/unknown TACs (fpcswe 0xE8A34066,
	 * barbet) mean the command is not implemented. Never fail bio_init. */
	static bool warned;
	if (!warned) {
		warned = true;
		fprintf(stderr,
			"fpc-qsee-worker: set_token_validation_enabled unsupported (0x%x); continuing\n",
			(unsigned)rc);
	}
	return 0;
}

static int fpc_bio_init(struct fpc_ctx *f)
{
	if (f->bio_ready)
		return 0;
	if (!f->sensor_ready) {
		fprintf(stderr, "fpc-qsee-worker: refusing bio_init until sensor_init matches HWID\n");
		return -EIO;
	}

	int rc = fpc_simple_cmd(f, 11, 0, NULL);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: bio_init failed: %d (0x%x)\n", rc, (unsigned)rc);
		return -EIO;
	}
	rc = fpc_init_hw_auth(f);
	if (rc != 0)
		return rc;
	(void)fpc_disable_token_validation(f);
	f->bio_ready = true;
	return 0;
}

static int fpc_finish_active_group(struct fpc_ctx *f)
{
	int rc = fpc_set_gid(f, 0);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: post-load set_gid failed: %d\n", rc);
		return -EIO;
	}
	return 0;
}

static int fpc_load_empty_db(struct fpc_ctx *f)
{
	int rc = fpc_simple_cmd(f, 11, 7, NULL);
	if (rc != 0)
		return -EIO;
	return fpc_finish_active_group(f);
}

static int fpc_load_db(struct fpc_ctx *f)
{
	if (f->db_loaded)
		return 0;
	struct stat st;
	if (stat(FPC_DB_PATH, &st) < 0) {
		if (errno != ENOENT)
			return -errno;
		int rc = fpc_load_empty_db(f);
		if (!rc)
			f->db_loaded = true;
		return rc;
	}
	if (st.st_size == 0) {
		int rc = fpc_load_empty_db(f);
		if (!rc)
			f->db_loaded = true;
		return rc;
	}

	size_t total = (size_t)st.st_size;
	if (total > 16u * 1024u * 1024u)
		return -EFBIG;

	uint8_t *blob = malloc(total);
	if (!blob)
		return -ENOMEM;

	int fd = open(FPC_DB_PATH, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0) {
		int e = errno;
		free(blob);
		return -e;
	}
	size_t got = 0;
	while (got < total) {
		ssize_t n = read(fd, blob + got, total - got);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			close(fd);
			free(blob);
			return -EIO;
		}
		got += (size_t)n;
	}
	close(fd);

	uint8_t init_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(init_buf + 0, 4);
	put32(init_buf + 4, 14); /* db_transfer_init */
	put32(init_buf + 12, 1); /* is_load = 1 */
	put32(init_buf + 16, (uint32_t)total);
	int rc = fpc_transfer(f, init_buf, sizeof(init_buf));
	if (rc < 0) {
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		memset(init_buf, 0, sizeof(init_buf));
		put32(init_buf + 0, 4);
		put32(init_buf + 4, 14);
		put32(init_buf + 12, 1);
		put32(init_buf + 16, (uint32_t)total);
		rc = fpc_transfer(f, init_buf, sizeof(init_buf));
	}
	if (rc < 0) {
		free(blob);
		fprintf(stderr, "fpc-qsee-worker: db load init failed: %d\n", rc);
		return -EIO;
	}

	uint8_t *cbuf = calloc(1, FPC_QSEE_PAGE_SIZE);
	if (!cbuf) {
		free(blob);
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		return -ENOMEM;
	}

	uint32_t off = 0;
	uint32_t rem = (uint32_t)total;
	int err = 0;
	while (rem > 0) {
		uint32_t chunk = rem < FPC_DB_CHUNK_MAX ? rem : FPC_DB_CHUNK_MAX;
		memset(cbuf, 0, FPC_QSEE_PAGE_SIZE);
		put32(cbuf + 0, 4);
		put32(cbuf + 4, 17); /* db_load_chunk */
		put32(cbuf + 8, chunk);
		memcpy(cbuf + 12, blob + off, chunk);
		rc = fpc_transfer(f, cbuf, FPC_QSEE_PAGE_SIZE);
		if (rc < 0 || (uint32_t)rc != rem - chunk) {
			fprintf(stderr,
				"fpc-qsee-worker: db load chunk failed: rc=%d want=%u chunk=%u rem=%u\n",
				rc, rem - chunk, chunk, rem);
			err = -EIO;
			break;
		}
		off += chunk;
		rem = (uint32_t)rc;
	}

	free(cbuf);
	free(blob);

	int frc = fpc_simple_cmd(f, 4, 15, NULL); /* db_transfer_finish */
	if (err || frc < 0) {
		fprintf(stderr, "fpc-qsee-worker: db load finish failed: err=%d frc=%d\n",
			err, frc);
		return err ? err : -EIO;
	}
	int g_rc = fpc_finish_active_group(f);
	if (!g_rc)
		f->db_loaded = true;
	return g_rc;
}

static int fpc_store_db(struct fpc_ctx *f)
{
	uint8_t sz_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	int rc = fpc_simple_cmd(f, 4, 6, sz_buf); /* get_db_size */
	if (rc < 0) {
		fprintf(stderr, "fpc-qsee-worker: get_db_size failed: %d\n", rc);
		return -EIO;
	}
	uint32_t total = get32(sz_buf + 8);
	if (total == 0) {
		unlink(FPC_DB_PATH);
		return 0;
	}
	if (total > 16u * 1024u * 1024u)
		return -EFBIG;

	uint8_t init_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(init_buf + 0, 4);
	put32(init_buf + 4, 14); /* db_transfer_init */
	put32(init_buf + 12, 0); /* is_load = 0 */
	put32(init_buf + 16, total);
	rc = fpc_transfer(f, init_buf, sizeof(init_buf));
	if (rc < 0) {
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		memset(init_buf, 0, sizeof(init_buf));
		put32(init_buf + 0, 4);
		put32(init_buf + 4, 14);
		put32(init_buf + 12, 0);
		put32(init_buf + 16, total);
		rc = fpc_transfer(f, init_buf, sizeof(init_buf));
	}
	if (rc < 0) {
		fprintf(stderr, "fpc-qsee-worker: db store init failed: %d\n", rc);
		return -EIO;
	}

	uint8_t *blob = malloc(total);
	if (!blob) {
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		return -ENOMEM;
	}

	uint8_t *cbuf = calloc(1, FPC_QSEE_PAGE_SIZE);
	if (!cbuf) {
		free(blob);
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		return -ENOMEM;
	}

	uint32_t off = 0;
	uint32_t rem = total;
	int err = 0;
	fprintf(stderr, "fpc-qsee-worker: db store %u bytes in %u-byte chunks\n",
		total, FPC_DB_CHUNK_MAX);
	while (rem > 0) {
		uint32_t chunk = rem < FPC_DB_CHUNK_MAX ? rem : FPC_DB_CHUNK_MAX;
		memset(cbuf, 0, FPC_QSEE_PAGE_SIZE);
		put32(cbuf + 0, 4);
		put32(cbuf + 4, 16); /* db_store_chunk */
		put32(cbuf + 8, chunk);
		rc = fpc_transfer(f, cbuf, FPC_QSEE_PAGE_SIZE);
		if (rc < 0 || (uint32_t)rc != rem - chunk) {
			fprintf(stderr,
				"fpc-qsee-worker: db store chunk failed: rc=%d want=%u chunk=%u rem=%u\n",
				rc, rem - chunk, chunk, rem);
			err = -EIO;
			break;
		}
		memcpy(blob + off, cbuf + 12, chunk);
		off += chunk;
		rem = (uint32_t)rc;
	}

	free(cbuf);
	int frc = fpc_simple_cmd(f, 4, 15, NULL); /* db_transfer_finish */
	if (err || frc < 0) {
		fprintf(stderr, "fpc-qsee-worker: db store finish failed: err=%d frc=%d\n",
			err, frc);
		free(blob);
		return err ? err : -EIO;
	}

	mkdir("/var/lib/phonewave-fingerprint", 0700);
	mkdir(FPC_DB_DIR, 0700);

	char tmp_path[256];
	snprintf(tmp_path, sizeof(tmp_path), "%s.tmp", FPC_DB_PATH);
	int fd = open(tmp_path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
	if (fd < 0) {
		int e = errno;
		free(blob);
		return -e;
	}
	size_t put = 0;
	while (put < total) {
		ssize_t n = write(fd, blob + put, total - put);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			err = errno ? -errno : -EIO;
			break;
		}
		put += (size_t)n;
	}
	if (!err && fsync(fd) < 0)
		err = -errno;
	close(fd);
	free(blob);

	if (err || rename(tmp_path, FPC_DB_PATH) < 0) {
		if (!err)
			err = -errno;
		unlink(tmp_path);
		return err;
	}
	fprintf(stderr, "fpc-qsee-worker: db stored %u bytes at %s\n",
		total, FPC_DB_PATH);
	return 0;
}

static int fpc_get_finger_ids(struct fpc_ctx *f, uint32_t ids[FPC_MAX_TEMPLATES],
			      uint32_t *count_out)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, 11);
	put32(buf + 4, 8); /* get_finger_ids */
	put32(buf + 8, FPC_MAX_TEMPLATES);
	int rc = fpc_transfer(f, buf, sizeof(buf));
	if (rc < 0)
		return -EIO;
	/* QTEE fpccet: count at +8, ids at +12. Pixel-style TAC: status at
	 * +8 (already 0 here) and count at +12. */
	uint32_t cnt = get32(buf + 8);
	uint32_t id_off = 12;
	if (cnt == 0) {
		uint32_t alt = get32(buf + 12);
		if (alt && alt <= FPC_MAX_TEMPLATES) {
			cnt = alt;
			id_off = 16;
		}
	}
	if (cnt > FPC_MAX_TEMPLATES)
		cnt = FPC_MAX_TEMPLATES;
	for (uint32_t i = 0; i < cnt; i++)
		ids[i] = get32(buf + id_off + i * 4);
	*count_out = cnt;
	return 0;
}

static int fpc_authorize(struct fpc_ctx *f)
{
	/*
	 * The UFF helper's native records have no "UFW1 challenge" / "hat"
	 * transition. Settings enrolls through fprintd when Gatekeeper is
	 * off, so there is no /run/fingerprint-enroll broker either. Skip
	 * the Android HAT and go to begin_enrol / UFW1 prepared.
	 */
	if (!authorization_available()) {
		fprintf(stderr,
			"fpc-qsee-worker: no enroll broker, skipping authorize_enrol\n");
		return 0;
	}

	(void)fpc_simple_cmd(f, 3, 1, NULL); /* set_auth_challenge(0) */
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	int rc = fpc_simple_cmd(f, 3, 2, buf); /* get_enrol_challenge */
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: get_enrol_challenge failed: %d\n", rc);
		return -EIO;
	}
	uint64_t challenge = get64(buf + 8);
	if (!challenge)
		return -EPROTO;

	uint8_t hat[69] = { 0 };
	rc = worker_authorize(NULL, challenge, hat);
	if (rc) {
		explicit_bzero(hat, sizeof(hat));
		return rc;
	}

	uint8_t auth_buf[12 + sizeof(hat)] = { 0 };
	put32(auth_buf + 0, 3);
	put32(auth_buf + 4, 3); /* authorize_enrol */
	put32(auth_buf + 8, (uint32_t)sizeof(hat));
	memcpy(auth_buf + 12, hat, sizeof(hat));
	rc = fpc_transfer(f, auth_buf, sizeof(auth_buf));
	explicit_bzero(hat, sizeof(hat));
	explicit_bzero(auth_buf, sizeof(auth_buf));
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: authorize_enrol refused: %d\n", rc);
		return -EACCES;
	}
	return 0;
}

static int do_enroll(struct fpc_ctx *f)
{
	int rc = fpc_power_on(f);
	if (rc)
		return rc;
	rc = fpc_bio_init(f);
	if (rc)
		return rc;
	rc = fpc_load_db(f);
	if (rc)
		return rc;
	rc = fpc_authorize(f);
	if (rc)
		return rc;
	rc = fpc_simple_cmd(f, 11, 1, NULL); /* begin_enrol */
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: begin_enrol failed: %d\n", rc);
		return -EIO;
	}

	rc = emit_line(f, "UFW1 prepared");
	if (rc)
		goto abort_enrol;

	uint32_t total = 0;
	uint32_t prev_rem = UINT32_MAX;
	uint32_t last_rem = 1;
	uint32_t fid = 0;

	for (int iter = 0; iter < 100 && !worker_stopping; iter++) {
		char cmd[64];
		rc = read_control_line(f, cmd, sizeof(cmd), 120000);
		if (rc)
			goto abort_enrol;
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort_enrol;
		}

		rc = fpc_wait_finger_down(f, false);
		if (rc)
			goto abort_enrol;

		int cap = fpc_capture_image(f);
		rc = emit_line(f, "UFW1 captured");
		if (rc)
			goto abort_enrol;

		uint32_t sample_code = 3;
		uint32_t rem = last_rem;

		if (cap == 0) {
			uint8_t ebuf[FPC_CMD_DEFAULT_LEN] = { 0 };
			int er = fpc_simple_cmd(f, 11, 2, ebuf); /* BIO_ENROLL */
			if (er < 0) {
				fprintf(stderr, "fpc-qsee-worker: enrol error: %d\n", er);
				rc = -EIO;
				goto abort_enrol;
			}
			/*
			 * fpc_ta_bio_enroll (fpcswe/fpcswt): remaining at +8,
			 * TAC in ioctl status. TAC 6 is "accepted, more
			 * samples" (enrol_status COMPLETED && remaining!=0),
			 * not fpc_enrol_status_t LOW_QUALITY. TAC 8 is
			 * PROGRESS with remaining; 0 with remaining 0 is
			 * done; 7 too similar; 9/10 other reject.
			 */
			rem = get32(ebuf + 8);
			if (rem > 100)
				rem = 100;
			if (er == 0 || rem == 0) {
				rem = 0;
				if (total == 0)
					total = 1;
				sample_code = 0;
			} else if (er == 6 || er == 8 || er == 1 ||
				   (prev_rem != UINT32_MAX && rem < prev_rem)) {
				if (total == 0)
					total = rem + 1;
				if (total > 100)
					total = 100;
				sample_code = 0;
			} else {
				if (total == 0)
					total = rem ? rem + 1 : 10;
				sample_code = 3;
			}
			fprintf(stderr,
				"fpc-qsee-worker: enrol status=%d remaining=%u sample=%u total=%u\n",
				er, rem, sample_code, total);
			prev_rem = rem;
			last_rem = rem;
		} else if (total == 0) {
			total = 10;
			rem = 10;
		}

		if (fprintf(f->records, "UFW1 sample %u %u 0 %u\n",
			    sample_code, rem, total) < 0 ||
		    fflush(f->records)) {
			rc = -EPIPE;
			goto abort_enrol;
		}

		rc = read_control_line(f, cmd, sizeof(cmd), 10000);
		if (rc)
			goto abort_enrol;
		if (strcmp(cmd, "finish")) {
			rc = -EPROTO;
			goto abort_enrol;
		}

		if (sample_code == 0 && rem == 0) {
			uint8_t end_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
			int end_rc = fpc_simple_cmd(f, 11, 3, end_buf); /* end_enrol */
			if (end_rc != 0) {
				fprintf(stderr, "fpc-qsee-worker: end_enrol failed: %d (0x%x) fid_field=%u\n",
					end_rc, (unsigned)end_rc, get32(end_buf + 8));
				return -EIO;
			}
			fid = get32(end_buf + 8);
			fprintf(stderr, "fpc-qsee-worker: end_enrol status=%d fid=%u\n",
				end_rc, fid);
			if (fid == 0)
				return -EIO;
			rc = fpc_store_db(f);
			if (rc)
				return rc;
			if (!f->resident)
				fpc_power_off(f);
			else
				(void)fpc_sensor_cmd(f, 5);
			rc = emit_line(f, "UFW1 cleaned");
			if (rc)
				return rc;
			if (fprintf(f->records, "UFF1 result 0 %u\n", fid) < 0 ||
			    fflush(f->records))
				return -EPIPE;
			return 0;
		}

		rc = fpc_wait_finger_lost(f, -1);
		if (rc)
			goto abort_enrol;
		rc = emit_line(f, "UFW1 idle");
		if (rc)
			goto abort_enrol;
	}
	rc = -ECANCELED;
abort_enrol:
	(void)fpc_simple_cmd(f, 11, 3, NULL);
	if (f->resident)
		(void)fpc_sensor_cmd(f, 5);
	return rc;
}

static int do_verify(struct fpc_ctx *f)
{
	int rc = fpc_power_on(f);
	if (rc)
		return rc;
	rc = fpc_bio_init(f);
	if (rc)
		return rc;
	rc = fpc_load_db(f);
	if (rc)
		return rc;
	(void)fpc_simple_cmd(f, 3, 1, NULL); /* set_auth_challenge(0) */

	rc = emit_line(f, "UFW1 standby");
	if (rc)
		return rc;

	rc = fpc_wait_finger_down(f, true);
	if (rc)
		return rc;

	rc = emit_line(f, "UFW1 down");
	if (rc)
		return rc;

	char cmd[64];
	for (;;) {
		rc = read_control_line(f, cmd, sizeof(cmd), 15000);
		if (rc)
			return rc;
		if (!strcmp(cmd, "suspend")) {
			rc = emit_line(f, "UFW1 suspend-busy");
			if (rc)
				return rc;
			continue;
		}
		if (strcmp(cmd, "capture"))
			return -EPROTO;
		break;
	}

	int cap = fpc_capture_image(f);
	rc = emit_line(f, "UFW1 captured");
	if (rc)
		return rc;

	uint32_t code = 1;
	uint32_t fid = 0;
	int ir = -999;

	if (cap == 0) {
		uint8_t ibuf[FPC_CMD_DEFAULT_LEN] = { 0 };
		ir = fpc_simple_cmd(f, 11, 4, ibuf); /* identify */
		fid = get32(ibuf + 8);
		fprintf(stderr, "fpc-qsee-worker: identify status=%d fid=%u\n", ir, fid);
		if (ir == 0) {
			if (fid != 0) {
				code = 0;
				uint8_t ubuf[FPC_CMD_DEFAULT_LEN] = { 0 };
				if (fpc_simple_cmd(f, 11, 5, ubuf) == 0 &&
				    get32(ubuf + 8) != 0) {
					if (f->resident)
						f->db_dirty = true;
					else
						(void)fpc_store_db(f);
				}
			}
		} else if (ir > 0) {
			code = 3;
		}
	} else {
		code = 3;
	}
	if (cap < 0 || (cap == 0 && ir < 0))
		fprintf(stderr, "fpc-qsee-worker: verify cap=%d (0x%x) ir=%d (0x%x)\n",
			cap, (unsigned)cap, ir, (unsigned)ir);

	if (fprintf(f->records, "UFW1 sample %u 0 %u 0\n", code, fid) < 0 ||
	    fflush(f->records))
		return -EPIPE;

	rc = read_control_line(f, cmd, sizeof(cmd), 10000);
	if (rc)
		return rc;
	if (strcmp(cmd, "finish"))
		return -EPROTO;

	if (code != 0 && !worker_stopping)
		(void)fpc_wait_finger_lost(f, 2500);

	if (!f->resident)
		fpc_power_off(f);
	else
		(void)fpc_sensor_cmd(f, 5);
	rc = emit_line(f, "UFW1 cleaned");
	if (rc)
		return rc;
	if (fprintf(f->records, "UFF1 result %u %u\n", code, fid) < 0 ||
	    fflush(f->records))
		return -EPIPE;
	return 0;
}

static int fpc_operate(struct fpc_ctx *f, const char *op, uint32_t id)
{
	int rc = 0;

	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		if (f->fp_fd < 0)
			return -EBADF;
		rc = fpc_power_on(f);
		if (!rc && !strcmp(op, "open")) {
			rc = fpc_bio_init(f);
			if (!rc)
				rc = fpc_load_db(f);
		}
		if (!f->resident)
			fpc_power_off(f);
		if (!rc)
			rc = emit_line(f, "UFF1 result 0 0");
	} else if (!strcmp(op, "list")) {
		if (f->sensor_ready) {
			rc = fpc_bio_init(f);
			if (!rc)
				rc = fpc_load_db(f);
			if (!rc) {
				uint32_t ids[FPC_MAX_TEMPLATES] = { 0 };
				uint32_t cnt = 0;
				rc = fpc_get_finger_ids(f, ids, &cnt);
				for (uint32_t i = 0; !rc && i < cnt; i++) {
					if (fprintf(f->records, "UFF1 item %u\n", ids[i]) < 0)
						rc = -EPIPE;
				}
			}
		}
		if (!rc)
			rc = emit_line(f, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		if (!id)
			return -EINVAL;
		rc = fpc_bio_init(f);
		if (!rc)
			rc = fpc_load_db(f);
		if (!rc) {
			uint8_t dbuf[FPC_CMD_DEFAULT_LEN] = { 0 };
			put32(dbuf + 0, 11);
			put32(dbuf + 4, 9); /* delete_template */
			put32(dbuf + 8, id);
			if (fpc_transfer(f, dbuf, sizeof(dbuf)) != 0)
				rc = -EIO;
		}
		if (!rc)
			rc = fpc_store_db(f);
		if (!rc)
			rc = emit_line(f, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		if (f->fp_fd < 0)
			return -EBADF;
		rc = do_enroll(f);
	} else if (!strcmp(op, "verify")) {
		if (f->fp_fd < 0)
			return -EBADF;
		rc = do_verify(f);
	} else {
		fprintf(stderr, "fpc-qsee-worker: unknown operation '%s'\n", op);
		rc = -EINVAL;
	}
	return rc;
}

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(FPC_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
}

static int resident_write(int fd, const void *data, size_t size)
{
	const uint8_t *p = data;
	while (size) {
		ssize_t n = send(fd, p, size, MSG_NOSIGNAL);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EPIPE;
		p += (size_t)n;
		size -= (size_t)n;
	}
	return 0;
}

static int parse_template_id(const char *s, uint32_t *id_out)
{
	if (!s || s[0] < '0' || s[0] > '9')
		return -EINVAL;
	errno = 0;
	char *end = NULL;
	unsigned long v = strtoul(s, &end, 10);
	if (errno || !end || *end || !v || v > UINT32_MAX)
		return -EINVAL;
	*id_out = (uint32_t)v;
	return 0;
}

static int resident_parse_request(const char *line, char op_out[16], uint32_t *id_out)
{
	*id_out = 0;
	if (strncmp(line, "UFFC1 ", 6))
		return -EPROTO;
	const char *p = line + 6;
	const char *sp = strchr(p, ' ');
	size_t olen = sp ? (size_t)(sp - p) : strlen(p);
	if (!olen || olen >= 16)
		return -EPROTO;
	memcpy(op_out, p, olen);
	op_out[olen] = '\0';
	if (sp) {
		if (strcmp(op_out, "delete") || parse_template_id(sp + 1, id_out))
			return -EPROTO;
	}
	return 0;
}

static int resident_serve(const char *firmware_path)
{
	if (!runtime_private()) {
		fprintf(stderr, "fpc-qsee-worker: %s is missing or not root-only\n", FPC_RUNTIME);
		return 1;
	}

	int64_t t0 = monotonic_ms();
	struct fpc_ctx f = {
		.fp_fd = -1,
		.lst_fd = -1,
		.ctrl_fd = -1,
		.posix_root = -1,
		.sfs_root = -1,
		.resident = true,
	};

	if (fpc_open_session(&f, firmware_path) < 0)
		return 1;
	if (fpc_power_on(&f) || fpc_bio_init(&f) || fpc_load_db(&f)) {
		fprintf(stderr, "fpc-qsee-worker: resident session init failed\n");
		fpc_power_off(&f);
		fpc_close_session(&f);
		return 1;
	}

	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (listener < 0) {
		fpc_power_off(&f);
		fpc_close_session(&f);
		return 1;
	}

	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, FPC_SOCKET, sizeof(FPC_SOCKET));
	struct stat owned;
	bool bound = false;
	int ret = 1;

	unlink(FPC_SOCKET);
	if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || lstat(FPC_SOCKET, &owned))
		goto done;
	bound = true;
	if (chmod(FPC_SOCKET, 0600) || listen(listener, 4))
		goto done;

	fprintf(stderr, "FPC1511 QSEE resident session ready after %lld ms\n",
		(long long)(monotonic_ms() - t0));
	resident_notify("READY=1\nSTATUS=Holding the FPC1511 QSEE session; sensor asleep between requests");

	while (!worker_stopping) {
		resident_notify("WATCHDOG=1");
		struct pollfd p = { .fd = listener, .events = POLLIN };
		int ready = poll(&p, 1, 1000);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p.revents & (POLLERR | POLLHUP | POLLNVAL)))
			goto done;
		if (!ready)
			continue;

		int client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
		if (client < 0) {
			if (errno == EINTR)
				continue;
			goto done;
		}
		struct ucred peer;
		socklen_t psz = sizeof(peer);
		if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
		    psz != sizeof(peer) || peer.uid) {
			close(client);
			continue;
		}

		f.ctrl_fd = client;
		char line[80];
		char op[16];
		uint32_t id = 0;
		if (read_control_line(&f, line, sizeof(line), 2000) ||
		    resident_parse_request(line, op, &id)) {
			close(client);
			f.ctrl_fd = -1;
			continue;
		}
		int dup_fd = dup(client);
		if (dup_fd < 0) {
			close(client);
			f.ctrl_fd = -1;
			continue;
		}
		FILE *records = fdopen(dup_fd, "w");
		if (!records) {
			close(dup_fd);
			close(client);
			f.ctrl_fd = -1;
			continue;
		}
		f.records = records;
		(void)fpc_operate(&f, op, id);
		fclose(records);
		f.records = NULL;
		close(client);
		f.ctrl_fd = -1;
		if (f.db_dirty && !f.broken) {
			f.db_dirty = false;
			(void)fpc_store_db(&f);
		}
		if (f.broken) {
			fprintf(stderr, "fpc-qsee-worker: QTEE session broken, reopening\n");
			fpc_power_off(&f);
			fpc_close_session(&f);
			f.bio_ready = false;
			f.db_loaded = false;
			f.db_dirty = false;
			f.broken = false;
			if (fpc_open_session(&f, firmware_path) < 0 ||
			    fpc_power_on(&f) || fpc_bio_init(&f) || fpc_load_db(&f)) {
				fprintf(stderr, "fpc-qsee-worker: reopen failed, exiting\n");
				goto done;
			}
		}
	}
	ret = 0;

done:
	close(listener);
	if (bound) {
		struct stat cur;
		if (!lstat(FPC_SOCKET, &cur) && cur.st_dev == owned.st_dev &&
		    cur.st_ino == owned.st_ino)
			unlink(FPC_SOCKET);
	}
	fpc_power_off(&f);
	fpc_close_session(&f);
	return ret;
}

static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(FPC_SOCKET, &node) || !S_ISSOCK(node.st_mode) ||
	    node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, FPC_SOCKET, sizeof(FPC_SOCKET));
	struct ucred peer;
	socklen_t psz = sizeof(peer);
	char exe[80];
	if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) ||
	    getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &psz) ||
	    psz != sizeof(peer) || peer.uid || peer.pid <= 1)
		goto fail;
	snprintf(exe, sizeof(exe), "/proc/%d/exe", peer.pid);
	if (stat("/proc/self/exe", &self) || stat(exe, &server) ||
	    self.st_dev != server.st_dev || self.st_ino != server.st_ino)
		goto fail;
	return fd;
fail:
	close(fd);
	return -1;
}

static int resident_client(int fd, const char *op, const char *id_str, FILE *records)
{
	char req[80];
	int ret = 1;
	int n = snprintf(req, sizeof(req), "UFFC1 %s%s%s\n", op,
			 id_str ? " " : "", id_str ? id_str : "");
	if (n <= 0 || n >= (int)sizeof(req) || resident_write(fd, req, (size_t)n))
		goto done;

	char received[16385] = { 0 };
	size_t total = 0;
	bool cancelled = false;
	bool interactive = !strcmp(op, "verify") || !strcmp(op, "enroll");
	int64_t deadline = INT64_MAX;

	for (;;) {
		if (worker_stopping && !cancelled) {
			shutdown(fd, SHUT_WR);
			cancelled = true;
			deadline = monotonic_ms() + 15000;
		}
		if (monotonic_ms() >= deadline)
			break;
		struct pollfd p[2] = {
			{ .fd = fd, .events = POLLIN },
			{ .fd = cancelled || !interactive ? -1 : STDIN_FILENO, .events = POLLIN },
		};
		int ready = poll(p, 2, 100);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || (p[0].revents & (POLLERR | POLLNVAL)))
			break;
		if (p[0].revents & (POLLIN | POLLHUP)) {
			char buf[1024];
			ssize_t cnt = read(fd, buf, sizeof(buf));
			if (cnt == 0) {
				if (!cancelled && (!strncmp(received, "UFF1 result ", 12) ||
						   strstr(received, "\nUFF1 result ")))
					ret = 0;
				break;
			}
			if (cnt < 0) {
				if (errno == EINTR)
					continue;
				break;
			}
			if ((size_t)cnt > sizeof(received) - 1 - total)
				break;
			memcpy(received + total, buf, (size_t)cnt);
			total += (size_t)cnt;
			if (fwrite(buf, 1, (size_t)cnt, records) != (size_t)cnt ||
			    fflush(records))
				break;
		}
		if (p[1].revents & (POLLIN | POLLHUP)) {
			uint8_t buf[256];
			ssize_t cnt = read(STDIN_FILENO, buf, sizeof(buf));
			if (cnt < 0 && errno == EINTR)
				continue;
			if (cnt <= 0) {
				shutdown(fd, SHUT_WR);
				cancelled = true;
				deadline = monotonic_ms() + 15000;
			} else {
				int failed = resident_write(fd, buf, (size_t)cnt);
				explicit_bzero(buf, sizeof(buf));
				if (failed)
					break;
			}
		}
	}
done:
	shutdown(fd, SHUT_RDWR);
	close(fd);
	return ret;
}

int main(int argc, char **argv)
{
	if (argc < 2) {
		fprintf(stderr,
			"usage: fpc-qsee-worker <probe|open|list|delete|enroll|verify|serve> [firmware] [id]\n");
		return 1;
	}
	const char *op = argv[1];
	if (!strcmp(op, "serve")) {
		const char *firmware = argc >= 3 ? argv[2] : NULL;
		(void)prctl(PR_SET_DUMPABLE, 0);
		struct sigaction sa_serve = { 0 };
		sa_serve.sa_handler = on_signal;
		sigaction(SIGTERM, &sa_serve, NULL);
		sigaction(SIGINT, &sa_serve, NULL);
		sigaction(SIGHUP, &sa_serve, NULL);
		signal(SIGPIPE, SIG_IGN);
		return resident_serve(firmware);
	}
	if (argc < 3) {
		fprintf(stderr,
			"usage: fpc-qsee-worker <probe|open|list|delete|enroll|verify|serve> [firmware] [id]\n");
		return 1;
	}
	const char *firmware = argv[2];
	(void)prctl(PR_SET_DUMPABLE, 0);

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	int rec_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (rec_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0)
		return 2;
	FILE *records = fdopen(rec_fd, "w");
	if (!records) {
		close(rec_fd);
		return 2;
	}

	int resident = resident_connect();
	if (resident >= 0) {
		const char *id_str = (!strcmp(op, "delete") && argc >= 4) ? argv[3] : NULL;
		int status = resident_client(resident, op, id_str, records);
		if (fclose(records))
			status = 1;
		return status ? 1 : 0;
	}

	struct fpc_ctx f = {
		.fp_fd = -1,
		.lst_fd = -1,
		.ctrl_fd = STDIN_FILENO,
		.posix_root = -1,
		.sfs_root = -1,
		.records = records,
	};

	int rc = fpc_open_session(&f, firmware);
	if (!rc) {
		uint32_t id = 0;
		if (!strcmp(op, "delete")) {
			if (argc < 4 || parse_template_id(argv[3], &id))
				rc = -EINVAL;
		}
		if (!rc)
			rc = fpc_operate(&f, op, id);
	}

	fpc_power_off(&f);
	fpc_close_session(&f);
	if (fclose(records))
		rc = -EPIPE;

	return rc ? 1 : 0;
}
