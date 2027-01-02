/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host ASan/UBSan test of the shared GF3626 worker state machine (do_verify
 * and do_enroll in gf3626-worker.c) against a mock TEE backend and mock
 * UFW1 helper peer.
 *
 * Specifically verifies:
 *  - Unknown / sensor errors in do_verify() fail the operation instead of
 *    emitting UFW1 sample 1 (which would count toward Denial's PIN lockout).
 *  - Enroll save_template() failure (e.g. fids.list save error) fails
 *    enrollment without emitting UFF1 result 0. */
#define GF3626_TEST_WORKER
#include "gf3626-worker.c"
#include <pthread.h>

#define check(x) do { if (!(x)) { \
	fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)

struct gf3626_tee {
	int irq_pipe[2];
	struct gf3626_irq_event events[8];
	size_t n_events;
	size_t idx;
	int save_rc;
	int cancel_calls;
	int enroll_finish_calls;
	bool enroll_finish_ok;
};

static int mock_fp_fd(struct gf3626_tee *t) { return t->irq_pipe[0]; }
static bool mock_is_broken(const struct gf3626_tee *t) { (void)t; return false; }
static int mock_ensure_init(struct gf3626_tee *t) { (void)t; return 0; }
static void mock_drain_irq(struct gf3626_tee *t)
{
	uint8_t b[16];
	struct pollfd p = { .fd = t->irq_pipe[0], .events = POLLIN };
	while (poll(&p, 1, 0) > 0 && (p.revents & POLLIN)) {
		if (read(t->irq_pipe[0], b, sizeof(b)) <= 0)
			break;
	}
}
static int mock_irq_level(struct gf3626_tee *t)
{
	return t->idx < t->n_events ? 1 : 0;
}
static int mock_verify_begin(struct gf3626_tee *t) { (void)t; return 0; }
static int mock_verify_poll(struct gf3626_tee *t, bool touch_down,
			    bool helper_capturing, struct gf3626_irq_event *ev)
{
	(void)touch_down;
	(void)helper_capturing;
	if (t->idx >= t->n_events)
		return -EIO;
	*ev = t->events[t->idx++];
	return 0;
}
static int mock_pre_enroll(struct gf3626_tee *t, uint64_t *challenge)
{
	(void)t;
	*challenge = 0x123456789abcdef0ULL;
	return 0;
}
static int mock_enroll_start(struct gf3626_tee *t, const uint8_t hat[GF_HAT_SIZE])
{
	(void)t;
	(void)hat;
	return 0;
}
static int mock_enroll_poll(struct gf3626_tee *t, struct gf3626_irq_event *ev)
{
	if (t->idx >= t->n_events)
		return -EIO;
	*ev = t->events[t->idx++];
	return 0;
}
static void mock_enroll_finish(struct gf3626_tee *t, bool ok)
{
	t->enroll_finish_calls++;
	t->enroll_finish_ok = ok;
}
static int mock_save_template(struct gf3626_tee *t, uint32_t gid,
			      uint32_t fid, bool enroll)
{
	(void)gid;
	(void)fid;
	(void)enroll;
	return t->save_rc;
}
static int mock_cancel(struct gf3626_tee *t)
{
	t->cancel_calls++;
	return 0;
}

static const struct gf3626_tee_ops mock_ops_irq = {
	.worker_name = "test-gf3626",
	.active_polling = false,
	.fp_fd = mock_fp_fd,
	.is_broken = mock_is_broken,
	.ensure_init = mock_ensure_init,
	.drain_irq = mock_drain_irq,
	.irq_level = mock_irq_level,
	.verify_begin = mock_verify_begin,
	.verify_poll = mock_verify_poll,
	.pre_enroll = mock_pre_enroll,
	.enroll_start = mock_enroll_start,
	.enroll_poll = mock_enroll_poll,
	.enroll_finish = mock_enroll_finish,
	.save_template = mock_save_template,
	.cancel = mock_cancel,
};

static const struct gf3626_tee_ops mock_ops_active = {
	.worker_name = "test-gf3626-qsee",
	.active_polling = true,
	.active_poll_ms = 1,
	.burst_tail_ms = 100,
	.finger_up_tail_ms = 50,
	.fp_fd = mock_fp_fd,
	.is_broken = mock_is_broken,
	.ensure_init = mock_ensure_init,
	.drain_irq = mock_drain_irq,
	.irq_level = mock_irq_level,
	.verify_begin = mock_verify_begin,
	.verify_poll = mock_verify_poll,
	.pre_enroll = mock_pre_enroll,
	.enroll_start = mock_enroll_start,
	.enroll_poll = mock_enroll_poll,
	.enroll_finish = mock_enroll_finish,
	.save_template = mock_save_template,
	.cancel = mock_cancel,
};

struct helper_peer {
	int rec_rd;
	int ctrl_wr;
	bool enroll;
	char log[2048];
	size_t log_len;
};

static void write_str(int fd, const void *buf, size_t n)
{
	const uint8_t *p = buf;
	while (n) {
		ssize_t w = write(fd, p, n);
		check(w > 0);
		p += (size_t)w;
		n -= (size_t)w;
	}
}

static void *helper_peer_run(void *arg)
{
	struct helper_peer *h = arg;
	FILE *fp = fdopen(h->rec_rd, "r");
	check(fp != NULL);
	char line[256];

	while (fgets(line, sizeof(line), fp)) {
		size_t n = strlen(line);
		if (h->log_len + n < sizeof(h->log)) {
			memcpy(h->log + h->log_len, line, n);
			h->log_len += n;
			h->log[h->log_len] = '\0';
		}
		if (h->enroll && !strncmp(line, "UFW1 challenge ", 15)) {
			uint8_t hat[GF_HAT_SIZE] = { 0 };
			write_str(h->ctrl_wr, "hat\n", 4);
			write_str(h->ctrl_wr, hat, sizeof(hat));
		} else if (!strcmp(line, "UFW1 prepared\n") ||
			   !strcmp(line, "UFW1 down\n")) {
			write_str(h->ctrl_wr, "capture\n", 8);
		} else if (!strncmp(line, "UFW1 sample ", 12)) {
			write_str(h->ctrl_wr, "finish\n", 7);
		}
	}
	fclose(fp);
	close(h->ctrl_wr);
	return NULL;
}

static int run_verify_case(const struct gf3626_tee_ops *ops,
			   const struct gf3626_irq_event *events, size_t n,
			   char *out, size_t out_cap)
{
	struct gf3626_tee tee = { 0 };
	check(pipe(tee.irq_pipe) == 0);
	memcpy(tee.events, events, n * sizeof(*events));
	tee.n_events = n;
	uint32_t seq = 1;
	write_str(tee.irq_pipe[1], &seq, sizeof(seq));

	int ctrl[2], rec[2];
	check(pipe(ctrl) == 0 && pipe(rec) == 0);
	struct helper_peer peer = { .rec_rd = rec[0], .ctrl_wr = ctrl[1] };
	pthread_t th;
	check(pthread_create(&th, NULL, helper_peer_run, &peer) == 0);

	FILE *records = fdopen(rec[1], "w");
	check(records != NULL);
	struct gf_worker w = {
		.ops = ops,
		.tee = &tee,
		.ctrl_fd = ctrl[0],
		.records = records,
	};
	int rc = do_verify(&w);
	fclose(records);
	pthread_join(th, NULL);
	snprintf(out, out_cap, "%s", peer.log);
	close(ctrl[0]);
	close(tee.irq_pipe[0]);
	close(tee.irq_pipe[1]);
	check(tee.cancel_calls >= 1);
	return rc;
}

static void test_verify_outcomes(void)
{
	char out[2048];

	/* 1. Match */
	struct gf3626_irq_event ev_match[] = {
		{ .finger_down = true, .verify_outcome = GF_VERIFY_MATCH, .fid = 42u },
	};
	check(run_verify_case(&mock_ops_active, ev_match, 1, out, sizeof(out)) == 0);
	check(strstr(out, "UFW1 sample 0 0 42 0\n") != NULL);
	check(strstr(out, "UFF1 result 0 42\n") != NULL);

	/* 2. Genuine wrong finger -> sample 1 */
	struct gf3626_irq_event ev_nomatch[] = {
		{ .finger_down = true },
		{ .verify_outcome = GF_VERIFY_NO_MATCH, .status = GF_ERROR_NOT_MATCH },
	};
	check(run_verify_case(&mock_ops_active, ev_nomatch, 2, out, sizeof(out)) == 0);
	check(strstr(out, "UFW1 sample 1 0 0 0\n") != NULL);
	check(strstr(out, "UFF1 result 1 0\n") != NULL);

	/* 3. Retryable acquisition -> sample 3 */
	struct gf3626_irq_event ev_retry[] = {
		{ .finger_down = true, .verify_outcome = GF_VERIFY_RETRY,
		  .status = GF_ERROR_TOO_FAST },
	};
	check(run_verify_case(&mock_ops_irq, ev_retry, 1, out, sizeof(out)) == 0);
	check(strstr(out, "UFW1 sample 3 0 0 0\n") != NULL);
	check(strstr(out, "UFF1 result 3 0\n") != NULL);

	/* 4. Sensor / unknown error mid-capture -> error (-EIO), NO sample 1! */
	struct gf3626_irq_event ev_err_mid[] = {
		{ .finger_down = true },
		{ .verify_outcome = GF_VERIFY_ERROR, .status = 1055u },
	};
	check(run_verify_case(&mock_ops_active, ev_err_mid, 2, out, sizeof(out)) == -EIO);
	check(strstr(out, "UFW1 sample") == NULL);
	check(strstr(out, "UFF1 result") == NULL);

	/* 5. Sensor / unknown error in IRQ-driven mode too -> error (-EIO), NO sample 1! */
	check(run_verify_case(&mock_ops_irq, ev_err_mid, 2, out, sizeof(out)) == -EIO);
	check(strstr(out, "UFW1 sample") == NULL);
	check(strstr(out, "UFF1 result") == NULL);

	/* 6. Sensor error before finger down -> error (-EIO), NO down/sample/result! */
	struct gf3626_irq_event ev_err_standby[] = {
		{ .verify_outcome = GF_VERIFY_ERROR, .status = GF_ERROR_TA_DEAD },
	};
	check(run_verify_case(&mock_ops_active, ev_err_standby, 1, out, sizeof(out)) == -EIO);
	check(strstr(out, "UFW1 down") == NULL);
	check(strstr(out, "UFW1 sample") == NULL);
	check(strstr(out, "UFF1 result") == NULL);
}

static void test_enroll_save_failure(void)
{
	struct gf3626_tee tee = { .save_rc = -EACCES };
	check(pipe(tee.irq_pipe) == 0);
	tee.events[0] = (struct gf3626_irq_event){
		.enroll_sample = true,
		.enroll_completed = true,
		.finger_up = true,
		.fid = 77u,
		.enroll_code = 0u,
		.enroll_remaining = 0u,
		.enroll_total = 1u,
	};
	tee.n_events = 1;
	uint32_t seq = 1;
	write_str(tee.irq_pipe[1], &seq, sizeof(seq));

	int ctrl[2], rec[2];
	check(pipe(ctrl) == 0 && pipe(rec) == 0);
	struct helper_peer peer = { .rec_rd = rec[0], .ctrl_wr = ctrl[1], .enroll = true };
	pthread_t th;
	check(pthread_create(&th, NULL, helper_peer_run, &peer) == 0);

	FILE *records = fdopen(rec[1], "w");
	check(records != NULL);
	struct gf_worker w = {
		.ops = &mock_ops_active,
		.tee = &tee,
		.ctrl_fd = ctrl[0],
		.records = records,
	};
	int rc = do_enroll(&w);
	fclose(records);
	pthread_join(th, NULL);
	check(rc == -EACCES);
	check(tee.enroll_finish_calls == 1 && !tee.enroll_finish_ok);
	check(strstr(peer.log, "UFF1 result") == NULL);
	check(strstr(peer.log, "UFW1 cleaned") == NULL);
	close(ctrl[0]);
	close(tee.irq_pipe[0]);
	close(tee.irq_pipe[1]);
}

int main(void)
{
	test_verify_outcomes();
	test_enroll_save_failure();
	puts("gf3626-worker state machine: ok");
	return 0;
}
