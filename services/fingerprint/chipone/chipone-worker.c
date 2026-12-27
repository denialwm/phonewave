/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for Chipone's side capacitive fingerprint sensor on
 * Qualcomm phones whose TrustZone runs it as a legacy QSEE app
 * (/dev/qseecom_app): the Moto G42 (hawao), chip 0x7312.
 *
 * Loads the phone's own signed fngap64, controls power, reset and interrupt
 * via /dev/tee_fp, hands the app keymaster64's wrapped auth token key,
 * authorizes enrollment via Denial's root Gatekeeper broker, and serves the
 * app's file requests from /var/lib/phonewave-fingerprint/chipone, where it
 * keeps its encrypted template database.
 *
 * The app matches in TrustZone. This worker reads statuses, counts, finger
 * IDs and the enrollment challenge from its answers, and wipes them. The app
 * also has a command that copies the captured image out (0x24): it is
 * deliberately absent, and chipone_send() refuses whatever is not listed. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/qcom_qseecom.h>
#include <linux/tee_fp.h>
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
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#include "chipone-files.h"

#define GOODIX_NATIVE_GROUP	941003u

static volatile sig_atomic_t worker_stopping;

#include "../goodix/goodix-authorization.h"

#define CHIPONE_FP_DEVICE	"/dev/tee_fp"
#define CHIPONE_QSEECOM_DEVICE	"/dev/qseecom_app"
#define CHIPONE_FIRMWARE	"/run/stock-firmware/image/fngap64.mdt"
#define CHIPONE_MAX_APP		(8 * 1024 * 1024)
#define CHIPONE_KEYMASTER_APP	"keymaster64"
#define CHIPONE_FILE_LISTENER	0xau
#define KM_GET_AUTH_KEY		0x205u
#define KM_AUTH_TYPE_FP		2u

#define CHIPONE_STATE		"/var/lib/phonewave-fingerprint"
#define CHIPONE_DB_DIR		CHIPONE_STATE "/chipone"
#define CHIPONE_RUNTIME		"/run/phonewave-fingerprint"
#define CHIPONE_SOCKET		CHIPONE_RUNTIME "/worker.sock"

/* A request is {length, sequence, 8 zero bytes, payload}; an answer is
 * {status, length}, the app's log, and the payload at CHIPONE_RSP_DATA. */
#define CHIPONE_REQ_SIZE	0xc840u
#define CHIPONE_REQ_DATA	0x10u
#define CHIPONE_RSP_SIZE	0x44080u
#define CHIPONE_RSP_DATA	0x4080u
#define CHIPONE_KEY_LEN		0xc80cu
#define CHIPONE_HAT		69u
#define CHIPONE_MAX_FINGERS	5u
#define CHIPONE_MIN_ZONES	6

enum chipone_cmd {
	CC_SETUP = 0x00, CC_CLOSE = 0x01, CC_SET_GROUP = 0x02,
	CC_CHALLENGE = 0x03, CC_DELETE = 0x04, CC_STORE = 0x05, CC_ARM = 0x06,
	CC_FINGER = 0x07, CC_CAPTURE = 0x08, CC_ENROLL_START = 0x09,
	CC_AUTH_START = 0x0b, CC_AUTH = 0x0c, CC_AUTH_END = 0x0d,
	CC_FINGERS = 0x0e, CC_OPEN = 0x17, CC_AUTHORIZE = 0x18,
	CC_WAKE = 0x1a, CC_READ_REG = 0x1d, CC_LOAD_DB = 0x22,
	CC_SET_KEY = 0x23, CC_UPDATE = 0x25, CC_SLEEP = 0x2a,
	CC_ENROLL_HAT = 0x2d, CC_ENROLL_END_HAT = 0x2e, CC_FINGER_DOWN = 0x2f,
};

struct chipone_ctx {
	int qfd;		/* owns the app: closing it unloads it */
	uint32_t app;
	uint32_t seq;
	uint8_t *req, *rsp;
	int fp_fd;
	int ctrl_fd;
	int lfd;		/* the file listener */
	pthread_t listener;
	bool listening;
	struct chipone_files files;
	bool powered;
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

static void on_wake(int sig)
{
	(void)sig;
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

static int emit_line(struct chipone_ctx *f, const char *line)
{
	return fprintf(f->records, "%s\n", line) < 0 || fflush(f->records) ? -EPIPE : 0;
}

/* What this worker may ask of the app. */
static bool chipone_allowed(uint32_t cmd)
{
	switch (cmd) {
	case CC_SETUP: case CC_CLOSE: case CC_SET_GROUP: case CC_CHALLENGE:
	case CC_DELETE: case CC_STORE: case CC_ARM: case CC_FINGER:
	case CC_CAPTURE: case CC_ENROLL_START: case CC_AUTH_START:
	case CC_AUTH: case CC_AUTH_END: case CC_FINGERS: case CC_OPEN:
	case CC_AUTHORIZE: case CC_WAKE: case CC_READ_REG: case CC_LOAD_DB:
	case CC_SET_KEY: case CC_UPDATE: case CC_SLEEP: case CC_ENROLL_HAT:
	case CC_ENROLL_END_HAT: case CC_FINGER_DOWN:
		return true;
	}
	return false;
}

/* Sends one command; its payload starts with the command. Copies out_len
 * bytes of the answer after its ID, and wipes the rest unread. */
static int chipone_send(struct chipone_ctx *f, const void *payload, uint32_t len,
			void *out, uint32_t out_len)
{
	uint32_t cmd = get32(payload);

	if (!chipone_allowed(cmd) || len > CHIPONE_REQ_SIZE - CHIPONE_REQ_DATA ||
	    out_len > 64)
		return -EINVAL;
	memset(f->req, 0, CHIPONE_REQ_SIZE);
	put32(f->req, len);
	put32(f->req + 4, ++f->seq);
	memcpy(f->req + CHIPONE_REQ_DATA, payload, len);

	struct qcom_qseecom_send s = {
		.app_id = f->app,
		.req_len = CHIPONE_REQ_SIZE,
		.rsp_len = CHIPONE_RSP_SIZE,
		.req_ptr = (uintptr_t)f->req,
		.rsp_ptr = (uintptr_t)f->rsp,
	};
	int rc = 0;
	if (ioctl(f->qfd, QCOM_QSEECOM_IOC_SEND, &s) < 0) {
		rc = -errno;
		fprintf(stderr, "chipone-worker: command %#x not sent: %s\n", cmd, strerror(-rc));
		f->broken = true;
	} else {
		rc = (int32_t)get32(f->rsp);
		if (!rc && out_len) {
			if (get32(f->rsp + CHIPONE_RSP_DATA) != (0x80000000u | cmd)) {
				fprintf(stderr, "chipone-worker: command %#x: not its answer\n", cmd);
				rc = -EPROTO;
			} else {
				memcpy(out, f->rsp + CHIPONE_RSP_DATA + 4, out_len);
			}
		}
	}
	explicit_bzero(f->req, CHIPONE_REQ_DATA + len);
	explicit_bzero(f->rsp, CHIPONE_RSP_SIZE);
	return rc;
}

static int chipone_cmd(struct chipone_ctx *f, uint32_t cmd)
{
	return chipone_send(f, &cmd, sizeof(cmd), NULL, 0);
}

static int chipone_cmd1(struct chipone_ctx *f, uint32_t cmd, uint32_t arg)
{
	uint32_t w[2] = { cmd, arg };
	return chipone_send(f, w, sizeof(w), NULL, 0);
}

/* The one word a command answers with. */
static int chipone_word(struct chipone_ctx *f, uint32_t cmd, uint32_t arg, uint32_t *out)
{
	uint32_t w[2] = { cmd, arg };
	return chipone_send(f, w, cmd == CC_READ_REG ? 8 : 4, out, 4);
}

static int chipone_step(struct chipone_ctx *f, const char *what, int rc)
{
	(void)f;
	if (rc)
		fprintf(stderr, "chipone-worker: %s failed: %d\n", what, rc);
	return rc ? -EIO : 0;
}

/* The app's file requests, which arrive while a command runs. */
static void *listener_run(void *arg)
{
	struct chipone_ctx *f = arg;
	uint8_t *buf = calloc(1, CF_BUF);

	while (buf) {
		struct qcom_qseecom_listener_buf io = {
			.buf_ptr = (uintptr_t)buf,
			.buf_size = CF_BUF,
		};
		if (ioctl(f->lfd, QCOM_QSEECOM_IOC_LISTENER_WAIT, &io) < 0) {
			if (errno == EINTR && f->listening)
				continue;
			break;
		}
		chipone_files_serve(&f->files, buf);
		io.status = 0;
		if (ioctl(f->lfd, QCOM_QSEECOM_IOC_LISTENER_REPLY, &io) < 0)
			break;
		explicit_bzero(buf, CF_BUF);
	}
	if (buf)
		explicit_bzero(buf, CF_BUF);
	free(buf);
	return NULL;
}

static int private_folder(const char *path)
{
	struct stat st;

	if (mkdir(path, 0700) && errno != EEXIST)
		return -errno;
	int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0)
		return -errno;
	if (fstat(fd, &st) || st.st_uid || (st.st_mode & 077)) {
		close(fd);
		return -EACCES;
	}
	return fd;
}

static int chipone_listen(struct chipone_ctx *f)
{
	int parent = private_folder(CHIPONE_STATE);
	if (parent < 0)
		return parent;
	close(parent);
	f->files.path = CHIPONE_DB_DIR;
	f->files.dir = private_folder(CHIPONE_DB_DIR);
	if (f->files.dir < 0)
		return f->files.dir;

	struct qcom_qseecom_listener_reg reg = {
		.listener_id = CHIPONE_FILE_LISTENER,
		.buf_size = CF_BUF,
	};
	f->lfd = open(CHIPONE_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->lfd < 0 || ioctl(f->lfd, QCOM_QSEECOM_IOC_REGISTER_LISTENER, &reg) < 0)
		return -errno;

	/* Signals to stop belong to the main thread */
	sigset_t stop, old;
	sigemptyset(&stop);
	sigaddset(&stop, SIGTERM);
	sigaddset(&stop, SIGINT);
	sigaddset(&stop, SIGHUP);
	pthread_sigmask(SIG_BLOCK, &stop, &old);
	f->listening = true;
	int rc = pthread_create(&f->listener, NULL, listener_run, f);
	pthread_sigmask(SIG_SETMASK, &old, NULL);
	if (rc)
		f->listening = false;
	return -rc;
}

/* The .mdt and the segments its program headers count, in one buffer. */
static int chipone_load(struct chipone_ctx *f, const char *mdt)
{
	size_t stem = strlen(mdt);
	char path[PATH_MAX];
	uint8_t *img;
	struct qcom_qseecom_load l = { 0 };
	unsigned segments = 0;
	int rc = 0;

	if (stem < 5 || stem >= sizeof(path) || strcmp(mdt + stem - 4, ".mdt"))
		return -EINVAL;
	img = malloc(CHIPONE_MAX_APP);
	if (!img)
		return -ENOMEM;
	for (unsigned i = 0; !rc && i <= segments; i++) {
		if (i)
			snprintf(path, sizeof(path), "%.*s.b%02u", (int)stem - 4, mdt, i - 1);
		else
			snprintf(path, sizeof(path), "%s", mdt);
		int fd = open(path, O_RDONLY | O_CLOEXEC);
		if (fd < 0) {
			rc = -errno;
			fprintf(stderr, "chipone-worker: open %s: %s\n", path, strerror(-rc));
			break;
		}
		for (;;) {
			size_t room = CHIPONE_MAX_APP - l.img_len;
			ssize_t n = read(fd, img + l.img_len, room);
			if (n < 0 && errno == EINTR)
				continue;
			if (n < 0 || (n && (size_t)n == room))
				rc = n < 0 ? -errno : -EFBIG;
			if (n <= 0 || rc)
				break;
			l.img_len += (uint32_t)n;
		}
		close(fd);
		if (!i && !rc) {
			/* A 64-bit ELF header; e_phnum is at 56 */
			if (l.img_len < 64 || memcmp(img, "\177ELF\2", 5))
				rc = -ENOEXEC;
			else
				segments = img[56] | (unsigned)img[57] << 8;
			if (segments > 32)
				rc = -ENOEXEC;
			l.mdt_len = l.img_len;
		}
	}
	if (!rc) {
		l.img_ptr = (uintptr_t)img;
		if (ioctl(f->qfd, QCOM_QSEECOM_IOC_LOAD, &l) < 0) {
			rc = -errno;
			fprintf(stderr, "chipone-worker: TrustZone refused the app: %s\n",
				strerror(-rc));
		} else {
			f->app = l.app_id;
		}
	}
	free(img);
	return rc;
}

/* keymaster64's auth token key, wrapped for the app: carried, never shown. */
static int chipone_set_key(struct chipone_ctx *f)
{
	struct qcom_qseecom_lookup lk = { .name = CHIPONE_KEYMASTER_APP };
	uint32_t ask[16] = { KM_GET_AUTH_KEY, KM_AUTH_TYPE_FP };
	uint8_t reply[960] = { 0 };
	int rc = -EIO;

	if (ioctl(f->qfd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0 || !lk.app_id)
		return chipone_step(f, "finding keymaster64", -ENOENT);
	struct qcom_qseecom_send s = {
		.app_id = lk.app_id,
		.req_len = sizeof(ask),
		.rsp_len = sizeof(reply),
		.req_ptr = (uintptr_t)ask,
		.rsp_ptr = (uintptr_t)reply,
	};
	uint8_t *msg = calloc(1, CHIPONE_KEY_LEN);
	if (msg && !ioctl(f->qfd, QCOM_QSEECOM_IOC_SEND, &s)) {
		uint32_t off = get32(reply + 4), len = get32(reply + 8);

		if (!get32(reply) && off >= 12 && off <= sizeof(reply) && len &&
		    len <= sizeof(reply) - off) {
			put32(msg, CC_SET_KEY);
			put32(msg + 8, len);
			memcpy(msg + 12, reply + off, len);
			rc = chipone_send(f, msg, CHIPONE_KEY_LEN, NULL, 0);
		}
	}
	explicit_bzero(reply, sizeof(reply));
	if (msg)
		explicit_bzero(msg, CHIPONE_KEY_LEN);
	free(msg);
	return chipone_step(f, "auth token key", rc);
}

/* Stock resets the sensor before each look at it. */
static int chipone_reset(struct chipone_ctx *f)
{
	return ioctl(f->fp_fd, TEE_FP_IOC_RESET) < 0 ? -errno : 0;
}

static void chipone_power_off(struct chipone_ctx *f)
{
	if (!f->powered)
		return;
	ioctl(f->fp_fd, TEE_FP_IOC_DISABLE_POWER);
	f->powered = false;
}

static int chipone_power_on(struct chipone_ctx *f)
{
	if (f->powered)
		return 0;
	if (ioctl(f->fp_fd, TEE_FP_IOC_ENABLE_POWER) < 0)
		return -errno;
	f->powered = true;
	int rc = chipone_reset(f);
	if (rc)
		chipone_power_off(f);
	return rc;
}

/* Between requests: asleep, as stock leaves it. */
static void chipone_rest(struct chipone_ctx *f)
{
	if (!f->powered)
		return;
	if (!f->resident) {
		chipone_power_off(f);
		return;
	}
	if (chipone_reset(f) || chipone_cmd(f, CC_SLEEP))
		chipone_power_off(f);
}

static void chipone_close_session(struct chipone_ctx *f)
{
	if (f->app && !f->broken && f->powered)
		(void)chipone_cmd(f, CC_CLOSE);
	/* Unloads the app, which may still ask for its files */
	if (f->qfd >= 0)
		close(f->qfd);
	f->qfd = -1;
	f->app = 0;
	if (f->listening) {
		f->listening = false;
		struct timespec gap = { .tv_nsec = 20000000 };
		do {
			pthread_kill(f->listener, SIGUSR1);
			nanosleep(&gap, NULL);
		} while (pthread_tryjoin_np(f->listener, NULL) == EBUSY);
	}
	if (f->lfd >= 0)
		close(f->lfd);
	f->lfd = -1;
	chipone_files_close(&f->files);
	if (f->files.dir >= 0)
		close(f->files.dir);
	f->files.dir = -1;
	chipone_power_off(f);
	if (f->fp_fd >= 0)
		close(f->fp_fd);
	f->fp_fd = -1;
	if (f->rsp)
		explicit_bzero(f->rsp, CHIPONE_RSP_SIZE);
	free(f->req);
	free(f->rsp);
	f->req = f->rsp = NULL;
}

/* Everything up to a loaded template database. */
static int chipone_open_session(struct chipone_ctx *f, const char *firmware)
{
	uint8_t group[0x208] = { 0 };
	uint32_t load[4] = { CC_LOAD_DB };
	int rc = -ENOMEM;

	if (!firmware || !*firmware || !strcmp(firmware, "-"))
		firmware = CHIPONE_FIRMWARE;
	f->qfd = f->lfd = f->fp_fd = f->files.dir = -1;
	f->broken = f->db_dirty = false;
	f->req = calloc(1, CHIPONE_REQ_SIZE);
	f->rsp = calloc(1, CHIPONE_RSP_SIZE);
	if (!f->req || !f->rsp)
		goto fail;
	/* First, so that a killed worker's app goes before its listener */
	f->qfd = open(CHIPONE_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	f->fp_fd = open(CHIPONE_FP_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->qfd < 0 || f->fp_fd < 0) {
		rc = -errno;
		goto fail;
	}
	rc = chipone_listen(f);
	if (!rc)
		rc = chipone_load(f, firmware);
	if (!rc)
		rc = chipone_power_on(f);
	if (!rc)
		rc = chipone_set_key(f);
	if (!rc)
		rc = chipone_step(f, "setup", chipone_cmd(f, CC_SETUP));
	if (!rc)
		rc = chipone_step(f, "sensor open", chipone_cmd(f, CC_OPEN));
	if (rc)
		goto fail;

	put32(group, CC_SET_GROUP);
	memcpy(group + 8, CHIPONE_DB_DIR, sizeof(CHIPONE_DB_DIR));
	rc = chipone_step(f, "template folder", chipone_send(f, group, sizeof(group), NULL, 0));
	/* A database the app cannot read must not be stored over by an empty one */
	if (!rc)
		rc = chipone_step(f, "template database",
				  chipone_send(f, load, sizeof(load), NULL, 0));
	if (rc)
		goto fail;
	chipone_rest(f);
	return 0;
fail:
	fprintf(stderr, "chipone-worker: no session: %s\n", strerror(-rc));
	chipone_close_session(f);
	return rc;
}

/* How many of the sensor's zones a finger covers. */
static int chipone_zones(struct chipone_ctx *f)
{
	uint32_t v = 0;
	int rc = chipone_word(f, CC_FINGER, 0, &v);
	return rc ? -EIO : (int16_t)v;
}

static int chipone_look(struct chipone_ctx *f)
{
	if (chipone_reset(f) || chipone_cmd(f, CC_WAKE))
		return -EIO;
	return chipone_zones(f);
}

/* 0 a finger, 1 not one, negative an error. */
static int chipone_check_irq(struct chipone_ctx *f)
{
	uint32_t reg = 0;

	if (chipone_word(f, CC_READ_REG, 0x18, &reg))
		return -EIO;
	if (reg != 1 && reg != 3 && reg != 0x81)
		return 1;
	int zones = chipone_zones(f);
	return zones < 0 ? zones : zones <= CHIPONE_MIN_ZONES;
}

static void chipone_drain_irq(struct chipone_ctx *f)
{
	struct pollfd p = { .fd = f->fp_fd, .events = POLLIN };
	uint32_t seq;
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		if (read(f->fp_fd, &seq, sizeof(seq)) <= 0)
			break;
	}
}

static int read_control_line(struct chipone_ctx *f, char *line, size_t cap, int timeout_ms)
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

static int chipone_irq_level(struct chipone_ctx *f)
{
	struct tee_fp_state st = { 0 };
	if (ioctl(f->fp_fd, TEE_FP_IOC_GET_STATE, &st) < 0)
		return -errno;
	return st.irq_level ? 1 : 0;
}

static int chipone_wait_finger_down(struct chipone_ctx *f, bool allow_suspend)
{
	while (!worker_stopping) {
		int rc = chipone_look(f);
		if (rc < 0)
			return rc;
		if (rc > CHIPONE_MIN_ZONES)
			return 0;
		if (chipone_reset(f) || chipone_cmd1(f, CC_ARM, 1))
			return -EIO;
		/* The reset raised the interrupt; a finger since then holds it */
		chipone_drain_irq(f);
		bool fired = chipone_irq_level(f) > 0;

		while (!worker_stopping && !fired) {
			if (f->resident)
				resident_notify("WATCHDOG=1");
			struct pollfd p[2] = {
				{ .fd = f->ctrl_fd, .events = POLLIN },
				{ .fd = f->fp_fd, .events = POLLIN },
			};
			int r = poll(p, 2, 500);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0)
				return -errno;
			if (p[0].revents) {
				char cmd[64];
				int cr = read_control_line(f, cmd, sizeof(cmd), 100);
				if (cr < 0 || !allow_suspend || strcmp(cmd, "suspend"))
					return -ECANCELED;
				chipone_power_off(f);
				if (emit_line(f, "UFW1 suspended") < 0)
					return -EPIPE;
				do {
					if (read_control_line(f, cmd, sizeof(cmd), -1) < 0)
						return -ECANCELED;
				} while (strcmp(cmd, "resume"));
				if (chipone_power_on(f) < 0)
					return -EIO;
				if (emit_line(f, "UFW1 resumed") < 0)
					return -EPIPE;
				break;
			}
			if (p[1].revents & (POLLERR | POLLNVAL))
				return -EIO;
			fired = p[1].revents & POLLIN;
		}
		if (!fired)
			continue;
		chipone_drain_irq(f);
		rc = chipone_check_irq(f);
		if (rc <= 0)
			return rc;
		usleep(10000);
	}
	return -ECANCELED;
}

static int chipone_wait_finger_lost(struct chipone_ctx *f, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	while (!worker_stopping) {
		if (f->resident)
			resident_notify("WATCHDOG=1");
		int zones = chipone_look(f);
		if (zones <= 0)
			return zones;
		if (monotonic_ms() >= deadline)
			return -ETIMEDOUT;
		struct pollfd p = { .fd = f->ctrl_fd, .events = POLLIN };
		if (poll(&p, 1, 60) > 0)
			return -ECANCELED;
	}
	return -ECANCELED;
}

/* 0 a good image, 1 one to take again, negative an error. */
static int chipone_capture_image(struct chipone_ctx *f)
{
	(void)chipone_cmd1(f, CC_FINGER_DOWN, 0);
	int rc = chipone_cmd1(f, CC_CAPTURE, 0);
	return rc > 0 ? 1 : rc;
}

static int chipone_store_db(struct chipone_ctx *f)
{
	return chipone_step(f, "storing templates", chipone_cmd(f, CC_STORE));
}

static int chipone_get_finger_ids(struct chipone_ctx *f, uint32_t ids[CHIPONE_MAX_FINGERS],
			      uint32_t *count)
{
	uint32_t cmd = CC_FINGERS, out[CHIPONE_MAX_FINGERS + 1] = { 0 };

	if (chipone_send(f, &cmd, sizeof(cmd), out, sizeof(out)))
		return -EIO;
	*count = out[CHIPONE_MAX_FINGERS];
	if (*count > CHIPONE_MAX_FINGERS)
		return -EPROTO;
	memcpy(ids, out, CHIPONE_MAX_FINGERS * sizeof(*ids));
	return 0;
}

static int chipone_send_hat(struct chipone_ctx *f, uint32_t cmd, uint32_t len,
			    const uint8_t hat[CHIPONE_HAT], void *out, uint32_t out_len)
{
	uint8_t msg[8 + CHIPONE_HAT + 4] = { 0 };

	put32(msg, cmd);
	put32(msg + 4, CHIPONE_HAT);
	memcpy(msg + 8, hat, CHIPONE_HAT);
	int rc = chipone_send(f, msg, len, out, out_len);
	explicit_bzero(msg, sizeof(msg));
	return rc;
}

/* A token for the app's challenge, made in TrustZone for the right PIN. The
 * app wants it again with every image, so the caller keeps and wipes it. */
static int chipone_authorize(struct chipone_ctx *f, uint8_t hat[CHIPONE_HAT])
{
	uint32_t cmd = CC_CHALLENGE, answer[3] = { 0 };
	int rc = chipone_step(f, "enrollment challenge",
			      chipone_send(f, &cmd, sizeof(cmd), answer, sizeof(answer)));
	if (rc)
		return rc;
	uint64_t challenge = answer[1] | (uint64_t)answer[2] << 32;
	if (!challenge)
		return -EPROTO;

	if (authorization_available()) {
		rc = worker_authorize(NULL, challenge, hat);
	} else {
		if (fprintf(f->records, "UFW1 challenge %llu\n",
			    (unsigned long long)challenge) < 0 ||
		    fflush(f->records))
			return -EPIPE;
		char line[16];
		rc = read_control_line(f, line, sizeof(line), 30000);
		if (!rc && strcmp(line, "hat"))
			rc = -ENOKEY;
		size_t used = 0;
		int64_t deadline = monotonic_ms() + 30000;
		while (!rc && used < CHIPONE_HAT) {
			if (worker_stopping) {
				rc = -ECANCELED;
				break;
			}
			if (f->resident)
				resident_notify("WATCHDOG=1");
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0) {
				rc = -ETIMEDOUT;
				break;
			}
			struct pollfd p = { .fd = f->ctrl_fd, .events = POLLIN };
			int r = poll(&p, 1, rem > 500 ? 500 : (int)rem);
			if (r < 0 && errno == EINTR)
				continue;
			if (r < 0) {
				rc = -errno;
				break;
			}
			if (!r)
				continue;
			ssize_t n = read(f->ctrl_fd, hat + used, CHIPONE_HAT - used);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				rc = -ENOKEY;
			else
				used += (size_t)n;
		}
	}
	if (rc) {
		explicit_bzero(hat, CHIPONE_HAT);
		return rc;
	}

	rc = chipone_send_hat(f, CC_AUTHORIZE, 0x51, hat, NULL, 0);
	if (rc) {
		explicit_bzero(hat, CHIPONE_HAT);
		fprintf(stderr, "chipone-worker: the app refused the authorization: %d\n", rc);
		return -EACCES;
	}
	return 0;
}

static int do_enroll(struct chipone_ctx *f)
{
	uint8_t hat[CHIPONE_HAT] = { 0 };
	uint32_t remaining = 10, total = 0, done = 0, fid = 0;
	char cmd[64];
	int rc = chipone_power_on(f);

	if (!rc)
		rc = chipone_authorize(f, hat);
	if (!rc)
		rc = chipone_step(f, "starting enrollment", chipone_cmd(f, CC_ENROLL_START));
	if (!rc)
		rc = emit_line(f, "UFW1 prepared");

	for (int i = 0; !rc && i < 100; i++) {
		rc = read_control_line(f, cmd, sizeof(cmd), 120000);
		if (!rc && strcmp(cmd, "capture"))
			rc = -EPROTO;
		if (!rc)
			rc = chipone_wait_finger_down(f, false);
		if (rc)
			break;

		int cap = chipone_capture_image(f);
		rc = cap < 0 ? -EIO : emit_line(f, "UFW1 captured");
		if (rc)
			break;

		uint32_t code = 3;
		if (!cap) {
			/* progress, ?, result, images taken, images wanted, ... */
			uint32_t e[6] = { 0 };
			int er = chipone_send_hat(f, CC_ENROLL_HAT, 8 + CHIPONE_HAT, hat,
						  e, sizeof(e));
			if (er) {
				rc = chipone_step(f, "enrolling the image", er);
				break;
			}
			if (e[5] && e[5] <= 100 && e[4] <= e[5]) {
				total = e[5];
				remaining = total - e[4];
				if (!e[3] && e[4] > done)
					code = 0;
				done = e[4];
			}
		}
		if (fprintf(f->records, "UFW1 sample %u %u 0 %u\n", code, remaining,
			    total ? total : 10) < 0 || fflush(f->records)) {
			rc = -EPIPE;
			break;
		}
		rc = read_control_line(f, cmd, sizeof(cmd), 10000);
		if (!rc && strcmp(cmd, "finish"))
			rc = -EPROTO;
		if (rc)
			break;

		if (!code && !remaining) {
			rc = chipone_step(f, "finishing enrollment",
				chipone_send_hat(f, CC_ENROLL_END_HAT, 8 + CHIPONE_HAT, hat,
						 &fid, sizeof(fid)));
			if (!rc && !fid)
				rc = -EIO;
			if (!rc) {
				rc = chipone_store_db(f);
				/* Else the app keeps a finger nobody knows of,
				 * and turns the next try down as a duplicate */
				uint32_t w[3] = { CC_DELETE, 0, fid };
				if (rc)
					(void)chipone_send(f, w, sizeof(w), NULL, 0);
			}
			break;
		}
		rc = chipone_wait_finger_lost(f, -1);
		if (!rc)
			rc = emit_line(f, "UFW1 idle");
	}
	explicit_bzero(hat, sizeof(hat));
	chipone_rest(f);
	if (!rc && !fid)
		rc = -ECANCELED;
	if (!rc)
		rc = emit_line(f, "UFW1 cleaned");
	if (!rc && (fprintf(f->records, "UFF1 result 0 %u\n", fid) < 0 || fflush(f->records)))
		rc = -EPIPE;
	return rc;
}

/* The matched finger's ID, or 0. Scores and the token go unread. */
static int chipone_match(struct chipone_ctx *f, uint32_t *fid)
{
	uint32_t cmd = CC_AUTH, out[7] = { 0 };
	int rc = chipone_send(f, &cmd, sizeof(cmd), out, sizeof(out));

	*fid = rc ? 0 : out[6];
	explicit_bzero(out, sizeof(out));
	return rc;
}

static int do_verify(struct chipone_ctx *f)
{
	uint32_t begin[4] = { CC_AUTH_START }, code = 1, fid = 0, updated = 0;
	char cmd[64];
	int rc = chipone_power_on(f);

	if (!rc)
		rc = chipone_step(f, "starting a match",
				  chipone_send(f, begin, sizeof(begin), NULL, 0));
	if (rc)
		goto rest;
	rc = emit_line(f, "UFW1 standby");
	if (!rc)
		rc = chipone_wait_finger_down(f, true);
	if (!rc)
		rc = emit_line(f, "UFW1 down");
	while (!rc) {
		rc = read_control_line(f, cmd, sizeof(cmd), 15000);
		if (rc || !strcmp(cmd, "capture"))
			break;
		rc = strcmp(cmd, "suspend") ? -EPROTO : emit_line(f, "UFW1 suspend-busy");
	}
	if (rc)
		goto end;

	int cap = chipone_capture_image(f);
	rc = emit_line(f, "UFW1 captured");
	if (rc)
		goto end;
	if (cap) {
		code = 3;
	} else {
		int match = chipone_match(f, &fid);
		if (match) {
			fprintf(stderr, "chipone-worker: matching failed: %d\n", match);
			code = 3;
		} else if (fid) {
			code = 0;
			/* The app may learn from a match; keep what it learnt */
			if (!chipone_word(f, CC_UPDATE, 0, &updated) && updated)
				f->db_dirty = true;
		}
	}
	if (fprintf(f->records, "UFW1 sample %u 0 %u 0\n", code, fid) < 0 || fflush(f->records))
		rc = -EPIPE;
	if (!rc)
		rc = read_control_line(f, cmd, sizeof(cmd), 10000);
	if (!rc && strcmp(cmd, "finish"))
		rc = -EPROTO;
	if (!rc && code && !worker_stopping)
		(void)chipone_wait_finger_lost(f, 2500);
end:
	(void)chipone_cmd(f, CC_AUTH_END);
rest:
	chipone_rest(f);
	if (!rc)
		rc = emit_line(f, "UFW1 cleaned");
	if (!rc && (fprintf(f->records, "UFF1 result %u %u\n", code, fid) < 0 ||
		    fflush(f->records)))
		rc = -EPIPE;
	return rc;
}

static int chipone_operate(struct chipone_ctx *f, const char *op, uint32_t id)
{
	int rc = 0;

	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		uint32_t chip = 0;
		rc = chipone_power_on(f);
		if (!rc)
			rc = chipone_step(f, "chip ID", chipone_word(f, CC_READ_REG, 0, &chip));
		if (!rc && (chip & 0xff00) != 0x7300) {
			fprintf(stderr, "chipone-worker: unknown chip %#x\n", chip);
			rc = -ENODEV;
		}
		chipone_rest(f);
	} else if (!strcmp(op, "list")) {
		uint32_t ids[CHIPONE_MAX_FINGERS] = { 0 }, count = 0;
		rc = chipone_get_finger_ids(f, ids, &count);
		for (uint32_t i = 0; !rc && i < count; i++)
			if (fprintf(f->records, "UFF1 item %u\n", ids[i]) < 0)
				rc = -EPIPE;
	} else if (!strcmp(op, "delete")) {
		uint32_t w[3] = { CC_DELETE, 0, id };
		/* 0 would delete them all */
		if (!id)
			return -EINVAL;
		rc = chipone_step(f, "deleting a finger",
				  chipone_send(f, w, sizeof(w), NULL, 0));
		if (!rc)
			rc = chipone_store_db(f);
	} else if (!strcmp(op, "enroll")) {
		return do_enroll(f);
	} else if (!strcmp(op, "verify")) {
		return do_verify(f);
	} else {
		fprintf(stderr, "chipone-worker: unknown operation '%s'\n", op);
		return -EINVAL;
	}
	return rc ? rc : emit_line(f, "UFF1 result 0 0");
}

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(CHIPONE_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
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
		fprintf(stderr, "chipone-worker: %s is missing or not root-only\n", CHIPONE_RUNTIME);
		return 1;
	}

	int64_t t0 = monotonic_ms();
	struct chipone_ctx f = {
		.fp_fd = -1,
		.ctrl_fd = -1,
		.resident = true,
	};

	if (chipone_open_session(&f, firmware_path) < 0)
		return 1;

	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (listener < 0) {
		chipone_close_session(&f);
		return 1;
	}

	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, CHIPONE_SOCKET, sizeof(CHIPONE_SOCKET));
	struct stat owned;
	bool bound = false;
	int ret = 1;

	unlink(CHIPONE_SOCKET);
	if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || lstat(CHIPONE_SOCKET, &owned))
		goto done;
	bound = true;
	if (chmod(CHIPONE_SOCKET, 0600) || listen(listener, 4))
		goto done;

	fprintf(stderr, "Chipone resident session ready after %lld ms\n",
		(long long)(monotonic_ms() - t0));
	resident_notify("READY=1\nSTATUS=Holding the Chipone session; sensor asleep between requests");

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
		(void)chipone_operate(&f, op, id);
		fclose(records);
		f.records = NULL;
		close(client);
		f.ctrl_fd = -1;
		if (f.db_dirty && !f.broken) {
			f.db_dirty = false;
			(void)chipone_store_db(&f);
		}
		if (f.broken) {
			fprintf(stderr, "chipone-worker: session broken, reopening\n");
			chipone_close_session(&f);
			if (chipone_open_session(&f, firmware_path) < 0) {
				fprintf(stderr, "chipone-worker: reopen failed, exiting\n");
				goto done;
			}
		}
	}
	ret = 0;

done:
	close(listener);
	if (bound) {
		struct stat cur;
		if (!lstat(CHIPONE_SOCKET, &cur) && cur.st_dev == owned.st_dev &&
		    cur.st_ino == owned.st_ino)
			unlink(CHIPONE_SOCKET);
	}
	chipone_close_session(&f);
	return ret;
}

static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(CHIPONE_SOCKET, &node) || !S_ISSOCK(node.st_mode) ||
	    node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, CHIPONE_SOCKET, sizeof(CHIPONE_SOCKET));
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
	if (argc < 3) {
		fprintf(stderr,
			"usage: chipone-worker <probe|open|list|delete|enroll|verify|serve> <app.mdt|-> [id]\n");
		return 1;
	}
	const char *op = argv[1];
	const char *firmware = argv[2];
	/* No core dump and no ptrace: answers pass through this process */
	const struct rlimit none = { 0, 0 };
	(void)prctl(PR_SET_DUMPABLE, 0);
	(void)setrlimit(RLIMIT_CORE, &none);

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	sa.sa_handler = on_wake;
	sigaction(SIGUSR1, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	if (!strcmp(op, "serve"))
		return resident_serve(firmware);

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

	struct chipone_ctx f = {
		.fp_fd = -1,
		.ctrl_fd = STDIN_FILENO,
		.records = records,
	};

	int rc = chipone_open_session(&f, firmware);
	if (!rc) {
		uint32_t id = 0;
		if (!strcmp(op, "delete") && (argc < 4 || parse_template_id(argv[3], &id)))
			rc = -EINVAL;
		if (!rc)
			rc = chipone_operate(&f, op, id);
		if (f.db_dirty && !f.broken)
			(void)chipone_store_db(&f);
		chipone_close_session(&f);
	}
	if (fclose(records))
		rc = -EPIPE;

	return rc ? 1 : 0;
}
