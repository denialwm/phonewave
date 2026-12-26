/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for the Goodix GF3626 capacitive power-key sensor
 * on Qualcomm QTEE (/dev/tee0): the ASUS Zenfone 9 (ai2202).
 *
 * Loads ASUS's signed goodixfp64 unchanged (the stock split .mdt + .bNN, or
 * one assembled ELF) through IQSEEComCompatAppLoader (service 122), serves
 * its file callbacks from a private folder (goodix/goodix-storage.h), and
 * drives power, reset and interrupts through /dev/tee_fp. The phone has no
 * Gatekeeper the app trusts, so enrollment is authorized by fprintd's own
 * check and the app's token check is turned off at start through its test
 * configuration. No images, tokens or template bytes are logged. */
#define _GNU_SOURCE
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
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

#include "gf3626-qtee-packets.h"

static volatile sig_atomic_t worker_stopping;

#define GFQ_TEE_DEVICE		"/dev/tee0"
#define GFQ_FP_DEVICE		"/dev/tee_fp"
#define GFQ_TA_NAME		"goodixfp64"
#define GFQ_APP_LOADER_SID	122u
#define GFQ_MAX_TA_SIZE		(32u * 1024u * 1024u)
#define GFQ_MAX_MDT_SIZE	(64u * 1024u)
#define GFQ_GROUP		0u

#define GFQ_STATE		"/var/lib/phonewave-fingerprint/gf3626-qtee"
#define GFQ_CALIBRATION		GFQ_STATE "/factory"
#define GFQ_TEMPLATES		GFQ_STATE "/fpdata"
#define GFQ_RUNTIME		"/run/phonewave-fingerprint"
#define GFQ_SOCKET		GFQ_RUNTIME "/worker.sock"

/* libqcomtee calls and the parameters goodix-storage.h builds with. */
static struct qcomtee_param in(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_INPUT, .ubuf = { p, n } };
}

static struct qcomtee_param out(void *p, size_t n)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_UBUF_OUTPUT, .ubuf = { p, n } };
}

static struct qcomtee_param obj(struct qcomtee_object *o)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_INPUT, .object = o };
}

static struct qcomtee_param newobj(void)
{
	return (struct qcomtee_param){ .attr = QCOMTEE_OBJREF_OUTPUT };
}

/* The listener thread waits in the TEE's supplicant ioctl; stopping it
 * cancels the thread there. */
static int tee_call(int fd, unsigned long op, ...)
{
	va_list ap;
	va_start(ap, op);
	void *p = va_arg(ap, void *);
	va_end(ap);
	int old;
	pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &old);
	int ret = ioctl(fd, op, p), saved = errno;
	pthread_setcanceltype(old, NULL);
	errno = saved;
	return ret;
}

static int invoke(struct qcomtee_object *o, const char *name, uint32_t op,
		  struct qcomtee_param *p, int count)
{
	qcomtee_result_t result = UINT32_MAX;
	int ret = qcomtee_object_invoke(o, op, p, count, &result);
	fprintf(stderr, "%s: transport=%d service=%d\n", name, ret, (int32_t)result);
	return ret ? -1 : (int32_t)result;
}

/* ASUS's app keeps its prints in /data/vendor_de/<user>/fpdata/; the worker
 * keeps one user, 0. */
#define GOODIX_TEMPLATE_ROOT "/data/vendor_de/0/fpdata/"
#include "../goodix/goodix-storage.h"
#include "../goodix/shared-gpfs.h"

struct gfq_time_listener {
	struct qcomtee_object callback;
	struct qcomtee_object *memory;
	uint32_t is64;
};

struct gfq_ctx {
	struct qcomtee_object *root;
	struct qcomtee_object *env;
	struct qcomtee_object *loader;
	struct qcomtee_object *app;
	struct qcomtee_object *shm;
	struct goodix_storage storage;
	struct gfq_time_listener *time;
	uint8_t *irq_buf;
	int fp_fd;
	int ctrl_fd;
	FILE *records;
	uint32_t token;
	uint8_t config[GFQ_CONFIG_LEN];
	bool powered;
	bool initialized;
	bool broken;
	bool resident;
};

static int64_t monotonic_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static uint64_t realtime_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_REALTIME, &ts) < 0)
		return 0;
	return (uint64_t)ts.tv_sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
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

static void heartbeat(struct gfq_ctx *g)
{
	if (g->resident)
		resident_notify("WATCHDOG=1");
}

static void on_signal(int sig)
{
	(void)sig;
	worker_stopping = 1;
}

static int emit_line(struct gfq_ctx *g, const char *line)
{
	return fprintf(g->records, "%s\n", line) < 0 || fflush(g->records) ? -EPIPE : 0;
}

/* --- QTEE's time listener ------------------------------------------------ */

static qcomtee_result_t time_dispatch(struct qcomtee_object *object, qcomtee_op_t op,
				      struct qcomtee_param *p, int n)
{
	if (op == 1 && !n)
		return 0;
	if (op || n != 6 || p[0].attr != QCOMTEE_UBUF_OUTPUT ||
	    p[1].attr != QCOMTEE_UBUF_OUTPUT || p[1].ubuf.size < 4)
		return 2;
	for (int i = 2; i < 6; i++)
		if (p[i].attr != QCOMTEE_OBJREF_OUTPUT)
			return 2;
	struct gfq_time_listener *l = container_of(object, struct gfq_time_listener, callback);
	struct timespec utc = { 0 }, up = { 0 };
	struct tm date = { 0 };
	clock_gettime(CLOCK_REALTIME, &utc);
	clock_gettime(CLOCK_MONOTONIC, &up);
	time_t now = utc.tv_sec;
	gmtime_r(&now, &date);
	int32_t tm[9] = { date.tm_sec, date.tm_min, date.tm_hour, date.tm_mday, date.tm_mon,
			  date.tm_year, date.tm_wday, date.tm_yday, date.tm_isdst };
	uint8_t *mem = qcomtee_memory_object_addr(l->memory);
	if (!gfq_time_reply(mem, GFQ_TIME_BUF_LEN, utc.tv_sec, (uint32_t)utc.tv_nsec, tm,
			    (uint64_t)up.tv_sec * 1000u + (uint64_t)up.tv_nsec / 1000000u))
		fprintf(stderr, "gf3626-qtee-worker: unsupported time command=%#x\n", gf_get32(mem));
	p[0].ubuf.addr = NULL;
	p[0].ubuf.size = 0;
	l->is64 = 1;
	p[1].ubuf.addr = &l->is64;
	p[1].ubuf.size = 4;
	for (int i = 2; i < 6; i++)
		p[i].object = NULL;
	return 0;
}

static int time_supported(qcomtee_op_t op)
{
	return op <= 1 || op == QCOMTEE_OBJREF_OP_RELEASE;
}

static void time_release(struct qcomtee_object *o)
{
	struct gfq_time_listener *l = container_of(o, struct gfq_time_listener, callback);
	if (l->memory)
		qcomtee_memory_object_release(l->memory);
	free(l);
}

static void time_error(struct qcomtee_object *o, int e)
{
	(void)o;
	if (e)
		fprintf(stderr, "gf3626-qtee-worker: time callback error=%d\n", e);
}

static struct qcomtee_object_ops time_ops = {
	.release = time_release,
	.dispatch = time_dispatch,
	.error = time_error,
	.supported = time_supported,
};

/* Best effort: the app may never ask, and another service may own it. The
 * storage's registration object carries it, and its listener thread serves
 * it. */
static void time_start(struct gfq_ctx *g)
{
	struct gfq_time_listener *l = calloc(1, sizeof(*l));
	if (!l || !g->storage.registration)
		goto fail;
	if (qcomtee_object_cb_init(&l->callback, &time_ops, g->root))
		goto fail;
	if (qcomtee_memory_object_alloc(GFQ_TIME_BUF_LEN, g->root, &l->memory)) {
		qcomtee_object_refs_dec(&l->callback);
		return;
	}
	memset(qcomtee_memory_object_addr(l->memory), 0, GFQ_TIME_BUF_LEN);
	uint32_t id = GFQ_TIME_LISTENER_ID;
	qcomtee_object_refs_inc(&l->callback);
	struct qcomtee_param reg[] = { in(&id, 4), obj(&l->callback), obj(l->memory) };
	qcomtee_result_t status = UINT32_MAX;
	int r = qcomtee_object_invoke(g->storage.registration, 0, reg, 3, &status);
	fprintf(stderr, "register listener %#x: transport=%d service=%d\n", id, r,
		(int32_t)status);
	if (r)
		qcomtee_object_refs_dec(&l->callback);
	if (r || status) {
		qcomtee_object_refs_dec(&l->callback);
		return;
	}
	g->time = l;
	return;
fail:
	free(l);
}

/* --- The trusted app ------------------------------------------------------ */

static int read_all(int fd, uint8_t *buf, size_t size)
{
	size_t got = 0;
	while (got < size) {
		ssize_t n = read(fd, buf + got, size - got);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EIO;
		got += (size_t)n;
	}
	return 0;
}

static int open_regular(const char *path, size_t max, size_t *size)
{
	int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0) {
		int err = -errno;
		fprintf(stderr, "gf3626-qtee-worker: open %s: %s\n", path, strerror(-err));
		return err;
	}
	struct stat st;
	if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size <= 0 ||
	    (uint64_t)st.st_size > max) {
		close(fd);
		fprintf(stderr, "gf3626-qtee-worker: invalid firmware file %s\n", path);
		return -EINVAL;
	}
	*size = (size_t)st.st_size;
	return fd;
}

static bool is_mdt(const char *path)
{
	size_t n = strlen(path);
	return n > 4 && !strcmp(path + n - 4, ".mdt");
}

/* The app in one shared buffer: an assembled ELF as it is, or the split
 * .mdt's headers with each segment's .bNN beside it at its file offset. */
static struct qcomtee_object *read_app(struct gfq_ctx *g, const char *path)
{
	struct qcomtee_object *mem = NULL;
	uint8_t *head = NULL;
	size_t size = 0;
	int fd = open_regular(path, is_mdt(path) ? GFQ_MAX_MDT_SIZE : GFQ_MAX_TA_SIZE, &size);
	if (fd < 0)
		return NULL;

	if (!is_mdt(path)) {
		if (size < sizeof(Elf64_Ehdr) || qcomtee_memory_object_alloc(size, g->root, &mem))
			goto fail;
		uint8_t *m = qcomtee_memory_object_addr(mem);
		if (read_all(fd, m, size) || memcmp(m, "\177ELF\002\001", 6))
			goto fail;
		close(fd);
		return mem;
	}

	head = malloc(size);
	if (!head || read_all(fd, head, size))
		goto fail;
	close(fd);
	fd = -1;
	Elf64_Ehdr eh;
	if (size < sizeof(eh))
		goto fail;
	memcpy(&eh, head, sizeof(eh));
	if (memcmp(eh.e_ident, "\177ELF\002\001", 6) || eh.e_phentsize != sizeof(Elf64_Phdr) ||
	    !eh.e_phnum || eh.e_phnum > 32 || eh.e_phoff > size ||
	    (size_t)eh.e_phnum * sizeof(Elf64_Phdr) > size - eh.e_phoff)
		goto fail;
	/* Only the headers: the hash segment the .mdt carries after them
	 * comes from its own .bNN, and the gaps stay zero. */
	size_t hdr = eh.e_phoff + (size_t)eh.e_phnum * sizeof(Elf64_Phdr);
	if (hdr < sizeof(eh))
		hdr = sizeof(eh);
	size_t total = hdr;
	for (unsigned i = 0; i < eh.e_phnum; i++) {
		Elf64_Phdr ph;
		memcpy(&ph, head + eh.e_phoff + i * sizeof(ph), sizeof(ph));
		if (ph.p_offset > GFQ_MAX_TA_SIZE || ph.p_filesz > GFQ_MAX_TA_SIZE - ph.p_offset)
			goto fail;
		if (ph.p_filesz && ph.p_offset + ph.p_filesz > total)
			total = (size_t)(ph.p_offset + ph.p_filesz);
	}
	if (qcomtee_memory_object_alloc(total, g->root, &mem))
		goto fail;
	uint8_t *m = qcomtee_memory_object_addr(mem);
	memset(m, 0, total);
	memcpy(m, head, hdr);
	char segment[PATH_MAX];
	size_t stem = strlen(path) - 4;
	for (unsigned i = 0; i < eh.e_phnum; i++) {
		Elf64_Phdr ph;
		memcpy(&ph, head + eh.e_phoff + i * sizeof(ph), sizeof(ph));
		if (!ph.p_filesz)
			continue;
		if (snprintf(segment, sizeof(segment), "%.*s.b%02u", (int)stem, path, i) >=
		    (int)sizeof(segment))
			goto fail;
		size_t got = 0;
		fd = open_regular(segment, GFQ_MAX_TA_SIZE, &got);
		if (fd < 0)
			goto fail;
		if (got != ph.p_filesz || read_all(fd, m + ph.p_offset, got)) {
			fprintf(stderr, "gf3626-qtee-worker: segment %s does not match its header\n",
				segment);
			goto fail;
		}
		close(fd);
		fd = -1;
	}
	free(head);
	return mem;
fail:
	if (fd >= 0)
		close(fd);
	free(head);
	if (mem)
		qcomtee_memory_object_release(mem);
	fprintf(stderr, "gf3626-qtee-worker: cannot read the trusted app %s\n", path);
	return NULL;
}

static void gfq_close_session(struct gfq_ctx *g)
{
	if (g->app) {
		(void)invoke(g->app, "unload goodixfp64", 2, NULL, 0);
		qcomtee_object_refs_dec(g->app);
		g->app = NULL;
	}
	/* Unload the app before unregistering the file services it owns. */
	storage_stop(&g->storage);
	if (g->time) {
		qcomtee_object_refs_dec(&g->time->callback);
		g->time = NULL;
	}
	if (g->shm) {
		explicit_bzero(qcomtee_memory_object_addr(g->shm), GFQ_SHM_SIZE);
		qcomtee_memory_object_release(g->shm);
		g->shm = NULL;
	}
	if (g->loader) {
		qcomtee_object_refs_dec(g->loader);
		g->loader = NULL;
	}
	if (g->env) {
		qcomtee_object_refs_dec(g->env);
		g->env = NULL;
	}
	if (g->root) {
		qcomtee_object_refs_dec(g->root);
		g->root = NULL;
	}
	g->initialized = false;
	g->token = 0;
}

/* A root folder nobody else writes; with private, nobody else reads it. */
static int make_dir(const char *path, bool private)
{
	if (mkdir(path, 0700) && errno != EEXIST)
		return -errno;
	struct stat st;
	if (lstat(path, &st) || !S_ISDIR(st.st_mode) || st.st_uid ||
	    (st.st_mode & (private ? 077 : 022)))
		return -EACCES;
	return 0;
}

static int gfq_open_session(struct gfq_ctx *g, const char *firmware_path)
{
	if (!firmware_path || !*firmware_path || !strcmp(firmware_path, "-")) {
		fprintf(stderr, "gf3626-qtee-worker: firmware path is required\n");
		return -EINVAL;
	}
	if (make_dir("/var/lib/phonewave-fingerprint", false) || make_dir(GFQ_STATE, true) ||
	    make_dir(GFQ_CALIBRATION, true)) {
		fprintf(stderr, "gf3626-qtee-worker: %s is not root-only\n", GFQ_STATE);
		return -EACCES;
	}

	g->root = qcomtee_object_root_init(GFQ_TEE_DEVICE, tee_call, NULL, NULL);
	if (!g->root) {
		fprintf(stderr, "gf3626-qtee-worker: qcomtee root init failed\n");
		return -ENODEV;
	}
	uint8_t identity[] = {
		0xa2, 1, 0, 3, 0x6d, 'g', 'f', '3', '6', '2', '6', '-', 'w', 'o', 'r', 'k', 'e', 'r',
	};
	struct qcomtee_param reg[] = { in(identity, sizeof(identity)), newobj() };
	if (invoke(g->root, "registerLegacy", 1, reg, 2) || !reg[1].object)
		goto fail;
	g->env = reg[1].object;

	uint32_t sid = GFQ_APP_LOADER_SID;
	struct qcomtee_param op[] = { in(&sid, sizeof(sid)), newobj() };
	if (invoke(g->env, "open IQSEEComCompatAppLoader", 0, op, 2) || !op[1].object)
		goto fail;
	g->loader = op[1].object;

	/* A worker that just ended may still be unloading the app. */
	for (int tries = 0;; tries++) {
		char name[] = GFQ_TA_NAME;
		uint32_t arch = 0;
		struct qcomtee_param find[] = { in(name, sizeof(name) - 1), out(&arch, 4), newobj() };
		int present = invoke(g->loader, "lookup goodixfp64", 2, find, 3);
		if (present == 23)
			break;
		if (present)
			goto fail;
		qcomtee_object_refs_dec(find[2].object);
		if (tries == 20 || worker_stopping)
			goto fail;
		usleep(50000);
	}

	/* goodix-secure-storage serves GPFS while it runs; FS is always ours. */
	if (storage_start(&g->storage, g->root, g->env, GFQ_CALIBRATION, GFQ_TEMPLATES,
			  !shared_gpfs_active()))
		goto fail;
	time_start(g);

	if (qcomtee_memory_object_alloc(GFQ_SHM_SIZE, g->root, &g->shm) || !g->shm)
		goto fail;
	memset(qcomtee_memory_object_addr(g->shm), 0, GFQ_SHM_SIZE);

	struct qcomtee_object *mem = read_app(g, firmware_path);
	if (!mem)
		goto fail;
	struct qcomtee_param ld[] = {
		in((void *)GFQ_TA_NAME, sizeof(GFQ_TA_NAME) - 1), obj(mem), newobj(),
	};
	int res = invoke(g->loader, "load goodixfp64", 0, ld, 3);
	qcomtee_memory_object_release(mem);
	if (res || !ld[2].object)
		goto fail;
	g->app = ld[2].object;
	g->broken = false;
	return 0;
fail:
	gfq_close_session(g);
	return -EIO;
}

static void gfq_reset(struct gfq_ctx *g)
{
	if (g->fp_fd >= 0 && g->powered)
		(void)ioctl(g->fp_fd, TEE_FP_IOC_RESET);
}

/* One command: >= 0 the app's status, < 0 a transport failure. */
static int gfq_invoke(struct gfq_ctx *g, uint32_t target, uint32_t cmd_id,
		      uint8_t *buf, uint32_t len)
{
	if (!g->app || !g->shm || len < GFQ_HDR_SIZE || len > GFQ_SHM_SIZE)
		return -EINVAL;
	heartbeat(g);

	uint8_t req[GFQ_REQ_SIZE], req_out[GFQ_REQ_SIZE] = { 0 };
	uint8_t rsp[GFQ_RSP_SIZE] = { 0 }, rsp_out[GFQ_RSP_SIZE] = { 0 };
	uint32_t offsets[4] = { 0 };
	uint32_t is64 = 0;
	gfq_build_request(req, ++g->token, target, realtime_ms(), cmd_id, len);
	uint8_t *shm = qcomtee_memory_object_addr(g->shm);
	memcpy(shm, buf, len);

	struct qcomtee_param p[] = {
		in(req, sizeof(req)), in(rsp, sizeof(rsp)), in(offsets, sizeof(offsets)),
		in(&is64, sizeof(is64)), out(req_out, sizeof(req_out)),
		out(rsp_out, sizeof(rsp_out)), obj(g->shm), obj(NULL), obj(NULL), obj(NULL),
	};
	qcomtee_result_t svc = UINT32_MAX;
	int r = qcomtee_object_invoke(g->app, 0, p, 10, &svc);
	if (r || svc || p[5].ubuf.size < 8) {
		fprintf(stderr, "gf3626-qtee-worker: command %u failed r=%d svc=%d\n",
			cmd_id, r, (int32_t)svc);
		explicit_bzero(shm, len);
		g->broken = true;
		return -EIO;
	}
	memcpy(buf, shm, len);
	explicit_bzero(shm, len);

	int64_t st = gfq_decode_response(rsp_out);
	if (st < 0) {
		fprintf(stderr, "gf3626-qtee-worker: command %u refused by the app\n", cmd_id);
		return -EIO;
	}
	if (buf[GFQ_HDR_RESET_OFF])
		gfq_reset(g);
	return (int)st;
}

static int gfq_cmd(struct gfq_ctx *g, uint32_t cmd_id, uint8_t *buf, uint32_t len)
{
	return gfq_invoke(g, GFQ_TARGET_HAL, cmd_id, buf, len);
}

static int gfq_simple(struct gfq_ctx *g, uint32_t cmd_id, uint32_t len)
{
	uint8_t buf[GFQ_LEN_DETECT_SENSOR] = { 0 };
	if (len > sizeof(buf))
		return -EINVAL;
	return gfq_cmd(g, cmd_id, buf, len);
}

static int gfq_cancel(struct gfq_ctx *g)
{
	return gfq_simple(g, GF_CMD_CANCEL, GFQ_LEN_CANCEL);
}

/* --- The sensor ------------------------------------------------------------ */

static int gfq_power_on(struct gfq_ctx *g)
{
	if (g->powered)
		return 0;
	/* Power comes up with a reset of the sensor. */
	if (ioctl(g->fp_fd, TEE_FP_IOC_ENABLE_POWER) < 0)
		return -errno;
	g->powered = true;
	return 0;
}

static void gfq_power_off(struct gfq_ctx *g)
{
	if (!g->powered)
		return;
	if (g->initialized && !g->broken)
		(void)gfq_cancel(g);
	(void)ioctl(g->fp_fd, TEE_FP_IOC_DISABLE_POWER);
	g->powered = false;
	g->initialized = false;
}

static void gfq_drain_irq(struct gfq_ctx *g)
{
	struct pollfd p = { .fd = g->fp_fd, .events = POLLIN };
	uint32_t seq;
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		if (read(g->fp_fd, &seq, sizeof(seq)) <= 0)
			break;
	}
}

static int gfq_irq_level(struct gfq_ctx *g)
{
	struct tee_fp_state st = { 0 };
	if (ioctl(g->fp_fd, TEE_FP_IOC_GET_STATE, &st) < 0)
		return -errno;
	return st.irq_level > 0;
}

/* One interrupt through the app's steps (hal_milan_irq): the type, the
 * image and its processing, the polling while the finger stays, and the
 * comparison's retries, which come without another interrupt. */
static int gfq_process_irq(struct gfq_ctx *g, struct gfq_irq *irq)
{
	uint8_t *b = g->irq_buf;
	gfq_build_irq(b);
	int st = gfq_cmd(g, GF_CMD_IRQ, b, GFQ_LEN_IRQ);
	if (st < 0)
		return st;
	uint32_t step = gf_get32(b + GFQ_IRQ_STEP_OFF);
	if (step == GFQ_IRQ_STEP_GET_IMAGE) {
		st = gfq_cmd(g, GF_CMD_IRQ, b, GFQ_LEN_IRQ);
		if (st < 0)
			return st;
		step = gf_get32(b + GFQ_IRQ_STEP_OFF);
	}
	if (step == GFQ_IRQ_STEP_POST_GET_IMAGE) {
		st = gfq_cmd(g, GF_CMD_IRQ, b, GFQ_LEN_IRQ);
		if (st < 0)
			return st;
		step = gf_get32(b + GFQ_IRQ_STEP_OFF);
	}
	for (int i = 0; i < 30 && step == GFQ_IRQ_STEP_POLLING && !worker_stopping; i++) {
		st = gfq_cmd(g, GF_CMD_IRQ, b, GFQ_LEN_IRQ);
		if (st < 0)
			return st;
		step = gf_get32(b + GFQ_IRQ_STEP_OFF);
		if (gf_get32(b + GFQ_IRQ_TYPE_OFF) & GF_IRQ_IMAGE_MASK)
			break;
	}
	for (int i = 0; i < 16 && st == (int)GF_ERROR_MATCH_FAIL_AND_RETRY && !worker_stopping; i++) {
		gf_put32(b + GFQ_IRQ_STEP_OFF, GFQ_IRQ_STEP_POLLING);
		st = gfq_cmd(g, GF_CMD_IRQ, b, GFQ_LEN_IRQ);
		if (st < 0)
			return st;
		if (!(gf_get32(b + GFQ_IRQ_TYPE_OFF) & GF_IRQ_IMAGE_MASK))
			break;
	}
	gfq_parse_irq(b, (uint32_t)st, irq);
	if (irq->type & (GFQ_IRQ_RESET_FIRST_MASK | GFQ_IRQ_FARGO_ERR_MASK)) {
		fprintf(stderr, "gf3626-qtee-worker: sensor asked for a reset (irq=%#x)\n",
			irq->type);
		gfq_reset(g);
	}
	return 0;
}

static int read_control_line(struct gfq_ctx *g, char *line, size_t cap, int timeout_ms)
{
	size_t used = 0;
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	while (used + 1 < cap) {
		if (worker_stopping)
			return -ECANCELED;
		heartbeat(g);
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p = { .fd = g->ctrl_fd, .events = POLLIN };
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
		ssize_t n = read(g->ctrl_fd, &c, 1);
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

/* Waits for the sensor's interrupt while the control stream may cancel.
 * In verification standby, "suspend" keeps the sensor powered and armed:
 * tee-fp makes its interrupt a wakeup source across suspend, and the event
 * stays unread until "resume", so the touch that woke the phone is served
 * at once. Returns 0 for an interrupt, 2 after a suspend and resume, < 0
 * for cancel, timeout or error. */
static int gfq_wait_irq(struct gfq_ctx *g, bool allow_suspend, int timeout_ms)
{
	int64_t deadline = timeout_ms >= 0 ? monotonic_ms() + timeout_ms : INT64_MAX;

	if (gfq_irq_level(g) > 0) {
		gfq_drain_irq(g);
		return 0;
	}
	while (!worker_stopping) {
		heartbeat(g);
		int wait = 500;
		if (timeout_ms >= 0) {
			int64_t rem = deadline - monotonic_ms();
			if (rem <= 0)
				return -ETIMEDOUT;
			if (rem < wait)
				wait = (int)rem;
		}
		struct pollfd p[2] = {
			{ .fd = g->ctrl_fd, .events = POLLIN },
			{ .fd = g->fp_fd, .events = POLLIN },
		};
		int r = poll(p, 2, wait);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -errno;
		if (!r)
			continue;
		if (p[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) {
			char cmd[64];
			if (read_control_line(g, cmd, sizeof(cmd), 100) < 0)
				return -ECANCELED;
			if (!allow_suspend || strcmp(cmd, "suspend"))
				return -ECANCELED;
			if (emit_line(g, "UFW1 suspended") < 0)
				return -EPIPE;
			for (;;) {
				if (read_control_line(g, cmd, sizeof(cmd), -1) < 0)
					return -ECANCELED;
				if (!strcmp(cmd, "resume"))
					break;
			}
			if (emit_line(g, "UFW1 resumed") < 0)
				return -EPIPE;
			return 2;
		}
		if (p[1].revents & POLLIN) {
			gfq_drain_irq(g);
			return 0;
		}
		if (p[1].revents & (POLLERR | POLLHUP | POLLNVAL))
			return -EIO;
	}
	return -ECANCELED;
}

static int gfq_wait_finger_up(struct gfq_ctx *g, int timeout_ms)
{
	int64_t deadline = monotonic_ms() + timeout_ms;

	while (!worker_stopping) {
		int64_t left = deadline - monotonic_ms();
		if (left <= 0)
			return -ETIMEDOUT;
		int rc = gfq_wait_irq(g, false, (int)left);
		if (rc < 0)
			return rc;
		struct gfq_irq irq;
		rc = gfq_process_irq(g, &irq);
		if (rc < 0)
			return rc;
		if (irq.type & GF_IRQ_FINGER_UP_MASK)
			return 0;
	}
	return -ECANCELED;
}

/* After power-up and initialisation the sensor reports its resets; serve
 * them before arming it. */
static void gfq_drain_reset_irqs(struct gfq_ctx *g)
{
	for (int i = 0; i < 4 && !worker_stopping; i++) {
		if (gfq_irq_level(g) <= 0) {
			struct pollfd p = { .fd = g->fp_fd, .events = POLLIN };
			if (poll(&p, 1, 80) <= 0)
				break;
		}
		gfq_drain_irq(g);
		struct gfq_irq irq;
		if (gfq_process_irq(g, &irq) < 0)
			break;
		fprintf(stderr, "gf3626-qtee-worker: init irq type=%#x status=%u\n",
			irq.type, irq.status);
	}
}

static int gfq_ensure_init(struct gfq_ctx *g)
{
	if (g->initialized)
		return 0;
	int rc = gfq_power_on(g);
	if (rc)
		return rc;

	uint8_t detect[GFQ_LEN_DETECT_SENSOR];
	int st = -EIO;
	for (int attempt = 0; attempt < 4 && !worker_stopping; attempt++) {
		memset(detect, 0, sizeof(detect));
		st = gfq_cmd(g, GF_CMD_DETECT_SENSOR, detect, sizeof(detect));
		if (st == 0 || g->broken)
			break;
		gfq_reset(g);
		usleep(5000);
	}
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: detect_sensor failed: %d\n", st);
		return -EIO;
	}
	memcpy(g->config, detect + GFQ_HDR_SIZE, GFQ_CONFIG_LEN);
	fprintf(stderr, "gf3626-qtee-worker: chip type=%u series=%u max_fingers=%u\n",
		gf_get32(g->config + GFQ_CFG_CHIP_TYPE_OFF),
		gf_get32(g->config + GFQ_CFG_CHIP_SERIES_OFF),
		gf_get32(g->config + GFQ_CFG_MAX_FINGERS_OFF));

	uint8_t cfg[GFQ_LEN_TEST_SET_CONFIG];
	if (gfq_build_hat_check_off(cfg, g->config)) {
		st = gfq_invoke(g, GFQ_TARGET_TEST, GF_CMD_TEST_SET_CONFIG, cfg, sizeof(cfg));
		if (st != 0) {
			fprintf(stderr, "gf3626-qtee-worker: token check stays on: %d\n", st);
			if (st < 0)
				return st;
		} else {
			g->config[GFQ_CFG_HAT_CHECK_OFF] = 0;
		}
	}

	uint8_t init[GFQ_LEN_INIT] = { 0 };
	st = gfq_cmd(g, GF_CMD_INIT, init, sizeof(init));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: init failed: %d\n", st);
		return -EIO;
	}
	uint8_t fin[GFQ_LEN_INIT_FINISHED] = { 0 };
	st = gfq_cmd(g, GF_CMD_INIT_FINISHED, fin, sizeof(fin));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: init_finished failed: %d\n", st);
		return -EIO;
	}
	fprintf(stderr, "gf3626-qtee-worker: sensor %ux%u\n",
		gf_get16(fin + GFQ_INIT_FINISHED_W_OFF), gf_get16(fin + GFQ_INIT_FINISHED_H_OFF));

	gfq_drain_reset_irqs(g);
	(void)gfq_simple(g, GF_CMD_SCREEN_ON, GFQ_LEN_SCREEN_ON);

	uint8_t grp[GFQ_LEN_SET_ACTIVE_GROUP] = { 0 };
	gf_put32(grp + GFQ_GROUP_OFF, GFQ_GROUP);
	st = gfq_cmd(g, GF_CMD_SET_ACTIVE_GROUP, grp, sizeof(grp));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: set_active_group failed: %d\n", st);
		if (st < 0)
			return st;
	}
	/* Idle until an operation arms it. */
	(void)gfq_cancel(g);
	gfq_drain_irq(g);
	g->initialized = !g->broken;
	return g->initialized ? 0 : -EIO;
}

static int gfq_save(struct gfq_ctx *g, uint32_t gid, uint32_t fid)
{
	uint8_t buf[GFQ_LEN_SAVE];
	gfq_build_finger(buf, sizeof(buf), gid, fid);
	int st = gfq_cmd(g, GF_CMD_SAVE, buf, sizeof(buf));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: save(%u) failed: %d\n", fid, st);
		return st < 0 ? st : -EIO;
	}
	return 0;
}

/* --- Operations ------------------------------------------------------------ */

static int do_enroll(struct gfq_ctx *g)
{
	int rc = gfq_ensure_init(g);
	if (rc)
		return rc;
	gfq_drain_irq(g);

	uint8_t pre[GFQ_LEN_PRE_ENROLL] = { 0 };
	int st = gfq_cmd(g, GF_CMD_PRE_ENROLL, pre, sizeof(pre));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: pre_enroll failed: %d\n", st);
		return -EIO;
	}
	uint8_t hat[GF_HAT_SIZE];
	gfq_challenge_token(hat, gf_get64(pre + GFQ_CHALLENGE_OFF));
	uint8_t ebuf[GFQ_LEN_ENROLL];
	gfq_build_enroll(ebuf, GFQ_GROUP, hat);
	explicit_bzero(hat, sizeof(hat));
	st = gfq_cmd(g, GF_CMD_ENROLL, ebuf, sizeof(ebuf));
	explicit_bzero(ebuf, sizeof(ebuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: enroll start failed: %d\n", st);
		(void)gfq_simple(g, GF_CMD_POST_ENROLL, GFQ_LEN_POST_ENROLL);
		return st < 0 ? st : -EACCES;
	}
	gfq_drain_irq(g);

	rc = emit_line(g, "UFW1 prepared");
	if (rc)
		goto abort;

	uint32_t total = 0, last_rem = 0, fid = 0, gid = GFQ_GROUP;
	for (int iter = 0; iter < 120 && !worker_stopping; iter++) {
		char cmd[64];
		rc = read_control_line(g, cmd, sizeof(cmd), 120000);
		if (rc)
			goto abort;
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort;
		}

		struct gfq_irq irq = { 0 };
		bool finger_up = false, got = false;
		while (!got && !worker_stopping) {
			rc = gfq_wait_irq(g, false, 120000);
			if (rc < 0)
				goto abort;
			rc = gfq_process_irq(g, &irq);
			if (rc < 0)
				goto abort;
			if (irq.type & GF_IRQ_FINGER_UP_MASK)
				finger_up = true;
			got = gfq_irq_final(&irq, false);
		}
		if (!got) {
			rc = -ECANCELED;
			goto abort;
		}
		rc = emit_line(g, "UFW1 captured");
		if (rc)
			goto abort;

		uint32_t code = GFQ_CODE_RETRY, rem = last_rem;
		if (irq.status == GF_SUCCESS) {
			code = GFQ_CODE_OK;
			fid = irq.fid;
			gid = irq.gid;
			rem = irq.remaining > 100u ? 100u : irq.remaining;
			if (!total)
				total = rem + 1u;
			if (total < rem + 1u)
				total = rem + 1u;
			last_rem = rem;
		} else {
			fprintf(stderr, "gf3626-qtee-worker: enroll sample status=%u\n", irq.status);
		}
		if (fprintf(g->records, "UFW1 sample %u %u 0 %u\n", code, rem, total) < 0 ||
		    fflush(g->records)) {
			rc = -EPIPE;
			goto abort;
		}
		rc = read_control_line(g, cmd, sizeof(cmd), 10000);
		if (rc)
			goto abort;
		if (strcmp(cmd, "finish")) {
			rc = -EPROTO;
			goto abort;
		}

		if (code == GFQ_CODE_OK && rem == 0) {
			if (!fid) {
				rc = -EIO;
				goto abort;
			}
			rc = gfq_save(g, gid, fid);
			if (rc)
				goto abort;
			(void)gfq_simple(g, GF_CMD_POST_ENROLL, GFQ_LEN_POST_ENROLL);
			(void)gfq_cancel(g);
			rc = emit_line(g, "UFW1 cleaned");
			if (rc)
				return rc;
			if (fprintf(g->records, "UFF1 result 0 %u\n", fid) < 0 || fflush(g->records))
				return -EPIPE;
			return 0;
		}
		/* The next sample wants the finger lifted; a sensor that does not
		 * say so takes it at the next touch anyway. */
		if (!finger_up) {
			rc = gfq_wait_finger_up(g, 5000);
			if (rc && rc != -ETIMEDOUT)
				goto abort;
		}
		rc = emit_line(g, "UFW1 idle");
		if (rc)
			goto abort;
	}
	rc = -ECANCELED;
abort:
	if (!g->broken) {
		(void)gfq_cancel(g);
		(void)gfq_simple(g, GF_CMD_POST_ENROLL, GFQ_LEN_POST_ENROLL);
	}
	return rc;
}

static int gfq_arm_authenticate(struct gfq_ctx *g)
{
	uint8_t abuf[GFQ_LEN_AUTHENTICATE];
	gfq_build_authenticate(abuf, GFQ_GROUP, 0);
	int st = gfq_cmd(g, GF_CMD_AUTHENTICATE, abuf, sizeof(abuf));
	if (st != 0) {
		fprintf(stderr, "gf3626-qtee-worker: authenticate start failed: %d\n", st);
		return st < 0 ? st : -EIO;
	}
	return 0;
}

static int do_verify(struct gfq_ctx *g)
{
	int rc = gfq_ensure_init(g);
	if (rc)
		return rc;
	gfq_drain_irq(g);
	rc = gfq_arm_authenticate(g);
	if (rc)
		return rc;
	rc = emit_line(g, "UFW1 standby");
	if (rc)
		goto abort;

	struct gfq_irq irq = { 0 };
	bool finger_up = false, got = false;
	while (!worker_stopping) {
		rc = gfq_wait_irq(g, true, -1);
		if (rc < 0)
			goto abort;
		if (rc == 2)
			continue;
		rc = gfq_process_irq(g, &irq);
		if (rc < 0)
			goto abort;
		if (irq.type & GF_IRQ_FINGER_UP_MASK)
			finger_up = true;
		if (gfq_irq_final(&irq, true)) {
			got = true;
			break;
		}
		if (irq.type & GF_IRQ_FINGER_DOWN_MASK)
			break;
		if (irq.type & (GFQ_IRQ_RESET_FIRST_MASK | GFQ_IRQ_FARGO_ERR_MASK)) {
			rc = gfq_arm_authenticate(g);
			if (rc)
				goto abort;
		}
	}
	if (worker_stopping) {
		rc = -ECANCELED;
		goto abort;
	}
	rc = emit_line(g, "UFW1 down");
	if (rc)
		goto abort;

	char cmd[64];
	for (;;) {
		rc = read_control_line(g, cmd, sizeof(cmd), 15000);
		if (rc)
			goto abort;
		if (!strcmp(cmd, "suspend")) {
			rc = emit_line(g, "UFW1 suspend-busy");
			if (rc)
				goto abort;
			continue;
		}
		if (strcmp(cmd, "capture")) {
			rc = -EPROTO;
			goto abort;
		}
		break;
	}

	/* Only the touch so far: the image follows. */
	while (!got && !worker_stopping) {
		rc = gfq_wait_irq(g, false, 5000);
		if (rc == -ETIMEDOUT) {
			irq.status = GF_ERROR_TOO_FAST;
			got = true;
			break;
		}
		if (rc < 0)
			goto abort;
		rc = gfq_process_irq(g, &irq);
		if (rc < 0)
			goto abort;
		if (irq.type & GF_IRQ_FINGER_UP_MASK)
			finger_up = true;
		got = gfq_irq_final(&irq, true);
	}
	rc = emit_line(g, "UFW1 captured");
	if (rc)
		goto abort;

	uint32_t code = gfq_verify_code(irq.status, irq.fid);
	uint32_t fid = code == GFQ_CODE_OK ? irq.fid : 0;
	if (code == GFQ_CODE_OK && irq.save)
		(void)gfq_save(g, irq.gid, fid);
	if (code != GFQ_CODE_OK)
		fprintf(stderr, "gf3626-qtee-worker: verify status=%u\n", irq.status);
	if (fprintf(g->records, "UFW1 sample %u 0 %u 0\n", code, fid) < 0 || fflush(g->records)) {
		rc = -EPIPE;
		goto abort;
	}
	rc = read_control_line(g, cmd, sizeof(cmd), 10000);
	if (rc)
		goto abort;
	if (strcmp(cmd, "finish")) {
		rc = -EPROTO;
		goto abort;
	}
	/* A rejected finger is not compared again before it lifts. */
	if (code != GFQ_CODE_OK && !finger_up && !worker_stopping)
		(void)gfq_wait_finger_up(g, 2500);
	(void)gfq_cancel(g);
	rc = emit_line(g, "UFW1 cleaned");
	if (rc)
		return rc;
	if (fprintf(g->records, "UFF1 result %u %u\n", code, fid) < 0 || fflush(g->records))
		return -EPIPE;
	return 0;
abort:
	if (!g->broken)
		(void)gfq_cancel(g);
	return rc;
}

static int gfq_operate(struct gfq_ctx *g, const char *op, uint32_t id)
{
	int rc = 0;

	if (g->fp_fd < 0) {
		g->fp_fd = open(GFQ_FP_DEVICE, O_RDWR | O_CLOEXEC | O_NONBLOCK);
		if (g->fp_fd < 0)
			return -errno;
	}
	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		rc = gfq_ensure_init(g);
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "list")) {
		rc = gfq_ensure_init(g);
		uint8_t enu[GFQ_LEN_ENUMERATE] = { 0 };
		if (!rc) {
			int st = gfq_cmd(g, GF_CMD_ENUMERATE, enu, sizeof(enu));
			if (st != 0)
				rc = st < 0 ? st : -EIO;
		}
		if (!rc) {
			uint32_t fids[GFQ_MAX_TEMPLATES] = { 0 };
			uint32_t cnt = gfq_parse_enumerate(enu, fids);
			for (uint32_t i = 0; !rc && i < cnt; i++)
				if (fprintf(g->records, "UFF1 item %u\n", fids[i]) < 0)
					rc = -EPIPE;
		}
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		if (!id)
			return -EINVAL;
		rc = gfq_ensure_init(g);
		if (!rc) {
			uint8_t rbuf[GFQ_LEN_REMOVE];
			gfq_build_finger(rbuf, sizeof(rbuf), GFQ_GROUP, id);
			int st = gfq_cmd(g, GF_CMD_REMOVE, rbuf, sizeof(rbuf));
			if (st != 0) {
				fprintf(stderr, "gf3626-qtee-worker: remove(%u) failed: %d\n", id, st);
				rc = st < 0 ? st : -EIO;
			}
		}
		if (!rc)
			rc = emit_line(g, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		rc = do_enroll(g);
	} else if (!strcmp(op, "verify")) {
		rc = do_verify(g);
	} else {
		fprintf(stderr, "gf3626-qtee-worker: unknown operation '%s'\n", op);
		rc = -EINVAL;
	}
	if (rc && rc != -ECANCELED)
		fprintf(stderr, "gf3626-qtee-worker: %s failed: %d\n", op, rc);
	if (!g->resident)
		gfq_power_off(g);
	return rc;
}

/* --- The resident session ------------------------------------------------- */

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(GFQ_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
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
	if (!s || s[0] < '1' || s[0] > '9')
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
	static const char *const ops[] = { "probe", "open", "list", "delete", "enroll", "verify" };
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
	bool known = false;
	for (size_t i = 0; i < sizeof(ops) / sizeof(*ops); i++)
		known |= !strcmp(op_out, ops[i]);
	if (!known)
		return -EPROTO;
	if (!strcmp(op_out, "delete") != !!sp)
		return -EPROTO;
	if (sp && parse_template_id(sp + 1, id_out))
		return -EPROTO;
	return 0;
}

static void gfq_teardown(struct gfq_ctx *g)
{
	gfq_power_off(g);
	if (g->fp_fd >= 0) {
		close(g->fp_fd);
		g->fp_fd = -1;
	}
	gfq_close_session(g);
}

static int gfq_bring_up(struct gfq_ctx *g, const char *firmware_path)
{
	if (gfq_open_session(g, firmware_path) < 0)
		return -EIO;
	g->fp_fd = open(GFQ_FP_DEVICE, O_RDWR | O_CLOEXEC | O_NONBLOCK);
	if (g->fp_fd < 0) {
		fprintf(stderr, "gf3626-qtee-worker: open %s: %s\n", GFQ_FP_DEVICE, strerror(errno));
		gfq_close_session(g);
		return -ENODEV;
	}
	if (gfq_ensure_init(g)) {
		gfq_teardown(g);
		return -EIO;
	}
	return 0;
}

static int resident_serve(const char *firmware_path, uint8_t *irq_buf)
{
	if (!runtime_private()) {
		fprintf(stderr, "gf3626-qtee-worker: %s is missing or not root-only\n", GFQ_RUNTIME);
		return 1;
	}
	int64_t t0 = monotonic_ms();
	struct gfq_ctx g = { .fp_fd = -1, .ctrl_fd = -1, .resident = true, .irq_buf = irq_buf };
	if (gfq_bring_up(&g, firmware_path)) {
		fprintf(stderr, "gf3626-qtee-worker: resident session init failed\n");
		return 1;
	}

	int ret = 1;
	bool bound = false;
	struct stat owned;
	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (listener < 0)
		goto done;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GFQ_SOCKET, sizeof(GFQ_SOCKET));
	unlink(GFQ_SOCKET);
	mode_t mask = umask(077);
	int bad = bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || lstat(GFQ_SOCKET, &owned);
	umask(mask);
	if (bad)
		goto done;
	bound = true;
	if (chmod(GFQ_SOCKET, 0600) || listen(listener, 4))
		goto done;

	fprintf(stderr, "GF3626 QTEE resident session ready after %lld ms\n",
		(long long)(monotonic_ms() - t0));
	resident_notify("READY=1\nSTATUS=Holding the GF3626 QTEE session; sensor idle between requests");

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
		g.ctrl_fd = client;
		char line[80], op[16];
		uint32_t id = 0;
		FILE *records = NULL;
		int dup_fd = -1;
		if (read_control_line(&g, line, sizeof(line), 2000) ||
		    resident_parse_request(line, op, &id) || (dup_fd = dup(client)) < 0 ||
		    !(records = fdopen(dup_fd, "w"))) {
			if (dup_fd >= 0 && !records)
				close(dup_fd);
			close(client);
			g.ctrl_fd = -1;
			continue;
		}
		g.records = records;
		(void)gfq_operate(&g, op, id);
		fclose(records);
		g.records = NULL;
		close(client);
		g.ctrl_fd = -1;
		if (g.broken && !worker_stopping) {
			fprintf(stderr, "gf3626-qtee-worker: QTEE session broken, reopening\n");
			gfq_teardown(&g);
			if (gfq_bring_up(&g, firmware_path)) {
				fprintf(stderr, "gf3626-qtee-worker: reopen failed, exiting\n");
				goto done;
			}
		}
	}
	ret = 0;
done:
	if (listener >= 0)
		close(listener);
	if (bound) {
		struct stat cur;
		if (!lstat(GFQ_SOCKET, &cur) && cur.st_dev == owned.st_dev &&
		    cur.st_ino == owned.st_ino)
			unlink(GFQ_SOCKET);
	}
	gfq_teardown(&g);
	return ret;
}

/* The resident session answers when its socket is there and its process is
 * this same program. */
static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(GFQ_SOCKET, &node) || !S_ISSOCK(node.st_mode) ||
	    node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	memcpy(addr.sun_path, GFQ_SOCKET, sizeof(GFQ_SOCKET));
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
			if (fwrite(buf, 1, (size_t)cnt, records) != (size_t)cnt || fflush(records))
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
			} else if (resident_write(fd, buf, (size_t)cnt)) {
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
	/* The helper passes --project= to every worker; this app needs none. */
	while (argc > 1 && !strncmp(argv[1], "--project=", 10)) {
		argv[1] = argv[0];
		argv++;
		argc--;
	}
	if (argc < 3 || argc > 4) {
		fprintf(stderr,
			"usage: gf3626-qtee-worker <probe|open|list|delete|enroll|verify|serve> <firmware> [id]\n");
		return 2;
	}
	const char *op = argv[1];
	const char *firmware = argv[2];
	if (geteuid() != 0 || prctl(PR_SET_DUMPABLE, 0))
		return 2;

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigemptyset(&sa.sa_mask);
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	uint8_t *irq_buf = calloc(1, GFQ_LEN_IRQ);
	if (!irq_buf)
		return 2;
	if (!strcmp(op, "serve")) {
		int status = argc == 3 ? resident_serve(firmware, irq_buf) : 2;
		free(irq_buf);
		return status;
	}

	int rec_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (rec_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) {
		free(irq_buf);
		return 2;
	}
	FILE *records = fdopen(rec_fd, "w");
	if (!records) {
		close(rec_fd);
		free(irq_buf);
		return 2;
	}

	uint32_t id = 0;
	int rc = 0;
	if (!strcmp(op, "delete") && (argc != 4 || parse_template_id(argv[3], &id)))
		rc = -EINVAL;
	else if (strcmp(op, "delete") && argc != 3)
		rc = -EINVAL;

	int resident = rc ? -1 : resident_connect();
	if (resident >= 0) {
		int status = resident_client(resident, op, argc == 4 ? argv[3] : NULL, records);
		if (fclose(records))
			status = 1;
		free(irq_buf);
		return status ? 1 : 0;
	}

	struct gfq_ctx g = {
		.fp_fd = -1, .ctrl_fd = STDIN_FILENO, .records = records, .irq_buf = irq_buf,
	};
	if (!rc)
		rc = gfq_open_session(&g, firmware);
	if (!rc)
		rc = gfq_operate(&g, op, id);
	gfq_teardown(&g);
	if (fclose(records))
		rc = -EPIPE;
	free(irq_buf);
	return rc ? 1 : 0;
}
