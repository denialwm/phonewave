/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Native UFW1/UFF1 worker for the Egis ET5xx capacitive sensor (egtzappf, the
 * Motorola Edge 2021 berlna's) over legacy QSEECOM.
 *
 * The signed app runs unchanged. Enrollment is authorized only by an Android
 * hardware auth token the TEE Gatekeeper signed for the app's own challenge,
 * through Denial's root enrollment broker; the app checks its MAC. Templates
 * are the app's own encrypted files, kept by qseecom-secure-storage (or by
 * this worker's listener when that service is not running).
 *
 * Every app step is logged to stderr (the journal) without template or
 * token bytes. */
#define _GNU_SOURCE
#include "egis.h"
#include <errno.h>
#include <limits.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <linux/qcom_qseecom.h>
#include <time.h>
#include <unistd.h>

#define GOODIX_NATIVE_GROUP 941003u
static volatile sig_atomic_t worker_stopping;
#include "goodix-authorization.h"

#define EGIS_STORE	"/var/lib/qseecom-secure-storage/egis"
#define EGIS_USER_PATH	"/data/vendor_de/0/fpdata"
#define MAX_TEMPLATES	5u
/* Reply codes of do_enroll/do_identify seen from Motorola's library. */

struct worker {
	struct egis *e;
	FILE *records;
	int ctrl;
	bool open;
	uint64_t challenge, user_id;	/* of the accepted token */
};

static void on_signal(int sig) { (void)sig; worker_stopping = 1; }
static uint32_t g32(const uint8_t *p, int o) { uint32_t v; memcpy(&v, p + o, 4); return v; }
static void p32(uint8_t *p, int o, uint32_t v) { memcpy(p + o, &v, 4); }

static int64_t now_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int emit(struct worker *w, const char *line)
{
	return fprintf(w->records, "%s\n", line) < 0 || fflush(w->records) ? -EPIPE : 0;
}

/* One control line from the helper; -ETIMEDOUT, -EPIPE or -ECANCELED. */
static int control_line(struct worker *w, char *line, size_t cap, int timeout_ms)
{
	size_t used = 0;
	int64_t deadline = now_ms() + timeout_ms;
	while (!worker_stopping) {
		int64_t left = deadline - now_ms();
		if (left <= 0) return -ETIMEDOUT;
		struct pollfd p = { .fd = w->ctrl, .events = POLLIN };
		int r = poll(&p, 1, left > 500 ? 500 : (int)left);
		if (r < 0 && errno == EINTR) continue;
		if (r < 0) return -errno;
		if (!r) continue;
		char c;
		ssize_t n = read(w->ctrl, &c, 1);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -EPIPE;
		if (c == '\n') { line[used] = 0; return 0; }
		if (used + 1 >= cap) return -EPROTO;
		line[used++] = c;
	}
	return -ECANCELED;
}

static int expect(struct worker *w, const char *want, int timeout_ms)
{
	char line[32];
	int r = control_line(w, line, sizeof(line), timeout_ms);
	if (!r && strcmp(line, want)) {
		fprintf(stderr, "egis-worker: expected %s, got %s\n", want, line);
		r = -EPROTO;
	}
	return r;
}

/* Call cmd and follow the app's opcodes until it is done with it. */
static int call_steps(struct worker *w, uint32_t cmd, uint8_t *b1, int32_t *code)
{
	for (int i = 0; i < 40 && !worker_stopping; i++) {
		struct egis_call c = { .cmd = cmd, .block1 = b1 };
		int r = egis_call(w->e, &c, code);
		fprintf(stderr, "egis-worker: cmd %#x: r=%d code=%d op=%u arg=%u flags=%#x\n",
			cmd, r, *code, g32(b1, 0), g32(b1, 4), g32(b1, 8));
		if (r || !g32(b1, 0)) return r;
		r = egis_opcode(w->e, b1, 3000);
		if (r) return r < 0 ? r : -ETIMEDOUT;
	}
	return worker_stopping ? -ECANCELED : -ELOOP;
}

static int extra(struct worker *w, uint32_t sub, uint8_t *b2, int32_t *code)
{
	p32(b2, 0x124, sub);
	struct egis_call c = { .cmd = EGIS_EXTRA_COMMAND, .block2 = b2 };
	*code = 0;	/* egis_call sets it only when the call reached the app */
	int r = egis_call(w->e, &c, code);
	fprintf(stderr, "egis-worker: extra %#x: r=%d code=%d\n", sub, r, *code);
	return r ? r : (*code ? -EIO : 0);
}

static int session_open(struct worker *w, const char *firmware)
{
	uint8_t info[2], b1[EGIS_BLOCK1] = { 0 }, b2[EGIS_BLOCK2] = { 0 };
	uint32_t n = sizeof(info);
	int32_t code = 0;
	w->e = egis_open(firmware, EGIS_STORE, false);
	if (!w->e) return -ENODEV;
	struct egis_call init = { .cmd = EGIS_DATA_INIT, .out = info, .out_len = &n };
	int r = egis_call(w->e, &init, &code);
	fprintf(stderr, "egis-worker: data_init r=%d code=%d\n", r, code);
	if (r || code) return -EIO;
	w->open = true;
	r = call_steps(w, EGIS_PREPARE, b1, &code);
	if (r || code) return r ? r : -EIO;
	/* The stock HAL's user path: where the app names its files. */
	strcpy((char *)b2, EGIS_USER_PATH);
	return extra(w, 0, b2, &code);
}

static void session_close(struct worker *w)
{
	int32_t code;
	uint8_t b1[EGIS_BLOCK1] = { 0 };
	if (w->open) {
		struct egis_call c = { .cmd = EGIS_CLEANUP, .block1 = b1 };
		egis_call(w->e, &c, &code);
		struct egis_call u = { .cmd = EGIS_DATA_UNINIT };
		egis_call(w->e, &u, &code);
	}
	egis_close(w->e);
	w->e = NULL;
	w->open = false;
}

static int list_ids(struct worker *w, uint32_t *ids, uint32_t *count)
{
	uint8_t b2[EGIS_BLOCK2] = { 0 };
	int32_t code;
	int r = extra(w, 3, b2, &code);
	if (r) return r;
	*count = g32(b2, 0x104);
	if (*count > MAX_TEMPLATES) return -EOVERFLOW;
	for (uint32_t i = 0; i < *count; i++) ids[i] = g32(b2, 0x110 + 4 * i);
	return 0;
}

/* What the stock HAL does when the app answers -60 to a token: ask
 * keymaster64 for the auth token key for fingerprint use (0x205, type 2) and
 * hand keymaster's reply to the app (EXCMD 21, subcommand 0x10) unchanged.
 * Its bytes are never logged or kept. */
#define KM_GET_AUTH_TOKEN_KEY	0x205u
#define KM_FINGERPRINT		2u
static int provision_token_key(struct worker *w)
{
	int fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC), r = -EIO;
	if (fd < 0) return -errno;
	struct qcom_qseecom_lookup lk = { 0 };
	memcpy(lk.name, "keymaster64", sizeof("keymaster64"));
	static uint8_t req[8], rsp[0x420], b2[EGIS_BLOCK2];
	if (ioctl(fd, QCOM_QSEECOM_IOC_LOOKUP, &lk) < 0 || !lk.app_id) { r = -ENOENT; goto out; }
	memset(rsp, 0, sizeof(rsp));
	p32(req, 0, KM_GET_AUTH_TOKEN_KEY);
	p32(req, 4, KM_FINGERPRINT);
	struct qcom_qseecom_send snd = { .app_id = lk.app_id, .req_len = sizeof(req), .rsp_len = sizeof(rsp),
					 .req_ptr = (uintptr_t)req, .rsp_ptr = (uintptr_t)rsp };
	if (ioctl(fd, QCOM_QSEECOM_IOC_SEND, &snd) < 0) { r = -errno; goto out; }
	int32_t status = (int32_t)g32(rsp, 0);
	uint32_t len = g32(rsp, 8);
	fprintf(stderr, "egis-worker: keymaster auth token key status=%d length=%u\n", status, len);
	if (status || !len || len > 0x200) goto out;
	int32_t code;
	memset(b2, 0, sizeof(b2));
	memcpy(b2 + 0x128, rsp + 12, len);
	p32(b2, 0x328, len);
	r = extra(w, 0x10, b2, &code);
out:
	explicit_bzero(rsp, sizeof(rsp));
	explicit_bzero(b2, sizeof(b2));
	close(fd);
	return r;
}

/* The app's challenge, a token for it from the broker, then the token as the
 * stock HAL hands it over (EXCMD_SET_AUTHTOKEN): the 69-byte wire token
 * unpacked into an 80-byte aligned record, fields copied byte for byte. */
static int authorize(struct worker *w)
{
	uint8_t b2[EGIS_BLOCK2] = { 0 }, hat[69] = { 0 }, rec[80] = { 0 };
	int32_t code;
	int r = extra(w, 0xe, b2, &code);
	uint64_t challenge = 0;
	if (!r && g32(b2, 0x328) == 8) memcpy(&challenge, b2 + 0x128, 8);
	if (r || !challenge) return r ? r : -EPROTO;
	r = worker_authorize(NULL, challenge, hat);
	fprintf(stderr, "egis-worker: broker authorization r=%d\n", r);
	if (r) return r;
	w->challenge = challenge;
	memcpy(&w->user_id, hat + 9, 8);
	rec[0] = hat[0];			/* version */
	memcpy(rec + 8, hat + 1, 16);		/* challenge, user id */
	memcpy(rec + 24, hat + 17, 8);		/* authenticator id */
	memcpy(rec + 32, hat + 25, 4);		/* authenticator type */
	memcpy(rec + 40, hat + 29, 8);		/* timestamp */
	memcpy(rec + 48, hat + 37, 32);		/* MAC */
	memset(b2, 0, sizeof(b2));
	memcpy(b2 + 0x128, rec, sizeof(rec));
	p32(b2, 0x328, sizeof(rec));
	r = extra(w, 1, b2, &code);
	if (r && code == -60 && !provision_token_key(w)) {
		memset(b2, 0, sizeof(b2));
		memcpy(b2 + 0x128, rec, sizeof(rec));
		p32(b2, 0x328, sizeof(rec));
		r = extra(w, 1, b2, &code);
	}
	explicit_bzero(hat, sizeof(hat));
	explicit_bzero(rec, sizeof(rec));
	explicit_bzero(b2, sizeof(b2));
	return r ? -EACCES : 0;
}

/* Wait for the sensor's interrupt while watching the helper's control
 * channel. 0 on the interrupt; suspend/resume are answered while waiting. */
static int wait_touch(struct worker *w, bool verify, int timeout_ms)
{
	int64_t deadline = timeout_ms < 0 ? INT64_MAX : now_ms() + timeout_ms;
	char line[32];
	size_t used = 0;
	while (!worker_stopping) {
		int64_t left = deadline - now_ms();
		if (left <= 0) return -ETIMEDOUT;
		/* A command that has started arriving is read whole before the
		 * sensor is looked at again: poll ignores a negative descriptor. */
		struct pollfd p[2] = { { .fd = used ? -1 : egis_irq_fd(w->e), .events = POLLIN },
				       { .fd = w->ctrl, .events = POLLIN } };
		int r = poll(p, 2, left > 500 ? 500 : (int)left);
		if (r < 0 && errno == EINTR) continue;
		if (r < 0) return -errno;
		if (p[0].revents & POLLIN) return egis_take_irq(w->e);
		if (!(p[1].revents & (POLLIN | POLLHUP))) continue;
		char c;
		ssize_t n = read(w->ctrl, &c, 1);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -EPIPE;
		if (c != '\n') {
			if (used + 1 >= sizeof(line)) return -EPROTO;
			line[used++] = c;
			continue;
		}
		line[used] = 0;
		used = 0;
		if (!verify) return -EPROTO;
		if (!strcmp(line, "suspend")) {
			/* Until resume, leave the sensor's interrupt unread: the
			 * helper takes no finger while suspended, and a touch that
			 * woke the phone is still pending when the wait goes on. */
			if ((r = emit(w, "UFW1 suspended"))) return r;
			for (;;) {
				r = control_line(w, line, sizeof(line), INT_MAX);
				if (r == -ETIMEDOUT) continue;
				if (r) return r;
				if (strcmp(line, "resume")) return -EPROTO;
				break;
			}
			r = emit(w, "UFW1 resumed");
		} else if (!strcmp(line, "resume")) {
			r = emit(w, "UFW1 resumed");
		} else {
			r = -EPROTO;
		}
		if (r) return r;
	}
	return -ECANCELED;
}

/* Call cmd and follow its opcodes until the app returns opcode 0, as the stock
 * library does: 4 waits for the sensor interrupt (argument: timeout in ms,
 * all ones for none; on a timeout the app is called again), 7 sleeps, 8
 * resets, 5 (finger down) and 6 (a timing mark) only ask to be called again.
 * In verify mode the first interrupt is the finger coming down: the helper
 * hears "down" and answers "capture" before the app goes on. */
static int follow(struct worker *w, uint32_t cmd, uint8_t *b1, uint8_t *out, uint32_t outcap,
		  uint32_t *w4e0, int32_t *code, bool *touched, bool verify_wait)
{
	for (int i = 0; i < 400 && !worker_stopping; i++) {
		uint32_t cap = outcap;
		struct egis_call c = { .cmd = cmd, .block1 = b1, .w4e0 = w4e0 };
		if (out) { c.out = out; c.out_len = &cap; }
		int r = egis_call(w->e, &c, code);
		fprintf(stderr, "egis-worker: cmd %#x: r=%d code=%#x op=%u arg=%d flags=%#x progress=%u n=%u/%u id=%u w=%u\n",
			cmd, r, (unsigned)*code, g32(b1, 0), (int)g32(b1, 4), g32(b1, 8), g32(b1, 0x1c),
			g32(b1, 0x20), g32(b1, 0x24), g32(b1, 0x164), w4e0 ? *w4e0 : 0);
		if (r) return r;
		uint32_t op = g32(b1, 0);
		if (!op) return 0;
		if (op == EGIS_OP_WAIT_IRQ) {
			int timeout = (int)g32(b1, 4);
			if (touched && !*touched) timeout = -1;
			r = wait_touch(w, verify_wait && touched && !*touched, timeout < 0 ? -1 : timeout);
			if (r == -ETIMEDOUT) continue;
			if (r) return r;
			if (touched && !*touched) {
				*touched = true;
				if (verify_wait) {
					char line[32];
					if ((r = emit(w, "UFW1 down"))) return r;
					for (;;) {
						if ((r = control_line(w, line, sizeof(line), 15000))) return r;
						if (strcmp(line, "suspend")) break;
						if ((r = emit(w, "UFW1 suspend-busy"))) return r;
					}
					if (strcmp(line, "capture")) return -EPROTO;
				}
			}
			continue;
		}
		if (op == EGIS_OP_SLEEP || op == EGIS_OP_RESET) {
			if ((r = egis_opcode(w->e, b1, 3000)) < 0) return r;
		}
	}
	return worker_stopping ? -ECANCELED : -ELOOP;
}

static int do_enroll(struct worker *w)
{
	uint8_t b1[EGIS_BLOCK1] = { 0 }, out[0x200];
	int32_t code = 0;
	uint32_t ids[MAX_TEMPLATES], count = 0;
	int r = list_ids(w, ids, &count);
	if (!r && count >= MAX_TEMPLATES) r = -ENOSPC;
	if (!r) r = authorize(w);
	if (r) return r;
	/* The stock enroll thread: subcommand 0xa with the challenge at 0x108,
	 * then 2, then init_enroll. */
	{
		uint8_t b2[EGIS_BLOCK2] = { 0 };
		memcpy(b2 + 0x108, &w->challenge, 8);
		if ((r = extra(w, 0xa, b2, &code))) return -EACCES;
		memset(b2, 0, sizeof(b2));
		if ((r = extra(w, 2, b2, &code))) return -EACCES;
	}
	r = follow(w, EGIS_INIT_ENROLL, b1, NULL, 0, NULL, &code, NULL, false);
	if (r || code) return r ? r : -EACCES;
	if ((r = emit(w, "UFW1 prepared"))) goto abort;

	uint32_t last = 0;
	for (int touch = 0; touch < 40 && !worker_stopping; touch++) {
		if ((r = expect(w, "capture", 120000))) goto abort;
		/* The stock library starts every touch after the first with
		 * init_enroll again. */
		if (touch) {
			r = follow(w, EGIS_INIT_ENROLL, b1, NULL, 0, NULL, &code, NULL, false);
			if (r || code) { r = r ? r : -EIO; goto abort; }
		}
		bool touched = false;
		r = follow(w, EGIS_DO_ENROLL, b1, out, sizeof(out), NULL, &code, &touched, false);
		if (r) goto abort;
		if ((r = emit(w, "UFW1 captured"))) goto abort;
		uint32_t progress = g32(b1, 0x1c), fid = g32(b1, 0x164);
		if (progress > 100) progress = 100;
		bool done = progress == 100, accepted = progress > last && !(g32(b1, 8) & 8);
		fprintf(stderr, "egis-worker: touch %d code=%#x flags=%#x progress=%u accepted=%d id=%u\n",
			touch, (unsigned)code, g32(b1, 8), progress, accepted, fid);
		if (accepted) last = progress;
		if (fprintf(w->records, "UFW1 sample %u %u 0 100\n", done || accepted ? 0 : 3, 100 - last) < 0 ||
		    fflush(w->records)) { r = -EPIPE; goto abort; }
		if ((r = expect(w, "finish", 10000))) goto abort;
		/* The stock library ends every touch with final_enroll; it waits for
		 * the finger to lift and, at 100, stores the print. */
		r = follow(w, EGIS_FINAL_ENROLL, b1, out, sizeof(out), NULL, &code, NULL, false);
		if (!r && code) r = -EIO;
		if (r) goto abort;
		if (done) {
			uint32_t after[MAX_TEMPLATES], n = 0, id = 0;
			if ((r = list_ids(w, after, &n))) return r;
			for (uint32_t i = 0; i < n && !id; i++) {
				bool old = false;
				for (uint32_t j = 0; j < count; j++) old |= after[i] == ids[j];
				if (!old) id = after[i];
			}
			fprintf(stderr, "egis-worker: enrolled id=%u (block id %u)\n", id, fid);
			if (!id) return -EIO;
			if ((r = emit(w, "UFW1 cleaned"))) return r;
			return fprintf(w->records, "UFF1 result 0 %u\n", id) < 0 || fflush(w->records) ? -EPIPE : 0;
		}
		if ((r = emit(w, "UFW1 idle"))) goto abort;
	}
	r = -ECANCELED;
abort:
	{
		struct egis_call c = { .cmd = EGIS_CANCEL };
		egis_call(w->e, &c, &code);
	}
	return r;
}

static int do_verify(struct worker *w)
{
	uint8_t b1[EGIS_BLOCK1] = { 0 };
	int32_t code = 0;
	int r = follow(w, EGIS_INIT_IDENTIFY, b1, NULL, 0, NULL, &code, NULL, false);
	if (r || code) return r ? r : -EIO;
	if ((r = emit(w, "UFW1 standby"))) return r;
	bool touched = false;
	uint32_t matched = 0;
	r = follow(w, EGIS_DO_IDENTIFY, b1, NULL, 0, &matched, &code, &touched, true);
	/* The stock library reports a match with the print's id at block 0x34
	 * (0x14 holds the result, negative for none); 0x4e0 comes back 1. */
	fprintf(stderr, "egis-worker: identify flag=%u result=%d id=%u\n", matched, (int)g32(b1, 0x14), g32(b1, 0x34));
	matched = !r && matched == 1 && code == 0 && (int)g32(b1, 0x14) >= 0 ? g32(b1, 0x34) : 0;
	if (r) goto cancel;
	if ((r = emit(w, "UFW1 captured"))) goto cancel;
	uint32_t ids[MAX_TEMPLATES], count = 0;
	bool known = false;
	if (matched && !list_ids(w, ids, &count))
		for (uint32_t i = 0; i < count; i++) known |= ids[i] == matched;
	uint32_t result = known ? 0 : (g32(b1, 8) & 8) ? 3 : 1;
	uint32_t fid = result ? 0 : matched;
	fprintf(stderr, "egis-worker: identify code=%#x matched=%u known=%d result=%u\n",
		(unsigned)code, matched, known, result);
	if (fprintf(w->records, "UFW1 sample %u 0 %u 0\n", result, fid) < 0 || fflush(w->records)) {
		r = -EPIPE;
		goto cancel;
	}
	if ((r = expect(w, "finish", 10000))) goto cancel;
	{
		uint8_t out[0x200];
		/* Only a finished session may be reported cleaned. */
		r = follow(w, EGIS_FINAL_IDENTIFY, b1, out, sizeof(out), NULL, &code, NULL, false);
		if (!r && code) r = -EIO;
		if (r) goto cancel;
	}
	if ((r = emit(w, "UFW1 cleaned"))) return r;
	return fprintf(w->records, "UFF1 result %u %u\n", result, fid) < 0 || fflush(w->records) ? -EPIPE : 0;
cancel:
	{
		struct egis_call c = { .cmd = EGIS_CANCEL };
		egis_call(w->e, &c, &code);
	}
	return r;
}

static int operate(struct worker *w, const char *op, const char *firmware, uint32_t id)
{
	int r = session_open(w, firmware);
	if (r) return r;
	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		r = emit(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "list")) {
		uint32_t ids[MAX_TEMPLATES], count = 0;
		r = list_ids(w, ids, &count);
		for (uint32_t i = 0; !r && i < count; i++)
			if (fprintf(w->records, "UFF1 item %u\n", ids[i]) < 0) r = -EPIPE;
		if (!r) r = emit(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "delete")) {
		uint8_t b2[EGIS_BLOCK2] = { 0 };
		int32_t code;
		p32(b2, 0x100, id);
		r = extra(w, 0xb, b2, &code);
		if (!r) r = emit(w, "UFF1 result 0 0");
	} else if (!strcmp(op, "enroll")) {
		r = do_enroll(w);
	} else if (!strcmp(op, "verify")) {
		r = do_verify(w);
	} else {
		r = -EINVAL;
	}
	return r;
}

int main(int argc, char **argv)
{
	int a = 1;
	if (a < argc && !strncmp(argv[a], "--project=", 10)) a++;
	if (argc - a < 2 || argc - a > 3) {
		fprintf(stderr, "usage: egis-worker <probe|open|list|delete|enroll|verify> FIRMWARE [ID]\n");
		return 2;
	}
	const char *op = argv[a], *firmware = argv[a + 1];
	uint32_t id = 0;
	if (!strcmp(op, "delete")) {
		char *end = NULL;
		unsigned long v = argc - a == 3 ? strtoul(argv[a + 2], &end, 10) : 0;
		if (!v || v > UINT32_MAX || !end || *end) return 2;
		id = (uint32_t)v;
	} else if (argc - a != 2) {
		return 2;
	}
	(void)prctl(PR_SET_DUMPABLE, 0);
	struct sigaction sa = { .sa_handler = on_signal };
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);
	int rec = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (rec < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
	struct worker w = { .records = fdopen(rec, "w"), .ctrl = STDIN_FILENO };
	if (!w.records) return 2;
	int r = operate(&w, op, firmware, id);
	if (r) fprintf(stderr, "egis-worker: %s failed: %d (%s)\n", op, r, strerror(-r));
	session_close(&w);
	if (fclose(w.records)) r = -EPIPE;
	return r ? 1 : 0;
}
