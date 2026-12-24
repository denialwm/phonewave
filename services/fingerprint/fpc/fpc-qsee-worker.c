/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for the FPC1264 capacitive fingerprint sensor on
 * Qualcomm QSEECOM (/dev/fpc_qsee). The kernel driver owns the sensor's power,
 * reset, interrupt and session; this worker speaks the FPC command page,
 * authorizes enrollment through Denial's Gatekeeper broker, and persists the
 * TA-encrypted template database under /var/lib/phonewave-fingerprint/fpc/. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fpc_qsee.h>
#include <linux/qcom_qseecom.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/random.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define GOODIX_NATIVE_GROUP	941003u

static volatile sig_atomic_t worker_stopping;

#include "../goodix/goodix-authorization.h"

#define FPC_QSEE_DEVICE		"/dev/fpc_qsee"
#define FPC_QSEECOM_DEVICE	"/dev/qseecom_app"
#define FPC_KEYMASTER_APP	"keymaster64"
#define FPC_KM_GET_AUTH_KEY	0x205u
#define FPC_AUTH_TYPE_FP	2u

#define FPC_DB_DIR		"/var/lib/phonewave-fingerprint/fpc"
#define FPC_DB_PATH		FPC_DB_DIR "/user_0.db"
#define FPC_RUNTIME		"/run/phonewave-fingerprint"
#define FPC_SOCKET		FPC_RUNTIME "/worker.sock"
#define FPC_CMD_DEFAULT_LEN	0x70u
#define FPC_PAGE_SIZE		FPC_QSEE_PAGE_SIZE
#define FPC_DB_CHUNK_MAX	(FPC_PAGE_SIZE - 16u)
#define FPC_MAX_TEMPLATES	5u
#define FPC_HAT_SIZE		69u

struct fpc_ctx {
	int fp_fd;
	int ctrl_fd;
	bool powered;
	bool bio_ready;
	bool db_loaded;
	bool db_dirty;
	bool broken;
	bool resident;
	FILE *records;
	uint8_t hat[69];
	bool have_hat;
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

static void fpc_close_session(struct fpc_ctx *f)
{
	if (f->fp_fd >= 0) {
		close(f->fp_fd);
		f->fp_fd = -1;
	}
	explicit_bzero(f->hat, sizeof(f->hat));
	f->have_hat = false;
	f->powered = false;
	f->bio_ready = false;
	f->db_loaded = false;
}

static int fpc_open_session(struct fpc_ctx *f, const char *firmware_path)
{
	(void)firmware_path;
	if (f->fp_fd >= 0)
		return 0;
	f->fp_fd = open(FPC_QSEE_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->fp_fd < 0) {
		fprintf(stderr, "fpc-qsee-worker: open %s: %s\n",
			FPC_QSEE_DEVICE, strerror(errno));
		return -errno;
	}
	return 0;
}

static int fpc_transfer(struct fpc_ctx *f, void *inner, size_t inner_len)
{
	if (inner_len > FPC_PAGE_SIZE)
		return -EINVAL;
	struct fpc_qsee_cmd *cmd = calloc(1, sizeof(*cmd));
	if (!cmd)
		return -ENOMEM;
	cmd->size = FPC_PAGE_SIZE;
	memcpy(cmd->data, inner, inner_len);
	int rc;
	if (ioctl(f->fp_fd, FPC_QSEE_IOC_CMD, cmd) < 0) {
		rc = -errno;
	} else {
		rc = cmd->status;
		memcpy(inner, cmd->data, inner_len);
	}
	explicit_bzero(cmd, sizeof(*cmd));
	free(cmd);
	return rc;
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

static int fpc_reset(struct fpc_ctx *f, int assert)
{
	struct fpc_qsee_reset reset = { .assert = assert ? 1u : 0u };
	if (ioctl(f->fp_fd, FPC_QSEE_IOC_RESET, &reset) < 0)
		return -errno;
	return 0;
}

static int fpc_sensor_cmd(struct fpc_ctx *f, uint32_t cmd)
{
	int rc = fpc_simple_cmd(f, 10, cmd, NULL);
	if (rc == -12) {
		if (!fpc_reset(f, 1)) {
			usleep(20000);
			if (!fpc_reset(f, 0)) {
				usleep(20000);
				rc = fpc_simple_cmd(f, 10, cmd, NULL);
			}
		}
	}
	return rc;
}

static int fpc_power_on(struct fpc_ctx *f)
{
	if (f->fp_fd < 0 && fpc_open_session(f, NULL))
		return -EIO;
	if (f->powered)
		return 0;
	int rc = fpc_sensor_cmd(f, 0); /* sensor_init */
	if (rc) {
		fprintf(stderr, "fpc-qsee-worker: sensor_init failed: %d (0x%x)\n",
			rc, (unsigned)rc);
		return -EIO;
	}
	f->powered = true;
	return 0;
}

static void fpc_power_off(struct fpc_ctx *f)
{
	if (!f->powered || f->fp_fd < 0)
		return;
	(void)fpc_sensor_cmd(f, 5); /* sensor_sleep */
	f->powered = false;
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

static int fpc_clear_irq(struct fpc_ctx *f)
{
	struct fpc_qsee_irq event = { .timeout_ms = 0, .pending = 0 };
	if (ioctl(f->fp_fd, FPC_QSEE_IOC_WAIT_IRQ, &event) < 0)
		return -errno;
	return 0;
}

static int fpc_wait_irq(struct fpc_ctx *f, uint32_t timeout_ms)
{
	struct fpc_qsee_irq event = { .timeout_ms = timeout_ms, .pending = 0 };
	if (ioctl(f->fp_fd, FPC_QSEE_IOC_WAIT_IRQ, &event) < 0)
		return -errno;
	return event.pending ? 0 : -ETIMEDOUT;
}

static int fpc_wait_finger_down(struct fpc_ctx *f, bool allow_suspend)
{
	while (!worker_stopping) {
		if (fpc_clear_irq(f))
			return -EIO;
		int rc = fpc_sensor_cmd(f, 3); /* wait_finger_down */
		if (rc != 0) {
			fprintf(stderr, "fpc-qsee-worker: wait_finger_down failed: %d\n", rc);
			return -EIO;
		}
		if (fpc_clear_irq(f))
			return -EIO;
		while (!worker_stopping) {
			if (f->resident)
				resident_notify("WATCHDOG=1");
			struct pollfd ctl = { .fd = f->ctrl_fd, .events = POLLIN };
			int cr = poll(&ctl, 1, 0);
			if (cr < 0 && errno == EINTR)
				continue;
			if (cr < 0)
				return -errno;
			if (cr > 0 && (ctl.revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL))) {
				char cmd[64];
				int rr = read_control_line(f, cmd, sizeof(cmd), 100);
				if (rr < 0)
					return -ECANCELED;
				if (allow_suspend && !strcmp(cmd, "suspend")) {
					fpc_power_off(f);
					if (emit_line(f, "UFW1 suspended") < 0)
						return -EPIPE;
					while (!worker_stopping) {
						rr = read_control_line(f, cmd, sizeof(cmd), -1);
						if (rr < 0)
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
			rc = fpc_wait_irq(f, 200);
			if (rc == 0)
				return 0;
			if (rc != -ETIMEDOUT) {
				fprintf(stderr, "fpc-qsee-worker: wait_finger_down irq failed: %d\n",
					rc);
				return -EIO;
			}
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
	if (fpc_clear_irq(f))
		return -EIO;
	for (unsigned int attempt = 0; attempt < 600 && !worker_stopping; attempt++) {
		if (f->resident)
			resident_notify("WATCHDOG=1");
		if (monotonic_ms() >= deadline)
			return -ETIMEDOUT;
		rc = fpc_sensor_cmd(f, 2); /* wait_finger_lost */
		if (rc != 0)
			return -EIO;
		for (;;) {
			struct pollfd ctl = { .fd = f->ctrl_fd, .events = POLLIN };
			int cr = poll(&ctl, 1, 0);
			if (cr > 0 && (ctl.revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)))
				return -ECANCELED;
			rc = fpc_wait_irq(f, 200);
			if (rc == 0)
				break;
			if (rc != -ETIMEDOUT)
				return -EIO;
			if (monotonic_ms() >= deadline)
				return -ETIMEDOUT;
		}
		rc = fpc_sensor_cmd(f, 11); /* check_finger_state */
		if (rc < 0)
			return -EIO;
		if (!rc) {
			usleep(50000);
			continue;
		}
		rc = fpc_sensor_cmd(f, 1); /* check_finger_lost */
		if (rc < 0)
			return -EIO;
		if (rc > 0)
			return 0;
		usleep(50000);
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
		put32(buf + 8, 1); /* finger wait already completed */
		rc = fpc_transfer(f, buf, sizeof(buf));
		if (rc != 1)
			break;
		usleep(15000);
	}
	return rc;
}

static int fpc_set_gid(struct fpc_ctx *f, uint32_t gid)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, 11);
	put32(buf + 4, 20); /* set_gid */
	put32(buf + 8, gid);
	return fpc_transfer(f, buf, sizeof(buf));
}

static int fpc_set_active_group(struct fpc_ctx *f)
{
	int rc = fpc_simple_cmd(f, 11, 10, NULL); /* set_active_group */
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: set_active_group failed: %d\n", rc);
		return -EIO;
	}
	return 0;
}

static int fpc_init_hw_auth(struct fpc_ctx *f)
{
	int qfd = open(FPC_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	if (qfd < 0) {
		int err = -errno;
		fprintf(stderr, "fpc-qsee-worker: open %s: %s\n",
			FPC_QSEECOM_DEVICE, strerror(-err));
		return err;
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

	uint8_t *cmd = calloc(1, FPC_PAGE_SIZE);
	if (!cmd) {
		explicit_bzero(km_rsp, sizeof(km_rsp));
		return -ENOMEM;
	}
	put32(cmd + 0, 3);
	put32(cmd + 4, 5); /* init_hw_auth */
	put32(cmd + 12, klen);
	memcpy(cmd + 16, km_rsp + off, klen);
	explicit_bzero(km_rsp, sizeof(km_rsp));

	rc = fpc_transfer(f, cmd, FPC_PAGE_SIZE);
	explicit_bzero(cmd, FPC_PAGE_SIZE);
	free(cmd);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: init_hw_auth failed: %d (0x%x)\n",
			rc, (unsigned)rc);
		return -EIO;
	}
	return 0;
}

static int fpc_bio_init(struct fpc_ctx *f)
{
	if (f->bio_ready)
		return 0;

	int rc = fpc_simple_cmd(f, 11, 0, NULL);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: bio_init failed: %d (0x%x)\n", rc, (unsigned)rc);
		return -EIO;
	}
	rc = fpc_init_hw_auth(f);
	if (rc != 0)
		return rc;
	rc = fpc_set_gid(f, 0);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: set_gid failed: %d\n", rc);
		return -EIO;
	}
	f->bio_ready = true;
	return 0;
}

static int fpc_load_empty_db(struct fpc_ctx *f)
{
	int rc = fpc_simple_cmd(f, 11, 7, NULL);
	if (rc != 0)
		return -EIO;
	return fpc_set_active_group(f);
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

	uint8_t *cbuf = calloc(1, FPC_PAGE_SIZE);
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
		memset(cbuf, 0, FPC_PAGE_SIZE);
		put32(cbuf + 0, 4);
		put32(cbuf + 4, 17); /* db_load_chunk */
		put32(cbuf + 12, chunk);
		memcpy(cbuf + 16, blob + off, chunk);
		rc = fpc_transfer(f, cbuf, FPC_PAGE_SIZE);
		if (rc < 0 || (uint32_t)rc != rem - chunk) {
			fprintf(stderr, "fpc-qsee-worker: db load chunk failed: rc=%d want=%u\n",
				rc, rem - chunk);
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
	rc = fpc_set_active_group(f);
	if (!rc)
		rc = fpc_simple_cmd(f, 11, 19, NULL); /* load_instance_data */
	if (rc) {
		fprintf(stderr, "fpc-qsee-worker: db activation failed: %d\n", rc);
		return -EIO;
	}
	f->db_loaded = true;
	return 0;
}

static int fpc_store_db(struct fpc_ctx *f)
{
	uint8_t sz_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	int rc = fpc_simple_cmd(f, 4, 6, sz_buf); /* get_db_size */
	if (rc < 0) {
		fprintf(stderr, "fpc-qsee-worker: get_db_size failed: %d\n", rc);
		return -EIO;
	}
	uint32_t total = get32(sz_buf + 12);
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
	uint8_t *cbuf = calloc(1, FPC_PAGE_SIZE);
	if (!cbuf) {
		free(blob);
		(void)fpc_simple_cmd(f, 4, 15, NULL);
		return -ENOMEM;
	}

	uint32_t off = 0;
	uint32_t rem = total;
	int err = 0;
	while (rem > 0) {
		uint32_t chunk = rem < FPC_DB_CHUNK_MAX ? rem : FPC_DB_CHUNK_MAX;
		memset(cbuf, 0, FPC_PAGE_SIZE);
		put32(cbuf + 0, 4);
		put32(cbuf + 4, 16); /* db_store_chunk */
		put32(cbuf + 12, chunk);
		rc = fpc_transfer(f, cbuf, FPC_PAGE_SIZE);
		if (rc < 0 || (uint32_t)rc != rem - chunk) {
			fprintf(stderr, "fpc-qsee-worker: db store chunk failed: rc=%d want=%u\n",
				rc, rem - chunk);
			err = -EIO;
			break;
		}
		memcpy(blob + off, cbuf + 16, chunk);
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
	if (rc != 0)
		return -EIO;
	uint32_t cnt = get32(buf + 8);
	if (cnt > FPC_MAX_TEMPLATES)
		cnt = FPC_MAX_TEMPLATES;
	for (uint32_t i = 0; i < cnt; i++)
		ids[i] = get32(buf + 12 + i * 4);
	*count_out = cnt;
	return 0;
}

static int fpc_get_challenge(struct fpc_ctx *f, uint64_t *challenge)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	int rc = fpc_simple_cmd(f, 3, 2, buf); /* get_enrol_challenge */
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: get_enrol_challenge failed: %d\n", rc);
		return -EIO;
	}
	*challenge = get64(buf + 8);
	if (!*challenge)
		return -EPROTO;
	return 0;
}

static int fpc_authorize_hat(struct fpc_ctx *f, const uint8_t hat[FPC_HAT_SIZE])
{
	uint8_t *auth_buf = calloc(1, FPC_PAGE_SIZE);
	if (!auth_buf)
		return -ENOMEM;
	put32(auth_buf + 0, 3);
	put32(auth_buf + 4, 3); /* authorize_enrol */
	put32(auth_buf + 12, FPC_HAT_SIZE);
	memcpy(auth_buf + 16, hat, FPC_HAT_SIZE);
	int rc = fpc_transfer(f, auth_buf, FPC_PAGE_SIZE);
	explicit_bzero(auth_buf, FPC_PAGE_SIZE);
	free(auth_buf);
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: authorize_enrol refused: %d\n", rc);
		return -EACCES;
	}
	return 0;
}

static int fpc_authorize_challenge(struct fpc_ctx *f, uint64_t challenge)
{
	uint8_t hat[FPC_HAT_SIZE] = { 0 };
	int rc;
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
		while (!rc && used < sizeof(hat)) {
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
			ssize_t n = read(f->ctrl_fd, hat + used, sizeof(hat) - used);
			if (n < 0 && errno == EINTR)
				continue;
			if (n <= 0)
				rc = -ENOKEY;
			else
				used += (size_t)n;
		}
	}
	if (rc) {
		explicit_bzero(hat, sizeof(hat));
		return rc;
	}

	memcpy(f->hat, hat, sizeof(hat));
	f->have_hat = true;
	rc = fpc_authorize_hat(f, hat);
	explicit_bzero(hat, sizeof(hat));
	return rc;
}

static int fpc_authorize(struct fpc_ctx *f)
{
	uint64_t challenge;
	int rc = fpc_get_challenge(f, &challenge);
	if (rc)
		return rc;
	return fpc_authorize_challenge(f, challenge);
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
			int er = fpc_simple_cmd(f, 11, 2, ebuf); /* enrol */
			if (er < 0) {
				fprintf(stderr, "fpc-qsee-worker: enrol error: %d\n", er);
				rc = -EIO;
				goto abort_enrol;
			}
			rem = get32(ebuf + 8);
			if (er == 0) {
				rem = 0;
				if (total == 0)
					total = 1;
				sample_code = 0;
			} else if (er > 0) {
				if (rem > 0) {
					if (total == 0)
						total = rem + 1;
					sample_code = 0;
				} else {
					rem = 1;
					if (total == 0)
						total = 10;
					sample_code = 3;
				}
				if (total > 100)
					total = 100;
			}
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
			/* The FPC1264 TA checks an authorization token before
			 * ending enrollment. Denial's root session hands out a
			 * single token for the whole enrollment, so reuse it
			 * instead of asking the broker for a second connection.
			 */
			if (!f->have_hat)
				return -EACCES;
			rc = fpc_authorize_hat(f, f->hat);
			if (rc)
				return rc;
			uint8_t end_buf[FPC_CMD_DEFAULT_LEN] = { 0 };
			int end_rc = fpc_simple_cmd(f, 11, 3, end_buf); /* end_enrol */
			if (end_rc != 0) {
				fprintf(stderr, "fpc-qsee-worker: end_enrol failed: %d\n", end_rc);
				return -EIO;
			}
			fid = get32(end_buf + 8);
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

static int fpc_set_auth_challenge(struct fpc_ctx *f, uint64_t challenge)
{
	uint8_t buf[FPC_CMD_DEFAULT_LEN] = { 0 };
	put32(buf + 0, 3);
	put32(buf + 4, 1); /* set_auth_challenge */
	memcpy(buf + 8, &challenge, sizeof(challenge));
	int rc = fpc_transfer(f, buf, sizeof(buf));
	if (rc != 0) {
		fprintf(stderr, "fpc-qsee-worker: set_auth_challenge failed: %d\n", rc);
		return -EIO;
	}
	return 0;
}

static int fpc_get_auth_result(struct fpc_ctx *f, uint64_t challenge)
{
	uint8_t *buf = calloc(1, FPC_PAGE_SIZE);
	if (!buf)
		return -ENOMEM;
	put32(buf + 0, 3);
	put32(buf + 4, 4); /* get_auth_result */
	put32(buf + 12, FPC_HAT_SIZE);
	int rc = fpc_transfer(f, buf, FPC_PAGE_SIZE);
	if (rc == 0) {
		const uint8_t *hat = buf + 16;
		uint64_t returned;
		memcpy(&returned, hat + 1, sizeof(returned));
		if (hat[0] || returned != challenge) {
			fprintf(stderr, "fpc-qsee-worker: auth result envelope mismatch\n");
			rc = -EPROTO;
		}
	}
	explicit_bzero(buf, FPC_PAGE_SIZE);
	free(buf);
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

	uint64_t challenge = 0;
	while (!challenge) {
		if (getrandom(&challenge, sizeof(challenge), 0) != (ssize_t)sizeof(challenge)) {
			if (errno == EINTR)
				continue;
			return -EIO;
		}
	}
	rc = fpc_set_auth_challenge(f, challenge);
	if (rc)
		return rc;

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
		if (ir == 0) {
			uint32_t candidate = get32(ibuf + 8);
			if (candidate != 0 && fpc_get_auth_result(f, challenge) == 0) {
				code = 0;
				fid = candidate;
			}
			uint8_t ubuf[FPC_CMD_DEFAULT_LEN] = { 0 };
			int ur = fpc_simple_cmd(f, 11, 5, ubuf); /* update_template */
			if (ur == 0 && get32(ubuf + 8) != 0) {
				if (f->resident)
					f->db_dirty = true;
				else
					(void)fpc_store_db(f);
			}
		} else if (ir == 4 || ir == 12) {
			code = 3;
			if (f->resident)
				f->db_dirty = true;
			else
				(void)fpc_store_db(f);
		} else if (ir > 0) {
			code = 3;
		} else {
			fprintf(stderr, "fpc-qsee-worker: identify failed: %d (0x%x)\n",
				ir, (unsigned)ir);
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
		if (!f->powered)
			rc = fpc_power_on(f);
		if (!rc)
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
		if (!f->resident)
			fpc_power_off(f);
		if (!rc)
			rc = emit_line(f, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		if (!id)
			return -EINVAL;
		if (!f->powered)
			rc = fpc_power_on(f);
		if (!rc)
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
		if (!f->resident)
			fpc_power_off(f);
		if (!rc)
			rc = emit_line(f, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		rc = do_enroll(f);
	} else if (!strcmp(op, "verify")) {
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
		.ctrl_fd = -1,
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

	fprintf(stderr, "FPC1264 QSEECOM resident session ready after %lld ms\n",
		(long long)(monotonic_ms() - t0));
	resident_notify("READY=1\nSTATUS=Holding the FPC1264 QSEECOM session; sensor asleep between requests");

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
			fprintf(stderr, "fpc-qsee-worker: QSEECOM session broken, reopening\n");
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
	if (argc < 3) {
		fprintf(stderr,
			"usage: fpc-qsee-worker <probe|open|list|delete|enroll|verify|serve> <firmware> [id]\n");
		return 1;
	}
	const char *op = argv[1];
	const char *firmware = argv[2];
	(void)prctl(PR_SET_DUMPABLE, 0);

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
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

	struct fpc_ctx f = {
		.fp_fd = -1,
		.ctrl_fd = STDIN_FILENO,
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
