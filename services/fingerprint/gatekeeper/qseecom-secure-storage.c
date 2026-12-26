/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* QSEECOM secure-storage listener service (RPMB 0x2000, GPFS 0x7000 and the
 * clock 0x0b keymaster64 dates new keys with) over /dev/qseecom_app. Reuses
 * goodix/secure-storage.c for protected-file handling, RPMB frame validation
 * (key programming is always refused) and the time. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/bsg.h>
#include <linux/fpc_qsee.h>
#include <linux/qcom_qseecom.h>
#include <poll.h>
#include <pthread.h>
#include <scsi/sg.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/un.h>
#include <unistd.h>
#include "gpfs_msg.h"
#include "secure-storage.h"

#define QSEECOM_APP_DEVICE	"/dev/qseecom_app"
#define QSEECOM_RPMB_LISTENER	0x2000u
#define QSEECOM_GPFS_LISTENER	0x7000u
#define QSEECOM_TIME_LISTENER	0x0bu
#define QSEECOM_RPMB_BUF_SIZE	0x5000u
#define QSEECOM_TIME_BUF_SIZE	(20u * 1024u)
#define LISTENERS		3u
#define FPC_QSEE_LISTENER_DEVICE	"/dev/fpc_qsee_listener"
#define FPC_QSEE_LISTENER_MAX		(504u * 1024u)

static volatile sig_atomic_t stopping;

static void on_stop(int sig)
{
	(void)sig;
	stopping = 1;
}

struct service {
	struct secure_store store;
	int rpmb;
	int lock;
	bool authenticated;
};

struct listener {
	struct service *service;
	uint32_t id;
	uint32_t size;
	int fd;
	pthread_t thread;
	bool started;
};

static int rpmb_io(void *opaque, unsigned opcode, void *data, uint32_t n)
{
	struct service *s = opaque;

	/* Private to secure_rpmb/secure_rpmb_authenticated, which validate
	 * every RPMB frame and refuse key programming. */
	if (opcode != 0xb5 && opcode != 0xa2)
		return -EPERM;

	for (unsigned attempt = 0; attempt < 2; attempt++) {
		uint8_t cdb[12] = { opcode, 0xec, 0, 1 };
		uint8_t sense[96] = { 0 };

		cdb[6] = (uint8_t)(n >> 24);
		cdb[7] = (uint8_t)(n >> 16);
		cdb[8] = (uint8_t)(n >> 8);
		cdb[9] = (uint8_t)n;

		struct sg_io_v4 io = {
			.guard = 'Q',
			.protocol = BSG_PROTOCOL_SCSI,
			.subprotocol = BSG_SUB_PROTOCOL_SCSI_CMD,
			.request_len = 12,
			.request = (uintptr_t)cdb,
			.response = (uintptr_t)sense,
			.max_response_len = sizeof(sense),
			.timeout = 5000,
		};
		if (opcode == 0xb5) {
			io.dout_xfer_len = n;
			io.dout_xferp = (uintptr_t)data;
		} else {
			io.din_xfer_len = n;
			io.din_xferp = (uintptr_t)data;
		}

		int ret = ioctl(s->rpmb, SG_IO, &io);
		if (!ret && !io.device_status && !io.transport_status &&
		    !io.driver_status && !io.info &&
		    (opcode == 0xb5 ? !io.dout_resid : !io.din_resid))
			return 0;

		/* Retry once on initial UFS UNIT ATTENTION for read-only ops;
		 * never retry an authenticated write. */
		unsigned key = (sense[0] & 0x7f) == 0x72 ? sense[1] & 15 : sense[2] & 15;
		bool read_only = opcode == 0xa2 ||
			(n == 512 && ((uint8_t *)data)[510] == 0 &&
			 (((uint8_t *)data)[511] == 2 || ((uint8_t *)data)[511] == 4));
		if (ret || !read_only || key != 6 || io.transport_status || attempt)
			return ret ? -errno : -EIO;
	}
	return -EIO;
}

static void *listener_run(void *arg)
{
	struct listener *l = arg;
	struct service *s = l->service;
	uint8_t *buf = calloc(1, l->size);

	if (!buf) {
		stopping = 1;
		return NULL;
	}

	while (!stopping) {
		struct qcom_qseecom_listener_buf io = {
			.buf_ptr = (uintptr_t)buf,
			.buf_size = l->size,
		};
		if (ioctl(l->fd, QCOM_QSEECOM_IOC_LISTENER_WAIT, &io) < 0) {
			if (errno == EINTR)
				continue;
			if (!stopping) {
				fprintf(stderr, "qseecom secure storage listener=%#x wait errno=%d\n",
					l->id, errno);
				stopping = 1;
			}
			break;
		}

		int ret;
		if (l->id == QSEECOM_RPMB_LISTENER) {
			ret = s->authenticated ?
				secure_rpmb_authenticated(buf, l->size, rpmb_io, s) :
				secure_rpmb(buf, l->size, rpmb_io, s);
		} else if (l->id == QSEECOM_TIME_LISTENER) {
			ret = secure_time(buf, l->size);
		} else {
			ret = secure_gpfs(&s->store, buf, l->size);
		}

		io.status = ret ? -1 : 0;
		if (ioctl(l->fd, QCOM_QSEECOM_IOC_LISTENER_REPLY, &io) < 0) {
			if (!stopping) {
				fprintf(stderr, "qseecom secure storage listener=%#x reply errno=%d\n",
					l->id, errno);
				stopping = 1;
			}
			break;
		}
		explicit_bzero(buf, l->size);
	}

	explicit_bzero(buf, l->size);
	free(buf);
	return NULL;
}

struct fpc_listener {
	struct service *service;
	int fd;
};

static void *fpc_listener_run(void *arg)
{
	struct fpc_listener *l = arg;
	struct service *s = l->service;
	const size_t cap = sizeof(struct fpc_qsee_listener_hdr) + FPC_QSEE_LISTENER_MAX;
	uint8_t *buf = malloc(cap);

	if (!buf) {
		stopping = 1;
		return NULL;
	}

	while (!stopping) {
		struct pollfd p = { .fd = l->fd, .events = POLLIN };
		int r = poll(&p, 1, 200);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			break;
		if (!r)
			continue;

		ssize_t got = read(l->fd, buf, cap);
		if (got < 0) {
			if (errno == EINTR)
				continue;
			if (!stopping)
				fprintf(stderr, "fpc listener read errno=%d\n", errno);
			break;
		}
		if (got < (ssize_t)sizeof(struct fpc_qsee_listener_hdr)) {
			fprintf(stderr, "fpc listener short read=%zd\n", got);
			break;
		}
		struct fpc_qsee_listener_hdr hdr;
		memcpy(&hdr, buf, sizeof(hdr));
		if (hdr.size > FPC_QSEE_LISTENER_MAX ||
		    got != (ssize_t)(sizeof(hdr) + hdr.size)) {
			fprintf(stderr, "fpc listener invalid size=%u read=%zd\n",
				hdr.size, got);
			break;
		}
		uint8_t *payload = buf + sizeof(hdr);
		int ret;
		if (hdr.id == 0x0a)
			ret = secure_fs(s->store.data, payload, hdr.size);
		else if (hdr.id == QSEECOM_GPFS_LISTENER)
			ret = secure_gpfs(&s->store, payload, hdr.size);
		else
			ret = -EINVAL;

		struct fpc_qsee_listener_reply reply = {
			.id = hdr.id,
			.status = ret ? -1 : 0,
		};
		memcpy(buf, &reply, sizeof(reply));
		ssize_t sent = write(l->fd, buf, sizeof(reply) + hdr.size);
		if (sent < 0) {
			if (errno == EINTR)
				continue;
			if (!stopping)
				fprintf(stderr, "fpc listener reply errno=%d\n", errno);
			break;
		}
		explicit_bzero(buf, cap);
	}
	explicit_bzero(buf, cap);
	free(buf);
	return NULL;
}

static int private_directory(const char *path)
{
	if (mkdir(path, 0700) && errno != EEXIST)
		return -1;
	int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	struct stat st;
	if (fd >= 0 && (fstat(fd, &st) || st.st_uid || (st.st_mode & 077))) {
		close(fd);
		errno = EACCES;
		return -1;
	}
	return fd;
}

static int notify_ready(void)
{
	const char *path = getenv("NOTIFY_SOCKET");
	if (!path)
		return 0;
	struct sockaddr_un a = { .sun_family = AF_UNIX };
	size_t n = strlen(path);
	if (!n || n >= sizeof(a.sun_path))
		return -1;
	memcpy(a.sun_path, path, n + 1);
	if (a.sun_path[0] == '@')
		a.sun_path[0] = '\0';
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	ssize_t sent = sendto(fd, "READY=1", 7, MSG_NOSIGNAL, (const struct sockaddr *)&a,
			      (socklen_t)(offsetof(struct sockaddr_un, sun_path) + n + (path[0] != '@')));
	close(fd);
	return sent == 7 ? 0 : -1;
}

static int register_listener(struct listener *l)
{
	l->fd = open(QSEECOM_APP_DEVICE, O_RDWR | O_CLOEXEC);
	if (l->fd < 0)
		return -errno;
	struct qcom_qseecom_listener_reg reg = {
		.listener_id = l->id,
		.buf_size = l->size,
	};
	if (ioctl(l->fd, QCOM_QSEECOM_IOC_REGISTER_LISTENER, &reg) < 0) {
		int err = -errno;
		close(l->fd);
		l->fd = -1;
		return err;
	}
	return 0;
}

int main(int argc, char **argv)
{
	(void)argv;
	if (argc != 1 || geteuid() || prctl(PR_SET_DUMPABLE, 0))
		return 2;

	umask(077);
	struct sigaction action = { .sa_handler = on_stop };
	sigemptyset(&action.sa_mask);
	sigaction(SIGTERM, &action, NULL);
	sigaction(SIGINT, &action, NULL);
	signal(SIGPIPE, SIG_IGN);

	struct service s = {
		.store = { .base = -1, .persist = -1, .data = -1 },
		.rpmb = -1,
		.lock = -1,
	};
	struct listener listeners[LISTENERS] = {
		{ .service = &s, .id = QSEECOM_RPMB_LISTENER, .size = QSEECOM_RPMB_BUF_SIZE, .fd = -1 },
		{ .service = &s, .id = QSEECOM_GPFS_LISTENER, .size = GPFILE_SERVICE_BUF_LEN, .fd = -1 },
		{ .service = &s, .id = QSEECOM_TIME_LISTENER, .size = QSEECOM_TIME_BUF_SIZE, .fd = -1 },
	};
	struct fpc_listener fpc = { .service = &s, .fd = -1 };
	pthread_t fpc_thread;
	bool fpc_started = false;
	int ret = 1;

	s.lock = open("/var/lib/qseecom-secure-storage/listener.lock",
		      O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
	struct stat st;
	if (s.lock < 0 || fstat(s.lock, &st) || !S_ISREG(st.st_mode) || st.st_uid ||
	    st.st_nlink != 1 || (st.st_mode & 077) || flock(s.lock, LOCK_EX | LOCK_NB))
		goto done;

	s.store.base = open("/run/persist/data", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	struct statvfs vfs;
	if (s.store.base < 0 || fstatvfs(s.store.base, &vfs))
		goto done;

	s.authenticated = !(vfs.f_flag & ST_RDONLY);
	if (s.authenticated) {
		s.store.canonical = 1;
		s.store.persist = fcntl(s.store.base, F_DUPFD_CLOEXEC, 3);
	} else {
		s.store.persist = private_directory("/var/lib/qseecom-secure-storage/persist");
	}
	s.store.data = private_directory("/var/lib/qseecom-secure-storage/data");
	if (s.store.persist < 0 || s.store.data < 0)
		goto done;

	s.rpmb = open("/dev/bsg/0:0:0:49476", O_RDWR | O_CLOEXEC | O_NOFOLLOW);
	if (s.rpmb < 0 || fstat(s.rpmb, &st) || !S_ISCHR(st.st_mode))
		goto done;

	for (unsigned int attempt = 0; attempt < 50; attempt++) {
		fpc.fd = open(FPC_QSEE_LISTENER_DEVICE, O_RDWR | O_CLOEXEC);
		if (fpc.fd >= 0 || errno != ENOENT ||
		    access("/sys/firmware/devicetree/base/fingerprint", F_OK))
			break;
		usleep(100000);
	}
	if (fpc.fd >= 0) {
		if (pthread_create(&fpc_thread, NULL, fpc_listener_run, &fpc))
			goto done;
		fpc_started = true;
	}

	for (unsigned i = 0; i < LISTENERS; i++) {
		/* FPC owns 0xa and GPFS. Keep RPMB and TIME on qseecom_app. */
		if (fpc_started && listeners[i].id == QSEECOM_GPFS_LISTENER)
			continue;
		int reg_err = register_listener(&listeners[i]);
		if (reg_err) {
			fprintf(stderr, "qseecom secure storage register listener=%#x err=%d\n",
				listeners[i].id, reg_err);
			goto done;
		}
	}

	for (unsigned i = 0; i < LISTENERS; i++) {
		if (listeners[i].fd < 0)
			continue;
		if (pthread_create(&listeners[i].thread, NULL, listener_run, &listeners[i]))
			goto done;
		listeners[i].started = true;
	}

	if (notify_ready())
		goto done;

	fprintf(stderr, "QSEECom secure storage ready: %s%s\n",
		s.authenticated ?
		"canonical protected-file commit and authenticated RPMB; key programming denied" :
		"private Linux file overlay; stock persist and RPMB read-only",
		fpc_started ? "; FPC listeners 0xa/0x7000 on /dev/fpc_qsee_listener" : "");

	while (!stopping)
		pause();
	ret = 0;

done:
	stopping = 1;
	for (unsigned i = 0; i < LISTENERS; i++) {
		if (listeners[i].started) {
			pthread_kill(listeners[i].thread, SIGTERM);
			pthread_join(listeners[i].thread, NULL);
		}
	}
	if (fpc_started)
		pthread_join(fpc_thread, NULL);
	if (fpc.fd >= 0)
		close(fpc.fd);
	secure_fs_reset();
	for (unsigned i = 0; i < LISTENERS; i++) {
		if (listeners[i].fd >= 0)
			close(listeners[i].fd);
	}
	if (ret)
		fprintf(stderr, "qseecom secure storage startup/transport failure errno=%d\n", errno);
	int fds[] = { s.lock, s.rpmb, s.store.base, s.store.persist, s.store.data };
	for (unsigned i = 0; i < sizeof(fds) / sizeof(*fds); i++) {
		if (fds[i] >= 0)
			close(fds[i]);
	}
	return ret;
}
