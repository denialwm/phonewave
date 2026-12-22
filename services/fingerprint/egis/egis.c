/* SPDX-License-Identifier: LGPL-2.1-or-later */
#define _GNU_SOURCE
#include "egis.h"
#include "egis-gpfs.h"
#include <linux/qcom_qseecom.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <signal.h>
#include <stdatomic.h>
#include <time.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

#define REQ_SIZE	0x880
#define RSP_SIZE	0x840
#define MSG_OFF_REQ	0x5c
#define MSG_OFF_RSP	0x14
#define DATA_MIN	0x2000
#define FS_ID		0xa
#define FS_SIZE		(20 * 1024)
#define GP_ID		0x7000
#define GP_SIZE		(504 * 1024)

struct listener {
	struct egis *e;
	int fd;
	uint32_t id;
	size_t size;
	uint8_t *buf;
	pthread_t thread;
	bool started;
};

struct egis {
	int fp, app;
	uint32_t app_id;
	int store;
	bool verbose;
	uint32_t irq_seq;
	struct listener l[2];
	atomic_bool stopping;
};

static void wake(int sig) { (void)sig; }

static void put32(uint8_t *p, uint32_t v) { memcpy(p, &v, 4); }
static uint32_t get32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return v; }

static int fs_serve(struct egis *e, uint8_t *m)
{
	uint32_t cmd = get32(m);
	if (e->verbose)
		fprintf(stderr, "egis: fs cmd %#x refused\n", cmd);
	memset(m, 0, 8);
	put32(m, cmd);
	put32(m + 4, cmd == 0x21c ? ENOENT : (uint32_t)-1);	/* GET_ERRNO */
	return 0;
}

static void *listener_thread(void *arg)
{
	struct listener *l = arg;
	while (!atomic_load(&l->e->stopping)) {
		struct qcom_qseecom_listener_buf io = {
			.buf_ptr = (uintptr_t)l->buf, .buf_size = l->size };
		if (ioctl(l->fd, QCOM_QSEECOM_IOC_LISTENER_WAIT, &io)) {
			if (atomic_load(&l->e->stopping)) break;
			if (errno == EINTR || errno == EAGAIN) continue;
			break;
		}
		io.status = l->id == GP_ID ? egis_gpfs(l->e->store, l->buf, l->size, l->e->verbose) : fs_serve(l->e, l->buf);
		if (ioctl(l->fd, QCOM_QSEECOM_IOC_LISTENER_REPLY, &io))
			fprintf(stderr, "egis: listener %#x reply: %m\n", l->id);
	}
	return NULL;
}

static int read_file(const char *path, uint8_t **data, size_t *len)
{
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	struct stat st;
	if (fd < 0 || fstat(fd, &st)) return -errno;
	*data = malloc(st.st_size);
	*len = st.st_size;
	ssize_t n = *data ? read(fd, *data, st.st_size) : -1;
	close(fd);
	return n == st.st_size ? 0 : -EIO;
}

int egis_reset(struct egis *e)
{
	return ioctl(e->fp, TEE_FP_IOC_RESET) ? -errno : 0;
}

/* 0 on an interrupt, 1 on timeout. */
int egis_wait_irq(struct egis *e, int timeout_ms)
{
	struct pollfd p = { .fd = e->fp, .events = POLLIN };
	int r = poll(&p, 1, timeout_ms);
	if (r < 0) return -errno;
	if (!r) return 1;
	uint32_t seq;
	if (read(e->fp, &seq, sizeof(seq)) != sizeof(seq)) return -EIO;
	e->irq_seq = seq;
	return 0;
}

int egis_irq_fd(struct egis *e) { return e->fp; }

int egis_take_irq(struct egis *e)
{
	uint32_t seq;
	if (read(e->fp, &seq, sizeof(seq)) != sizeof(seq)) return -EIO;
	e->irq_seq = seq;
	return 0;
}

struct egis *egis_open(const char *app_path, const char *store_dir, bool verbose)
{
	struct egis *e = calloc(1, sizeof(*e));
	uint8_t *img = NULL;
	size_t img_len = 0;
	if (!e) return NULL;
	e->verbose = verbose;
	e->fp = e->app = e->store = -1;
	struct sigaction sa = { .sa_handler = wake };	/* no SA_RESTART */
	sigaction(SIGUSR1, &sa, NULL);
	if (mkdir(store_dir, 0700) && errno != EEXIST) goto fail;
	e->store = open(store_dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	e->fp = open("/dev/tee_fp", O_RDWR | O_CLOEXEC);
	if (e->store < 0 || e->fp < 0 || ioctl(e->fp, TEE_FP_IOC_ENABLE_POWER) || egis_reset(e))
		goto fail;
	struct tee_fp_state st;
	if (!ioctl(e->fp, TEE_FP_IOC_GET_STATE, &st)) e->irq_seq = st.irq_sequence;
	for (int i = 0; i < 2; i++) {
		struct listener *l = &e->l[i];
		l->e = e;
		l->id = i ? GP_ID : FS_ID;
		l->size = i ? GP_SIZE : FS_SIZE;
		l->buf = calloc(1, l->size);
		l->fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
		struct qcom_qseecom_listener_reg reg = { .listener_id = l->id, .buf_size = l->size };
		if (!l->buf || l->fd < 0) goto fail;
		if (ioctl(l->fd, QCOM_QSEECOM_IOC_REGISTER_LISTENER, &reg)) {
			/* qseecom-secure-storage owns 0x7000 and serves our files. */
			if (l->id == GP_ID && errno == EEXIST) {
				if (verbose) fprintf(stderr, "egis: GP listener served by secure storage\n");
				close(l->fd); l->fd = -1; free(l->buf); l->buf = NULL;
				continue;
			}
			goto fail;
		}
		if (pthread_create(&l->thread, NULL, listener_thread, l)) goto fail;
		l->started = true;
	}
	e->app = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
	if (e->app < 0 || read_file(app_path, &img, &img_len)) goto fail;
	struct qcom_qseecom_load load = { .img_ptr = (uintptr_t)img, .img_len = img_len };
	if (ioctl(e->app, QCOM_QSEECOM_IOC_LOAD, &load)) goto fail;
	e->app_id = load.app_id;
	free(img);
	if (verbose) fprintf(stderr, "egis: app id %u\n", e->app_id);
	return e;
fail:
	fprintf(stderr, "egis: open: %m\n");
	free(img);
	egis_close(e);
	return NULL;
}

void egis_close(struct egis *e)
{
	if (!e) return;
	if (e->app >= 0) close(e->app);		/* unloads the app */
	bool stuck = false;
	atomic_store(&e->stopping, true);
	for (int i = 0; i < 2; i++) {
		struct listener *l = &e->l[i];
		if (l->started) {
			/* SIGUSR1 interrupts LISTENER_WAIT. A signal that lands just
			 * before the thread enters it is lost, so send it again every
			 * 50 ms, for at most 2 s. */
			int r = ETIMEDOUT;
			for (int n = 0; n < 40 && r == ETIMEDOUT; n++) {
				struct timespec t;
				pthread_kill(l->thread, SIGUSR1);
				clock_gettime(CLOCK_REALTIME, &t);
				t.tv_nsec += 50000000;
				if (t.tv_nsec >= 1000000000) {
					t.tv_sec++;
					t.tv_nsec -= 1000000000;
				}
				r = pthread_timedjoin_np(l->thread, NULL, &t);
			}
			if (r) {
				/* Still in the driver: it keeps using its descriptor,
				 * its buffer, the store and this object, so all of
				 * them stay until the process exits. */
				fprintf(stderr, "egis: listener %#x did not stop\n", l->id);
				pthread_detach(l->thread);
				stuck = true;
				continue;
			}
		}
		if (l->fd > 0) close(l->fd);
		free(l->buf);
	}
	if (e->fp >= 0) {
		ioctl(e->fp, TEE_FP_IOC_DISABLE_POWER);
		close(e->fp);
		e->fp = -1;
	}
	if (stuck)
		return;
	if (e->store >= 0) close(e->store);
	free(e);
}

int egis_call(struct egis *e, struct egis_call *c, int32_t *code)
{
	static uint8_t req[REQ_SIZE], rsp[RSP_SIZE];
	uint8_t *msg = req + MSG_OFF_REQ;
	uint32_t out_cap = c->out_len ? *c->out_len : 0;
	uint32_t data_len = c->in_len > out_cap ? c->in_len : out_cap;
	uint8_t *data = NULL;
	int r;

	memset(req, 0, sizeof(req));
	memset(rsp, 0, sizeof(rsp));
	put32(req, 0xe0);
	put32(msg, c->cmd);
	if (c->cmd == EGIS_INIT_ENROLL) memcpy(msg + 0x4e8, &c->q4e8, 8);
	if (c->w4e0) put32(msg + 0x4e0, *c->w4e0);
	if (c->block1) { memcpy(msg + 0x40, c->block1, EGIS_BLOCK1); put32(msg + 0x18, EGIS_BLOCK1); }
	if (c->block2) { memcpy(msg + 0x1a8, c->block2, EGIS_BLOCK2); put32(msg + 0x24, EGIS_BLOCK2); }
	put32(msg + 0x1c, c->in_len);
	put32(msg + 0x20, out_cap);
	put32(rsp + 0x10, (uint32_t)-1);

	if (data_len) {
		size_t alloc = data_len < DATA_MIN ? DATA_MIN : data_len;
		data = calloc(1, alloc);
		if (!data) return -ENOMEM;
		if (c->in_len) memcpy(data, c->in, c->in_len);
		put32(req + 0xc, data_len);
		req[0x1c] = 0x5a;
		struct qcom_qseecom_send_data sd = {
			.send = { .app_id = e->app_id, .req_len = REQ_SIZE, .rsp_len = RSP_SIZE,
				  .req_ptr = (uintptr_t)req, .rsp_ptr = (uintptr_t)rsp },
			.data_ptr = (uintptr_t)data, .data_len = alloc, .data_offset = 4 };
		r = ioctl(e->app, QCOM_QSEECOM_IOC_SEND_DATA, &sd) ? -errno : 0;
	} else {
		struct qcom_qseecom_send s = { .app_id = e->app_id, .req_len = REQ_SIZE,
			.rsp_len = RSP_SIZE, .req_ptr = (uintptr_t)req, .rsp_ptr = (uintptr_t)rsp };
		r = ioctl(e->app, QCOM_QSEECOM_IOC_SEND, &s) ? -errno : 0;
	}
	if (r) goto out;
	int32_t status = (int32_t)get32(rsp + 0x10);
	const uint8_t *reply = rsp + MSG_OFF_RSP;
	uint32_t type = get32(reply + 8);
	*code = (int32_t)get32(reply + 0xc);
	if (status) { r = -EPROTO; *code = status; goto out; }
	if (type == 6 && c->w4e0) *c->w4e0 = get32(reply + 0x4e0);
	if (c->block1) memcpy(c->block1, reply + 0x40, EGIS_BLOCK1);
	if (c->block2) memcpy(c->block2, reply + 0x1a8, EGIS_BLOCK2);
	if (c->out_len) {
		uint32_t n = get32(reply + 0x38);
		if (c->out && data && n && n <= out_cap) memcpy(c->out, data, n);
		*c->out_len = n <= out_cap ? n : 0;
	}
	if (e->verbose)
		fprintf(stderr, "egis: cmd %#x -> type %u code %d op %u/%u\n", c->cmd, type, *code,
			c->block1 ? get32(c->block1) : 0, c->block1 ? get32(c->block1 + 4) : 0);
out:
	free(data);
	return r;
}

int egis_opcode(struct egis *e, uint8_t *b1, int irq_timeout_ms)
{
	uint32_t op = get32(b1), arg = get32(b1 + 4);
	switch (op) {
	case EGIS_OP_WAIT_IRQ: {
		int r = egis_wait_irq(e, irq_timeout_ms);
		return r;
	}
	case EGIS_OP_SLEEP:
		usleep(arg * 1000);
		return 0;
	case EGIS_OP_RESET:
		return egis_reset(e);
	default:
		return 0;
	}
}
