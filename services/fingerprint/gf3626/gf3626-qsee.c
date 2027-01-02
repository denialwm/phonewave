/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Legacy Qualcomm QSEECOM TEE backend for the shared Goodix GF3626 (Milan)
 * fingerprint worker (Realme 6 Pro / rmx2061, SM7125).
 *
 * Loads the phone's signed ELF32 goodixfp trustlet (.mdt + .b00..b07) over
 * /dev/qseecom_app, runs the one-time cold boot sequence per resident process
 * (keymaster64 0x205 -> entry-2 cmd 109, DETECT x4, INIT, 1104, INIT_FINISHED,
 * SCREEN_ON, two idle IRQ polls, single SET_ACTIVE_GROUP), and serves the QSEE
 * file listener (0x0a) confined to /var/lib/phonewave-fingerprint/gf3626-qsee/.
 *
 * GPFS listener 0x7000 is owned globally by qseecom-secure-storage, which
 * includes gf3626-qsee-gpfs.h. Template dumps (1079), debug dumps (1080) and
 * screen-off (1018) are deliberately omitted; keys, HATs and serials are
 * never logged. */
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
#include <sys/stat.h>
#include <sys/utsname.h>
#include <time.h>
#include <unistd.h>
#include "gf3626-qsee-files.h"
#include "gf3626-qsee-proto.h"
#include "gf3626-tee.h"

#define GF_FP_DEVICE			"/dev/tee_fp"
#define GF_QSEECOM_DEVICE		"/dev/qseecom_app"
#define GF_FIRMWARE_PRIMARY		"/run/stock-firmware/odm/vendor/firmware/goodixfp.mdt"
#define GF_FIRMWARE_TAIL		"/run/phonewave-fingerprint/tail/firmware/goodixfp/goodixfp.mdt"
#define GF_FIRMWARE_SUBPATH		"goodixfp/goodixfp.mdt"
#define GF_MAX_APP			(8 * 1024 * 1024)
#define GF_KEYMASTER_APP		"keymaster64"
#define GF_FILE_LISTENER		0x0au
#define KM_GET_AUTH_KEY			0x205u
#define KM_AUTH_TYPE_FP			2u

#define GF_STATE_DIR			"/var/lib/phonewave-fingerprint"
#define GF_DB_DIR			GF_STATE_DIR "/gf3626-qsee"

#define GF_VERIFY_MAX_RETRY_FRAMES	8u
#define GF_VERIFY_MAX_PREPROCESS_RETRIES 3u
#define GF_VERIFY_MAX_PREPROCESS_SESSION 6u
#define GF_VERIFY_ACTIVE_POLL_MS	60
#define GF_VERIFY_BURST_TAIL_MS		550
#define GF_VERIFY_UP_TAIL_MS		150
#define GF_COLD_BOOT_RELEASE_MS		1500
#define GF_ENROLL_TOTAL_EST		20u

struct gf_res {
	uint32_t status;
	uint32_t result;
	uint32_t data_len;
	bool refused;
};

struct gf_verify_diag {
	int64_t ms;
	uint32_t status;
	uint32_t result;
	uint32_t irq;
	uint32_t op;
	uint32_t mode;
	uint32_t step;
	uint32_t fid;
	uint32_t retry_frames;
	uint32_t preprocess_retries;
	uint32_t n_fids;
	int fid_known;
	int touch_down;
};

struct gf3626_tee {
	int qfd;		/* owns the loaded app: closing unloads it */
	uint32_t app;
	uint32_t seq;
	uint64_t op_id;
	uint8_t *req;		/* GF_MILAN_HDR */
	uint8_t *rsp;		/* GF_MILAN_HDR */
	uint8_t *cap_buf;	/* persistent GF_CAP_LEN body */
	bool cap_initialized;
	uint8_t hmac_cache[GF_QSEE_LEN_HMAC_RELAY];
	size_t hmac_cache_len;
	int fp_fd;
	int lfd;		/* file listener 0x0a */
	pthread_t listener;
	bool listening;
	struct gf3626_qsee_files files;
	struct gf_fid_list fids;
	bool powered;
	bool booted;		/* true after one-time cold boot completes */
	bool broken;
	bool need_finger_up;

	/* Per-verify retry and diagnostic state */
	uint32_t retry_frames;
	uint32_t preprocess_retries;
	uint32_t preprocess_session_retries;
	const char *exit_reason;
	struct gf_verify_diag diag;

	/* Per-enroll state */
	uint32_t enroll_accepted;
	bool enroll_latched;
	uint32_t enroll_last_step;
	bool enroll_saw_touch;
	bool enroll_press_accepted;
	int64_t enroll_touch_deadline;
};

static int64_t qsee_monotonic_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0)
		return 0;
	return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static uint64_t qsee_realtime_ms(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_REALTIME, &ts) < 0)
		return 0;
	return (uint64_t)ts.tv_sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
}

static bool qsee_verify_debug_enabled(void)
{
	static int cached = -1;
	if (cached < 0) {
		const char *v = getenv("GF3626_DEBUG_VERIFY");
		cached = v && *v && strcmp(v, "0") != 0;
	}
	return cached != 0;
}

static void qsee_verify_diag(const char *event, const struct gf_verify_diag *d)
{
	fprintf(stderr,
		"gf3626-qsee-worker: verify %s ms=%lld status=%u result=%u irq=0x%x op=%u mode=%u step=%u fid=%u fid_known=%d retry_frames=%u preprocess_retries=%u touch_down=%d n_fids=%u\n",
		event, (long long)d->ms, d->status, d->result, d->irq,
		d->op, d->mode, d->step, d->fid, d->fid_known,
		d->retry_frames, d->preprocess_retries, d->touch_down,
		d->n_fids);
}

static int qsee_send(struct gf3626_tee *f, uint32_t entry, uint32_t cmd_id,
		     uint8_t *data, uint32_t data_len, struct gf_res *res)
{
	if (!data || data_len > QCOM_QSEECOM_MAX_SEND_BUF)
		return -EINVAL;
	if (!gf_milan_pack_hdr(f->req, entry, cmd_id, ++f->seq,
			       qsee_realtime_ms(), data_len))
		return -EINVAL;
	memset(f->rsp, 0, GF_MILAN_HDR);

	struct qcom_qseecom_send_data sd = {
		.send = {
			.app_id = f->app,
			.req_len = GF_MILAN_HDR,
			.rsp_len = GF_MILAN_HDR,
			.req_ptr = (uintptr_t)f->req,
			.rsp_ptr = (uintptr_t)f->rsp,
		},
		.data_ptr = (uintptr_t)data,
		.data_len = data_len,
		.data_offset = 0,
	};
	int rc = 0;
	if (ioctl(f->qfd, QCOM_QSEECOM_IOC_SEND_DATA, &sd) < 0) {
		rc = -errno;
		fprintf(stderr, "gf3626-qsee-worker: cmd %u not sent: %s\n",
			cmd_id, strerror(-rc));
		f->broken = true;
	} else if (res) {
		res->refused = gf_get32(f->rsp + 0x04) == GF_ERROR_TA_REFUSED;
		if (entry == GF_ENTRY_USER_CMD) {
			res->status = res->refused ? GF_ERROR_TA_DEAD :
				      gf_get32(f->rsp + 0x00);
			res->result = res->status;
			res->data_len = 0;
		} else {
			res->status = res->refused ? GF_ERROR_TA_DEAD :
				      gf_get32(f->rsp + 0x1c);
			res->result = data_len >= 0x10u ? gf_get32(data + 0x0c) : 0;
			res->data_len = data_len >= 0x14u ? gf_get32(data + 0x10) : 0;
		}
		if (res->refused || res->status == GF_ERROR_TA_DEAD)
			f->broken = true;
	}
	explicit_bzero(f->req, GF_MILAN_HDR);
	explicit_bzero(f->rsp, GF_MILAN_HDR);
	return rc;
}

static int qsee_step(const char *what, int rc, const struct gf_res *res)
{
	if (rc) {
		fprintf(stderr, "gf3626-qsee-worker: %s transport failed: %d\n",
			what, rc);
		return -EIO;
	}
	if (res && res->status != GF_SUCCESS) {
		fprintf(stderr, "gf3626-qsee-worker: %s failed: status=%u result=%u\n",
			what, res->status, res->result);
		return -EIO;
	}
	return 0;
}

/* QSEE file listener 0x0a loop; requests arrive while a TA command runs. */
static void *listener_run(void *arg)
{
	struct gf3626_tee *f = arg;
	uint8_t *buf = calloc(1, GF_FS_BUF);

	while (buf) {
		struct qcom_qseecom_listener_buf io = {
			.buf_ptr = (uintptr_t)buf,
			.buf_size = GF_FS_BUF,
		};
		if (ioctl(f->lfd, QCOM_QSEECOM_IOC_LISTENER_WAIT, &io) < 0) {
			if (errno == EINTR && f->listening)
				continue;
			break;
		}
		gf3626_qsee_files_serve(&f->files, buf);
		io.status = 0;
		if (ioctl(f->lfd, QCOM_QSEECOM_IOC_LISTENER_REPLY, &io) < 0)
			break;
		explicit_bzero(buf, GF_FS_BUF);
	}
	if (buf)
		explicit_bzero(buf, GF_FS_BUF);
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

static int qsee_listen(struct gf3626_tee *f)
{
	int parent = private_folder(GF_STATE_DIR);
	if (parent < 0)
		return parent;
	close(parent);
	f->files.path = GF_FS_VIRTUAL_DIR;
	f->files.dir = private_folder(GF_DB_DIR);
	if (f->files.dir < 0)
		return f->files.dir;
	gf_fids_load(f->files.dir, &f->fids);

	struct qcom_qseecom_listener_reg reg = {
		.listener_id = GF_FILE_LISTENER,
		.buf_size = GF_FS_BUF,
	};
	f->lfd = open(GF_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->lfd < 0 ||
	    ioctl(f->lfd, QCOM_QSEECOM_IOC_REGISTER_LISTENER, &reg) < 0)
		return -errno;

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

static int qsee_load_from(struct gf3626_tee *f, const char *mdt)
{
	size_t stem = strlen(mdt);
	char path[PATH_MAX];
	uint8_t *img;
	struct qcom_qseecom_load l = { 0 };
	unsigned segments = 0;
	int rc = 0;

	if (stem < 5 || stem >= sizeof(path) || strcmp(mdt + stem - 4, ".mdt"))
		return -EINVAL;
	img = malloc(GF_MAX_APP);
	if (!img)
		return -ENOMEM;
	for (unsigned i = 0; !rc && i <= segments; i++) {
		if (i)
			snprintf(path, sizeof(path), "%.*s.b%02u",
				 (int)stem - 4, mdt, i - 1);
		else
			snprintf(path, sizeof(path), "%s", mdt);
		int fd = open(path, O_RDONLY | O_CLOEXEC);
		if (fd < 0) {
			rc = -errno;
			if (i != 0 || rc != -ENOENT)
				fprintf(stderr,
					"gf3626-qsee-worker: open %s: %s\n",
					path, strerror(-rc));
			break;
		}
		for (;;) {
			size_t room = GF_MAX_APP - l.img_len;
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
			if (!gf_milan_elf32_phnum(img, l.img_len, &segments))
				rc = -ENOEXEC;
			l.mdt_len = l.img_len;
		}
	}
	if (!rc) {
		l.img_ptr = (uintptr_t)img;
		if (ioctl(f->qfd, QCOM_QSEECOM_IOC_LOAD, &l) < 0) {
			rc = -errno;
			fprintf(stderr,
				"gf3626-qsee-worker: TrustZone refused goodixfp: %s\n",
				strerror(-rc));
		} else {
			f->app = l.app_id;
		}
	}
	free(img);
	return rc;
}

static int qsee_load(struct gf3626_tee *f, const char *firmware)
{
	if (firmware && *firmware && strcmp(firmware, "-"))
		return qsee_load_from(f, firmware);

	int rc = qsee_load_from(f, GF_FIRMWARE_PRIMARY);
	/* fprintd sets ProtectKernelModules=true and binds the tail here. */
	if (rc == -ENOENT)
		rc = qsee_load_from(f, GF_FIRMWARE_TAIL);
	if (rc == -ENOENT) {
		struct utsname u;
		char fallback[PATH_MAX];
		if (!uname(&u) &&
		    snprintf(fallback, sizeof(fallback),
			     "/usr/lib/modules/%s/firmware/%s",
			     u.release, GF_FIRMWARE_SUBPATH) < (int)sizeof(fallback))
			rc = qsee_load_from(f, fallback);
	}
	if (rc == -ENOENT)
		fprintf(stderr, "gf3626-qsee-worker: goodixfp.mdt not found\n");
	return rc;
}

static int qsee_reset(struct gf3626_tee *f)
{
	return ioctl(f->fp_fd, TEE_FP_IOC_RESET) < 0 ? -errno : 0;
}

static void qsee_power_off(struct gf3626_tee *f)
{
	if (!f->powered || f->fp_fd < 0)
		return;
	(void)ioctl(f->fp_fd, TEE_FP_IOC_DISABLE_POWER);
	f->powered = false;
}

static int qsee_power_on(struct gf3626_tee *f)
{
	if (f->powered)
		return 0;
	if (ioctl(f->fp_fd, TEE_FP_IOC_ENABLE_POWER) < 0)
		return -errno;
	f->powered = true;
	int rc = qsee_reset(f);
	if (rc)
		qsee_power_off(f);
	return rc;
}

static void qsee_drain_irq(struct gf3626_tee *f)
{
	struct pollfd p = { .fd = f->fp_fd, .events = POLLIN };
	uint32_t seq;
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		if (read(f->fp_fd, &seq, sizeof(seq)) <= 0)
			break;
	}
}

static int qsee_irq_level(struct gf3626_tee *f)
{
	struct tee_fp_state st = { 0 };
	if (ioctl(f->fp_fd, TEE_FP_IOC_GET_STATE, &st) < 0)
		return -errno;
	return st.irq_level ? 1 : 0;
}

static int qsee_fp_fd(struct gf3626_tee *f)
{
	return f->fp_fd;
}

static bool qsee_is_broken(const struct gf3626_tee *f)
{
	return f->broken;
}

/* Fetch keymaster64's wrapped auth-token key once per resident process and
 * relay it via entry-2 cmd 109. Never logs key material. */
static int qsee_relay_hmac_key(struct gf3626_tee *f)
{
	uint8_t frame[GF_QSEE_LEN_HMAC_STAGE];
	struct gf_res res = { 0 };

	if (!f->hmac_cache_len) {
		struct qcom_qseecom_lookup lk = { .name = GF_KEYMASTER_APP };
		uint32_t ask[16] = { KM_GET_AUTH_KEY, KM_AUTH_TYPE_FP };
		uint8_t reply[256] = { 0 };

		if (ioctl(f->qfd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0 || !lk.app_id)
			return qsee_step("finding keymaster64", -ENOENT, NULL);

		struct qcom_qseecom_send s = {
			.app_id = lk.app_id,
			.req_len = sizeof(ask),
			.rsp_len = sizeof(reply),
			.req_ptr = (uintptr_t)ask,
			.rsp_ptr = (uintptr_t)reply,
		};
		if (ioctl(f->qfd, QCOM_QSEECOM_IOC_SEND, &s) < 0)
			return qsee_step("keymaster 0x205", -errno, NULL);

		uint32_t status = gf_get32(reply + 0);
		uint32_t off = gf_get32(reply + 4);
		uint32_t len = gf_get32(reply + 8);
		bool valid = !status && off >= 12u && off <= sizeof(reply) &&
			     len > 0 && len <= sizeof(reply) - off &&
			     len <= GF_QSEE_LEN_HMAC_RELAY - 0x0cu;
		if (valid) {
			memcpy(f->hmac_cache, reply + off, len);
			f->hmac_cache_len = len;
		}
		explicit_bzero(reply, sizeof(reply));
		if (!valid)
			return qsee_step("keymaster 0x205 reply", -EPROTO, NULL);
	}

	memset(frame, 0, sizeof(frame));
	if (!gf_milan_build_hmac_relay(frame, f->hmac_cache, f->hmac_cache_len))
		return -EINVAL;
	int rc = qsee_send(f, GF_ENTRY_USER_CMD, GF_HMAC_KEY_RELAY,
			   frame, GF_QSEE_LEN_HMAC_RELAY, &res);
	explicit_bzero(frame, sizeof(frame));
	int step_rc = qsee_step("hmac_key relay", rc, &res);
	if (!step_rc)
		fprintf(stderr,
			"gf3626-qsee-worker: hmac_key relay ok (encap_len=%zu status=%u)\n",
			f->hmac_cache_len, res.status);
	return step_rc;
}

static int qsee_op_irq_capture(struct gf3626_tee *f, struct gf_res *res)
{
	if (!f->cap_initialized) {
		memset(f->cap_buf, 0, GF_CAP_LEN);
		f->cap_initialized = true;
	}
	gf_milan_stage_cap_cfg(f->cap_buf);
	int rc = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_IRQ,
			   f->cap_buf, GF_CAP_LEN, res);
	if (rc)
		return rc;
	uint32_t step = gf_get32(f->cap_buf + GF_CTX_STEP);
	if (step < 2u || step > 6u)
		gf_put32(f->cap_buf + GF_CTX_STEP, 1u);
	return 0;
}

static void qsee_cap_clear_event(struct gf3626_tee *f)
{
	if (!f->cap_buf)
		return;
	gf_put32(f->cap_buf + GF_CTX_IRQ_TYPE, 0u);
	gf_put32(f->cap_buf + GF_CTX_OP, 0u);
	gf_put32(f->cap_buf + GF_CTX_MODE, 0u);
	gf_put32(f->cap_buf + GF_EV_FID_OFF, 0u);
}

static int qsee_op_screen_on(struct gf3626_tee *f)
{
	uint8_t b[GF_QSEE_LEN_SCREEN_ON] = { 0 };
	struct gf_res res = { 0 };
	int rc = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_SCREEN_ON,
			   b, sizeof(b), &res);
	if (rc)
		return rc;
	if (res.status != GF_SUCCESS)
		fprintf(stderr, "gf3626-qsee-worker: screen_on status=%u result=%u\n",
			res.status, res.result);
	return 0;
}

static int qsee_op_authenticate(struct gf3626_tee *f, uint32_t gid)
{
	uint8_t b[GF_LEN_AUTHENTICATE];
	struct gf_res res = { 0 };

	if (!f->op_id)
		f->op_id = (uint64_t)qsee_monotonic_ms();
	f->op_id++;
	if (!f->op_id)
		f->op_id = 1;
	gf_build_authenticate(b, gid, f->op_id);
	int rc = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_AUTHENTICATE,
			   b, sizeof(b), &res);
	return qsee_step("authenticate", rc, &res);
}

static int qsee_cancel(struct gf3626_tee *f)
{
	uint8_t b[GF_LEN_CANCEL] = { 0 };
	struct gf_res res = { 0 };
	return qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_CANCEL, b, sizeof(b), &res);
}

static int qsee_op_enumerate(struct gf3626_tee *f,
			     uint32_t out[GF_MAX_TEMPLATES],
			     uint32_t *count, bool *array_present)
{
	uint8_t b[GF_LEN_ENUMERATE] = { 0 };
	struct gf_res res = { 0 };
	int rc = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_ENUMERATE,
			   b, sizeof(b), &res);
	if (qsee_step("enumerate", rc, &res))
		return -EIO;
	*count = 0;
	if (array_present)
		*array_present = false;
	if (res.data_len < 0x94u)
		return 0;
	if (array_present)
		*array_present = true;
	/* Layout B (count@+0x60, fids@+0x64+4i), fallback layout A (+0x90). */
	for (uint32_t i = 0; i < GF_MAX_TEMPLATES && 0x64u + 4u * i + 4u <= res.data_len; i++) {
		uint32_t fid = gf_get32(b + 0x64u + 4u * i);
		if (fid && *count < GF_QSEE_MAX_FINGERS)
			out[(*count)++] = fid;
	}
	if (!*count) {
		for (uint32_t i = 0; i < GF_MAX_TEMPLATES && 0x90u + 4u * i + 4u <= res.data_len; i++) {
			uint32_t fid = gf_get32(b + 0x90u + 4u * i);
			if (fid && *count < GF_QSEE_MAX_FINGERS)
				out[(*count)++] = fid;
		}
	}
	return 0;
}

/* One-time cold boot sequence per resident process: no duplicate 109, no
 * duplicate 1014, no warm 1001. */
static int qsee_ensure_init(struct gf3626_tee *f)
{
	struct gf_res res = { 0 };
	int rc;

	if (f->booted)
		return 0;

	rc = qsee_power_on(f);
	if (rc)
		return rc;

	/* 1. keymaster64 0x205 -> entry-2 cmd 109 */
	rc = qsee_relay_hmac_key(f);
	if (rc)
		return rc;

	/* 2. DETECT (4x retry with countdown @ +0x200, reset + 5 ms) */
	bool detected = false;
	for (uint32_t attempt = 4u; attempt >= 1u; attempt--) {
		uint8_t b[GF_QSEE_LEN_DETECT] = { 0 };
		gf_put32(b + 0x200, attempt);
		rc = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_DETECT_SENSOR,
			       b, sizeof(b), &res);
		if (!rc && res.status == GF_SUCCESS) {
			detected = true;
			break;
		}
		fprintf(stderr,
			"gf3626-qsee-worker: detect attempt %u/4 failed (rc=%d status=%u)\n",
			attempt, rc, res.status);
		if (attempt > 1u) {
			(void)qsee_reset(f);
			usleep(5000);
		}
	}
	if (!detected)
		return -EIO;

	/* 3. INIT -> 1104 -> INIT_FINISHED -> SCREEN_ON */
	{
		uint8_t b[GF_LEN_INIT] = { 0 };
		rc = qsee_step("init",
			       qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_INIT,
					 b, sizeof(b), &res), &res);
		if (rc)
			return rc;
	}
	{
		uint8_t b[GF_QSEE_LEN_1104] = { 0 };
		rc = qsee_step("cmd_1104",
			       qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_1104,
					 b, sizeof(b), &res), &res);
		if (rc)
			return rc;
	}
	{
		uint8_t b[GF_LEN_INIT_FINISHED] = { 0 };
		rc = qsee_step("init_finished",
			       qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_INIT_FINISHED,
					 b, sizeof(b), &res), &res);
		if (rc)
			return rc;
	}
	(void)qsee_op_screen_on(f);

	/* 4. Guard against a finger resting on the power button at cold boot. */
	if (qsee_irq_level(f) > 0) {
		int64_t deadline = qsee_monotonic_ms() + GF_COLD_BOOT_RELEASE_MS;
		while (qsee_irq_level(f) > 0) {
			int64_t now = qsee_monotonic_ms();
			if (now >= deadline) {
				fprintf(stderr,
					"gf3626-qsee-worker: cold boot finger still pressed after %d ms\n",
					GF_COLD_BOOT_RELEASE_MS);
				break;
			}
			int64_t rem = deadline - now;
			struct pollfd p = { .fd = f->fp_fd, .events = POLLIN };
			int wait = rem > 25 ? 25 : (int)rem;
			int r = poll(&p, 1, wait);
			if (r > 0 && (p.revents & POLLIN))
				qsee_drain_irq(f);
			else if (r > 0 && (p.revents & (POLLERR | POLLNVAL)))
				break;
		}
	}

	/* 5. Two idle IRQ polls with the persistent capture buffer */
	for (int i = 0; i < 2; i++) {
		rc = qsee_op_irq_capture(f, &res);
		if (qsee_step("boot irq poll", rc, &res))
			return -EIO;
	}

	/* 6. Single SET_ACTIVE_GROUP */
	{
		uint8_t b[GF_LEN_SET_ACTIVE_GROUP] = { 0 };
		rc = qsee_step("set_active_group",
			       qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_SET_ACTIVE_GROUP,
					 b, sizeof(b), &res), &res);
		if (rc)
			return rc;
	}

	f->booted = true;
	return 0;
}

static bool qsee_verify_need_release(const struct gf3626_tee *f)
{
	if (f->need_finger_up)
		return true;
	struct tee_fp_state st = { 0 };
	return ioctl(f->fp_fd, TEE_FP_IOC_GET_STATE, &st) == 0 && st.irq_level != 0;
}

static void qsee_verify_mark_release(struct gf3626_tee *f, bool needed)
{
	f->need_finger_up = needed;
}

static int qsee_verify_begin(struct gf3626_tee *f)
{
	struct gf_res res = { 0 };
	f->retry_frames = 0;
	f->preprocess_retries = 0;
	f->preprocess_session_retries = 0;
	f->exit_reason = NULL;
	memset(&f->diag, 0, sizeof(f->diag));

	int rc = qsee_op_screen_on(f);
	if (rc)
		return rc;
	qsee_drain_irq(f);
	qsee_cap_clear_event(f);
	/* Baseline IRQ poll before arming AUTHENTICATE. */
	rc = qsee_op_irq_capture(f, &res);
	if (rc)
		return rc;
	if (res.status != GF_SUCCESS)
		fprintf(stderr,
			"gf3626-qsee-worker: verify baseline irq poll status=%u result=%u\n",
			res.status, res.result);
	rc = qsee_op_authenticate(f, 0u);
	if (rc)
		return rc;
	qsee_drain_irq(f);
	qsee_cap_clear_event(f);
	return 0;
}

static bool qsee_verify_retry_cap(struct gf3626_tee *f)
{
	f->retry_frames++;
	if (f->retry_frames < GF_VERIFY_MAX_RETRY_FRAMES)
		return false;
	f->exit_reason = "retry-frame-cap";
	return true;
}

static int qsee_verify_poll(struct gf3626_tee *f, bool touch_down,
			    bool helper_capturing,
			    struct gf3626_irq_event *ev)
{
	struct gf_res res = { 0 };
	if (qsee_op_irq_capture(f, &res))
		return -EIO;

	int64_t now = qsee_monotonic_ms();
	uint32_t irq = gf_get32(f->cap_buf + GF_CTX_IRQ_TYPE);
	uint32_t op = gf_get32(f->cap_buf + GF_CTX_OP);
	uint32_t mode = gf_get32(f->cap_buf + GF_CTX_MODE);
	uint32_t step = gf_get32(f->cap_buf + GF_CTX_STEP);
	uint32_t ev_fid = gf_get32(f->cap_buf + GF_EV_FID_OFF);
	uint32_t fid = (op == GF_OP_COMPLETED) ? ev_fid : 0u;
	bool fid_ok = fid && gf_fid_known(&f->fids, fid);
	bool matched = (op == GF_OP_COMPLETED &&
			res.status == GF_SUCCESS &&
			res.result == GF_SUCCESS &&
			fid_ok);

	ev->finger_down = (irq & GF_IRQ_FINGER_DOWN_MASK) != 0;
	ev->finger_up = (irq & GF_IRQ_FINGER_UP_MASK) != 0;
	ev->status = res.status != GF_SUCCESS ? res.status : res.result;

	if (ev->finger_up) {
		touch_down = false;
		f->retry_frames = 0u;
		f->preprocess_retries = 0u;
	} else if (ev->finger_down) {
		touch_down = true;
	}

	f->diag.status = res.status;
	f->diag.result = res.result;
	f->diag.irq = irq;
	f->diag.op = op;
	f->diag.mode = mode;
	f->diag.step = step;
	f->diag.fid = ev_fid;
	f->diag.fid_known = gf_fid_known(&f->fids, ev_fid) ? 1 : 0;
	f->diag.retry_frames = f->retry_frames;
	f->diag.preprocess_retries = f->preprocess_retries;
	f->diag.touch_down = touch_down ? 1 : 0;
	f->diag.n_fids = f->fids.count;
	f->diag.ms = now;
	if (qsee_verify_debug_enabled())
		qsee_verify_diag("poll", &f->diag);

	/* Transport / TA envelope failure is always a sensor error, never a
	 * wrong finger. */
	if (res.status != GF_SUCCESS) {
		f->exit_reason = "ta-error";
		ev->verify_outcome = GF_VERIFY_ERROR;
		return 0;
	}

	if (op == GF_OP_COMPLETED &&
	    (touch_down || helper_capturing || ev->finger_down || ev_fid != 0u)) {
		if (matched) {
			ev->verify_outcome = GF_VERIFY_MATCH;
			ev->fid = fid;
			f->exit_reason = "match";
			return 0;
		}
		if (res.result == GF_SUCCESS && fid != 0u && !fid_ok) {
			/* Fail-closed if TA matched an unlisted template ID. */
			f->exit_reason = "unknown-fid";
			ev->verify_outcome = GF_VERIFY_ERROR;
			return 0;
		}
		if (res.result == GF_SUCCESS ||
		    res.result == GF_ERROR_NOT_MATCH) {
			ev->verify_outcome = GF_VERIFY_NO_MATCH;
			f->exit_reason = "completed-mismatch";
			return 0;
		}
		if (res.result != GF_ERROR_MATCH_FAIL_AND_RETRY &&
		    !gf_is_retryable_status(res.result)) {
			ev->verify_outcome = GF_VERIFY_ERROR;
			f->exit_reason = "completed-sensor-error";
			return 0;
		}
	}

	/*
	 * The TA emits one retry status for a press, then result=0 frames
	 * while the finger stays down. Count those held frames too so a
	 * sustained wrong-finger press reaches the cap, while an early
	 * FINGER_UP still resets the count and exits retry.
	 */
	if (touch_down && f->retry_frames > 0u &&
	    res.result == GF_SUCCESS && op != GF_OP_COMPLETED &&
	    ev_fid == 0u) {
		if (qsee_verify_retry_cap(f))
			ev->verify_outcome = GF_VERIFY_NO_MATCH;
		return 0;
	}

	if (res.result == GF_ERROR_MATCH_FAIL_AND_RETRY) {
		if (qsee_verify_retry_cap(f))
			ev->verify_outcome = GF_VERIFY_NO_MATCH;
		return 0;
	}

	if (res.result == GF_ERROR_PREPROCESS_FAILED) {
		bool finger_still_down =
			touch_down && !ev->finger_up &&
			(ev->finger_down || qsee_irq_level(f) > 0);
		if (finger_still_down &&
		    f->preprocess_retries < GF_VERIFY_MAX_PREPROCESS_RETRIES &&
		    f->preprocess_session_retries < GF_VERIFY_MAX_PREPROCESS_SESSION) {
			f->preprocess_retries++;
			f->preprocess_session_retries++;
			int pr = qsee_cancel(f);
			struct gf_res rr = { 0 };
			if (!pr)
				pr = qsee_op_irq_capture(f, &rr);
			if (!pr)
				pr = qsee_op_authenticate(f, 0u);
			f->diag.ms = qsee_monotonic_ms();
			f->diag.preprocess_retries = f->preprocess_retries;
			f->diag.retry_frames = f->retry_frames;
			f->diag.touch_down = touch_down ? 1 : 0;
			f->diag.n_fids = f->fids.count;
			qsee_verify_diag("1009-recovery", &f->diag);
			if (pr)
				return pr;
			return 0;
		}
		if (qsee_verify_retry_cap(f))
			ev->verify_outcome = GF_VERIFY_RETRY;
		return 0;
	}

	if (gf_is_retryable_status(res.result)) {
		if (qsee_verify_retry_cap(f))
			ev->verify_outcome = GF_VERIFY_RETRY;
		return 0;
	}

	if (res.result == GF_ERROR_NOT_MATCH) {
		ev->verify_outcome = GF_VERIFY_NO_MATCH;
		f->exit_reason = "not-match";
		return 0;
	}

	if (res.result != GF_SUCCESS) {
		/* Report unknown TA/sensor errors as errors, not wrong finger. */
		ev->verify_outcome = GF_VERIFY_ERROR;
		f->exit_reason = "sensor-error";
		return 0;
	}

	return 0;
}

static void qsee_verify_on_exit(struct gf3626_tee *f,
				enum gf_verify_outcome outcome,
				bool touch_down, bool timeout_exit)
{
	if (outcome != GF_VERIFY_MATCH)
		f->need_finger_up = touch_down || qsee_irq_level(f) > 0;
	if (outcome == GF_VERIFY_NO_MATCH || outcome == GF_VERIFY_ERROR ||
	    timeout_exit) {
		const char *reason = timeout_exit ? "finger-up-tail-timeout" :
				     (f->exit_reason ? f->exit_reason : "exit");
		f->diag.ms = qsee_monotonic_ms();
		f->diag.retry_frames = f->retry_frames;
		f->diag.preprocess_retries = f->preprocess_retries;
		f->diag.touch_down = touch_down ? 1 : 0;
		f->diag.n_fids = f->fids.count;
		qsee_verify_diag(reason, &f->diag);
	}
}

static int qsee_pre_enroll(struct gf3626_tee *f, uint64_t *challenge)
{
	uint8_t pre[GF_LEN_PRE_ENROLL] = { 0 };
	struct gf_res res = { 0 };
	int rc = qsee_step("pre_enroll",
			   qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_PRE_ENROLL,
				     pre, sizeof(pre), &res), &res);
	if (rc)
		return rc;
	uint64_t c = gf_get64(pre + GF_TA_HDR_SIZE);
	if (!c)
		c = gf_get64(pre + 0x20);
	*challenge = c;
	return 0;
}

static int qsee_enroll_start(struct gf3626_tee *f,
			     const uint8_t hat[GF_HAT_SIZE])
{
	uint8_t ebuf[GF_LEN_ENROLL];
	struct gf_res res = { 0 };

	f->enroll_accepted = 0;
	f->enroll_latched = false;
	f->enroll_last_step = UINT32_MAX;

	int rc = qsee_op_screen_on(f);
	if (rc)
		return rc;
	gf_milan_build_enroll(ebuf, 0u, hat);
	rc = qsee_step("enroll start",
		       qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_ENROLL,
				 ebuf, sizeof(ebuf), &res), &res);
	explicit_bzero(ebuf, sizeof(ebuf));
	if (rc || res.result != GF_SUCCESS) {
		fprintf(stderr,
			"gf3626-qsee-worker: enroll start failed: status=%u result=%u\n",
			res.status, res.result);
		return rc ? rc : -EIO;
	}
	qsee_drain_irq(f);
	qsee_cap_clear_event(f);
	return 0;
}

static int qsee_enroll_round_begin(struct gf3626_tee *f)
{
	f->enroll_saw_touch = false;
	f->enroll_press_accepted = false;
	f->enroll_touch_deadline = 0;
	return 0;
}

static bool qsee_enroll_latched(const struct gf3626_tee *f)
{
	return f->enroll_latched;
}

static int qsee_enroll_poll(struct gf3626_tee *f, struct gf3626_irq_event *ev)
{
	if (f->enroll_saw_touch && f->enroll_touch_deadline &&
	    qsee_monotonic_ms() >= f->enroll_touch_deadline) {
		ev->enroll_sample = true;
		ev->finger_up = true;
		ev->enroll_total = GF_ENROLL_TOTAL_EST;
		if (f->enroll_press_accepted) {
			ev->enroll_code = 0u;
			f->enroll_accepted++;
		} else {
			ev->enroll_code = 3u;
		}
		ev->enroll_remaining = GF_ENROLL_TOTAL_EST > f->enroll_accepted ?
				       GF_ENROLL_TOTAL_EST - f->enroll_accepted : 1u;
		return 0;
	}

	struct gf_res res = { 0 };
	if (qsee_op_irq_capture(f, &res))
		return -EIO;

	uint32_t irq = gf_get32(f->cap_buf + GF_CTX_IRQ_TYPE);
	uint32_t op = gf_get32(f->cap_buf + GF_CTX_OP);
	uint32_t mode = gf_get32(f->cap_buf + GF_CTX_MODE);
	uint32_t step = gf_get32(f->cap_buf + GF_CTX_STEP);
	ev->status = res.status != GF_SUCCESS ? res.status : res.result;

	if ((irq & GF_IRQ_FINGER_DOWN_MASK) || f->enroll_saw_touch)
		f->enroll_latched = true;
	if ((irq & GF_IRQ_FINGER_DOWN_MASK) ||
	    (!f->enroll_saw_touch && step >= 2u && step != f->enroll_last_step &&
	     res.status == GF_SUCCESS && res.result == GF_SUCCESS)) {
		f->enroll_saw_touch = true;
		f->enroll_latched = true;
		if (!f->enroll_touch_deadline)
			f->enroll_touch_deadline = qsee_monotonic_ms() + 15000;
	}
	f->enroll_last_step = step;

	if (op == GF_OP_COMPLETED && mode == 2u && res.status == GF_SUCCESS) {
		uint32_t ev_fid = gf_get32(f->cap_buf + GF_EV_FID_OFF);
		if (ev_fid != 0u) {
			ev->enroll_sample = true;
			ev->enroll_completed = true;
			ev->finger_up = true;
			ev->fid = ev_fid;
			ev->enroll_code = 0u;
			ev->enroll_remaining = 0u;
			ev->enroll_total = GF_ENROLL_TOTAL_EST;
			return 0;
		}
	}
	if (f->enroll_saw_touch && !(irq & GF_IRQ_FINGER_UP_MASK) &&
	    res.status == GF_SUCCESS && res.result == GF_SUCCESS)
		f->enroll_press_accepted = true;
	if (f->enroll_saw_touch && (irq & GF_IRQ_FINGER_UP_MASK)) {
		ev->enroll_sample = true;
		ev->finger_up = true;
		ev->enroll_total = GF_ENROLL_TOTAL_EST;
		if (f->enroll_press_accepted ||
		    (res.status == GF_SUCCESS && res.result == GF_SUCCESS)) {
			ev->enroll_code = 0u;
			f->enroll_accepted++;
		} else {
			ev->enroll_code = 3u;
		}
		ev->enroll_remaining = GF_ENROLL_TOTAL_EST > f->enroll_accepted ?
				       GF_ENROLL_TOTAL_EST - f->enroll_accepted : 1u;
	}
	return 0;
}

static void qsee_enroll_finish(struct gf3626_tee *f, bool ok)
{
	if (f->broken)
		return;
	if (!ok)
		(void)qsee_cancel(f);
	uint8_t pbuf[GF_LEN_POST_ENROLL] = { 0 };
	struct gf_res pres = { 0 };
	(void)qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_POST_ENROLL,
			pbuf, sizeof(pbuf), &pres);
}

static int qsee_save_template(struct gf3626_tee *f, uint32_t gid,
			      uint32_t fid, bool enroll)
{
	uint8_t sbuf[GF_LEN_SAVE];
	struct gf_res res = { 0 };
	gf_milan_build_save(sbuf, gid, fid);
	/* Ignore rsp+0x50: only status==0 && result==0 proves save. */
	int sr = qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_SAVE,
			   sbuf, sizeof(sbuf), &res);
	if (qsee_step("save", sr, &res) || res.result != GF_SUCCESS)
		return -EIO;
	if (enroll) {
		int rc = gf_fid_add(f->files.dir, &f->fids, fid);
		if (rc < 0) {
			/* Do not leave an untracked template in the TA if the
			 * host-side fid list could not be persisted. */
			uint8_t rbuf[GF_QSEE_LEN_REMOVE];
			struct gf_res rres = { 0 };
			if (gf_milan_build_remove(rbuf, gid, fid))
				(void)qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_REMOVE,
						rbuf, sizeof(rbuf), &rres);
			return rc;
		}
	}
	return 0;
}

static int qsee_enumerate(struct gf3626_tee *f,
			  uint32_t fids[GF_MAX_TEMPLATES], uint32_t *count)
{
	uint32_t ta_fids[GF_MAX_TEMPLATES] = { 0 };
	uint32_t ta_cnt = 0;
	bool present = false;
	int rc = qsee_op_enumerate(f, ta_fids, &ta_cnt, &present);
	if (rc)
		return rc;
	if (present) {
		memcpy(fids, ta_fids, ta_cnt * sizeof(uint32_t));
		*count = ta_cnt;
	} else {
		memcpy(fids, f->fids.ids, f->fids.count * sizeof(uint32_t));
		*count = f->fids.count;
	}
	return 0;
}

static int qsee_remove(struct gf3626_tee *f, uint32_t fid)
{
	uint8_t rbuf[GF_QSEE_LEN_REMOVE];
	struct gf_res res = { 0 };
	/* Strictly refuse fid == 0 (wipes entire group). */
	if (!gf_milan_build_remove(rbuf, 0u, fid))
		return -EINVAL;
	int rc = qsee_step("remove",
			   qsee_send(f, GF_ENTRY_INVOKE, GF_CMD_REMOVE,
				     rbuf, sizeof(rbuf), &res), &res);
	if (!rc) {
		(void)gf_fid_remove(f->files.dir, &f->fids, fid);
		uint32_t dummy[GF_MAX_TEMPLATES], cnt = 0;
		(void)qsee_op_enumerate(f, dummy, &cnt, NULL);
	}
	return rc;
}

static void qsee_close(struct gf3626_tee *f)
{
	if (!f)
		return;
	/* Unloads goodixfp before tearing down listener 0x0a */
	if (f->qfd >= 0)
		close(f->qfd);
	f->qfd = -1;
	f->app = 0;
	f->booted = false;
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
	gf3626_qsee_files_close(&f->files);
	if (f->files.dir >= 0)
		close(f->files.dir);
	qsee_power_off(f);
	if (f->fp_fd >= 0)
		close(f->fp_fd);
	if (f->cap_buf)
		explicit_bzero(f->cap_buf, GF_CAP_LEN);
	explicit_bzero(f->hmac_cache, sizeof(f->hmac_cache));
	free(f->req);
	free(f->rsp);
	free(f->cap_buf);
	free(f);
}

static int qsee_open(struct gf3626_tee **out, const char *firmware,
		     bool resident)
{
	(void)resident;
	struct gf3626_tee *f = calloc(1, sizeof(*f));
	if (!f)
		return -ENOMEM;

	f->qfd = f->lfd = f->fp_fd = f->files.dir = -1;
	f->req = calloc(1, GF_MILAN_HDR);
	f->rsp = calloc(1, GF_MILAN_HDR);
	f->cap_buf = calloc(1, GF_CAP_LEN);
	int rc = -ENOMEM;
	if (!f->req || !f->rsp || !f->cap_buf)
		goto fail;

	f->qfd = open(GF_QSEECOM_DEVICE, O_RDWR | O_CLOEXEC);
	f->fp_fd = open(GF_FP_DEVICE, O_RDWR | O_CLOEXEC);
	if (f->qfd < 0 || f->fp_fd < 0) {
		rc = -errno;
		goto fail;
	}
	rc = qsee_listen(f);
	if (!rc)
		rc = qsee_load(f, firmware);
	if (!rc)
		rc = qsee_ensure_init(f);
	if (rc)
		goto fail;

	*out = f;
	return 0;
fail:
	fprintf(stderr, "gf3626-qsee-worker: no session: %s\n", strerror(-rc));
	qsee_close(f);
	return rc;
}

const struct gf3626_tee_ops gf3626_tee_backend = {
	.worker_name = "gf3626-qsee-worker",
	.ready_status = "Holding the GF3626 QSEE session",
	.require_firmware_arg = true,
	.keep_armed_in_suspend = false,
	.active_polling = true,
	.active_poll_ms = GF_VERIFY_ACTIVE_POLL_MS,
	.burst_tail_ms = GF_VERIFY_BURST_TAIL_MS,
	.finger_up_tail_ms = GF_VERIFY_UP_TAIL_MS,
	.wait_finger_up_after_verify = false,
	.open = qsee_open,
	.close = qsee_close,
	.fp_fd = qsee_fp_fd,
	.is_broken = qsee_is_broken,
	.ensure_init = qsee_ensure_init,
	.power_off = NULL,
	.drain_irq = qsee_drain_irq,
	.irq_level = qsee_irq_level,
	.enumerate = qsee_enumerate,
	.remove = qsee_remove,
	.verify_need_release = qsee_verify_need_release,
	.verify_mark_release = qsee_verify_mark_release,
	.verify_begin = qsee_verify_begin,
	.verify_poll = qsee_verify_poll,
	.verify_on_exit = qsee_verify_on_exit,
	.pre_enroll = qsee_pre_enroll,
	.enroll_start = qsee_enroll_start,
	.enroll_round_begin = qsee_enroll_round_begin,
	.enroll_poll = qsee_enroll_poll,
	.enroll_latched = qsee_enroll_latched,
	.enroll_finish = qsee_enroll_finish,
	.save_template = qsee_save_template,
	.cancel = qsee_cancel,
	.poll_finger_up = NULL,
};
