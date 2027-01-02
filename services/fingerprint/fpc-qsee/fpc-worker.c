// SPDX-License-Identifier: LGPL-2.1-or-later
/* FPC QSEECOM worker behind the shared fingerprint helper: UFF1 and UFW1 records
 * on the duplicated stdout, commands on stdin. The kernel driver owns the
 * trusted application (/dev/fpc_qsee) and its file-service callbacks
 * (/dev/fpc_qsee_listener); this worker is the only client of both.
 *
 * The sensor is driven by the signed trusted application: reset, interrupt
 * and one command page at a time from here, everything else in the secure
 * world. Only metadata leaves this process; diagnostics go to stderr.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <time.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <unistd.h>

#include <linux/fpc_qsee.h>
#include <linux/qcom_qseecom.h>

#include "fpc-present.h"
#include "fpc-tac.h"
#include "fpc-files.h"
#include "fpc-templates.h"
#include "fpc1264.h"

#define FPC_DRIVER_DIR "/sys/bus/platform/drivers/fpc-qsee"
#define FPC_NODE "/dev/fpc_qsee"
#define FPC_LISTEN_NODE "/dev/fpc_qsee_listener"
#ifndef FPC_CONFIG
#define FPC_CONFIG "/run/phonewave-fingerprint/tail/fingerprint/sensor.conf"
#endif
#define FPC_STORAGE_DEFAULT "/var/lib/phonewave-fingerprint/fpc"
/* The phone's one user: the stock HAL's active group 0 (Android user 0,
 * whose database lives under /data/vendor_de/0). */
#define FPC_ACTIVE_SET 0
#define FPC_CAPTURE_TIMEOUT 15000
#define FPC_TOUCH_TIMEOUT 120000

volatile sig_atomic_t worker_stopping;

/* Denial's enrollment broker only answers its own Gatekeeper uid. */
#define GOODIX_NATIVE_GROUP 941003u
#define FPC_AUTH_TOKEN_SIZE 69u
#include "../goodix/goodix-authorization.h"

static void stop_worker(int signal_number) { (void)signal_number; worker_stopping = 1; }

static int64_t now_ms(void)
{
	struct timespec t;
	if (clock_gettime(CLOCK_MONOTONIC, &t))
		return -1;
	return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int record(FILE *records, const char *format, ...)
{
	va_list ap;
	int n;

	va_start(ap, format);
	n = vfprintf(records, format, ap);
	va_end(ap);
	return n < 0 || fflush(records) ? -1 : 0;
}

static bool valid_operation(const char *operation)
{
	return !strcmp(operation, "probe") || !strcmp(operation, "open") ||
	       !strcmp(operation, "list") || !strcmp(operation, "check-enroll") ||
	       !strcmp(operation, "enroll") || !strcmp(operation, "verify");
}

/* One line of control from the helper, up to timeout_ms. */
static int worker_control(char line[16], int timeout_ms)
{
	size_t n = 0;

	while (!worker_stopping && n < 15) {
		struct pollfd fd = {.fd = STDIN_FILENO, .events = POLLIN};
		int rc = poll(&fd, 1, timeout_ms > 1000 ? 1000 : timeout_ms);

		if (!rc && timeout_ms > 1000) {
			timeout_ms -= 1000;
			continue;
		}
		if (rc < 0 && errno == EINTR)
			continue;
		if (rc <= 0 || fd.revents & (POLLERR | POLLNVAL))
			return -1;
		{
			char c;
			ssize_t bytes = read(STDIN_FILENO, &c, 1);

			if (bytes < 0 && errno == EINTR)
				continue;
			if (bytes != 1 || (c < ' ' && c != '\n'))
				return -1;
			if (c == '\n') {
				line[n] = 0;
				return 0;
			}
			line[n++] = c;
		}
	}
	return -1;
}

static int expect(const char *word, int timeout_ms)
{
	char line[16];

	return worker_control(line, timeout_ms) || strcmp(line, word) ? -1 : 0;
}

/* Read optional storage configuration from the same tail as the helper.
 * The worker's second argument is the firmware path. */
static int conf_get(const char *path, const char *group, const char *key,
		    char *out, size_t out_len)
{
	FILE *f = fopen(path, "r");
	char line[256];
	bool in_group = false;
	int ret = -ENOENT;

	if (!f)
		return -errno;
	while (fgets(line, sizeof(line), f)) {
		char *nl = strpbrk(line, "\r\n");

		if (nl)
			*nl = 0;
		if (line[0] == '[') {
			char *end = strchr(line, ']');

			in_group = end && (size_t)(end - line - 1) == strlen(group) &&
				   !strncmp(line + 1, group, strlen(group));
			continue;
		}
		if (!in_group || line[0] == '#' || !line[0])
			continue;
		{
			char *eq = strchr(line, '=');

			if (!eq)
				continue;
			*eq = 0;
			if (!strcmp(line, key)) {
				snprintf(out, out_len, "%s", eq + 1);
				ret = 0;
				break;
			}
		}
	}
	fclose(f);
	return ret;
}

/* The sensor answers -12 (held in reset) until Linux releases it. */
static int sensor_up(struct fpc_tac *tac)
{
	return fpc_reset(tac, 0) || fpc_sensor_init(tac) ? -1 : 0;
}

static int db_open(struct fpc_tac *tac, const char *storage)
{
	char path[PATH_MAX], aside[PATH_MAX + 32];
	struct stat st;
	int ret;

	if (tac->protocol == FPC_PROTOCOL_1264)
		return fpc1264_db_load(tac, storage);

	/* The application keeps its template database in its secure storage;
	 * loading the host copy is what restores it after the trusted
	 * application reloads (a reboot, or a driver rebind).  With no stored
	 * copy, ask it for a fresh empty database; a load that finds nothing
	 * would otherwise leave it with no database at all. */
	snprintf(path, sizeof(path), "%s%s", storage, FPC_DB_PATH);
	if (stat(path, &st) || !S_ISREG(st.st_mode))
		return fpc_load_empty(tac) || fpc_load_instance_data(tac) ||
		       fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;

	/* A refusal also comes from the listener not answering in time, as
	 * when the worker before this one is still going away: retry before
	 * setting a stored copy aside. */
	for (int tries = 0; tries < 3; tries++) {
		if (tries)
			sleep(1);
		ret = fpc_db_load(tac, FPC_DB_PATH);
		if (ret >= 0)
			break;
	}
	if (!ret)
		return fpc_load_instance_data(tac) ||
		       fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;
	if (ret < 0) {
		/* A stored copy the application refuses must not wedge every
		 * later operation: keep it for inspection and start over with
		 * an empty database. */
		snprintf(aside, sizeof(aside), "%s.unreadable.%ld", path, (long)getpid());
		fprintf(stderr, "fpc-worker: stored database %s refused (%d), moved to %s\n",
			path, ret, rename(path, aside) ? "(rename failed)" : aside);
	}
	return fpc_load_empty(tac) || fpc_load_instance_data(tac) ||
		       fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;
}

static int db_store(struct fpc_tac *tac, const char *storage)
{
	return tac->protocol == FPC_PROTOCOL_1264 ?
		fpc1264_db_store(tac, storage) : fpc_db_store(tac, FPC_DB_PATH);
}

/* The HAL captures up to four times per touch; a lifted finger returns 1. */
/* Capacitive sensors report their own contact. Wait for a fresh press
 * between enrollment samples using the protocol's lift detection. */
static int fpc_wait_for_lift(struct fpc_tac *tac)
{
	uint32_t quality = 0;
	unsigned i;

	if (tac->protocol == FPC_PROTOCOL_1264)
		return fpc1264_wait_lift(tac, &worker_stopping);

	for (i = 0; i < 200; i++) {
		if (fpc_capture(tac, &quality) == 1)
			return 0;
		usleep(50 * 1000);
	}
	return -1;
}

static int fpc_capture_retry(struct fpc_tac *tac, uint32_t *quality)
{
	int capture = 0;
	unsigned i;

	/* A finger often rolls into place over its first few hundred
	 * milliseconds, so keep re-imaging well past that before giving the
	 * sample up as off-centre. */
	for (i = 0; i < (tac->protocol == FPC_PROTOCOL_1264 ? 3u : 12u) &&
	     !worker_stopping; i++) {
		capture = fpc_capture(tac, quality);
		if (capture == 0 || capture < 0 ||
		    (tac->protocol == FPC_PROTOCOL_1264 && capture != 1))
			break;
		usleep(tac->protocol == FPC_PROTOCOL_1264 ? 15000 : 150000);
	}
	fpc_sleep(tac);
	return capture;
}

/* Armed (sensor command 3), the sensor raises its interrupt when a finger
 * lands, but also pulses it with nothing on it: a trial capture tells, 1
 * being no finger, and re-arms. The capture that follows answers status 3
 * while the finger is not yet settled, and fpc_capture_retry() re-images
 * it. The qualify command (sensor 11) is not asked: this application
 * answers 0 to a real finger. A busy arm, or a quiet second, re-arms,
 * until @timeout_ms passes. */
static int fpc_wait_finger(struct fpc_tac *tac, uint32_t timeout_ms)
{
	int64_t deadline = now_ms() + timeout_ms;

	while (!worker_stopping) {
		int64_t left = deadline - now_ms();
		uint32_t wait = 1000;
		int ret;

		if (left <= 0)
			return -ETIMEDOUT;
		if ((uint64_t)left < wait)
			wait = (uint32_t)left;
		/* fpc_arm() drops an edge latched before it. */
		ret = fpc_arm(tac);
		if (ret == -EIO) {
			usleep(50 * 1000);
			continue;
		}
		if (ret) {
			fprintf(stderr, "fpc-worker: arm: %d\n", ret);
			return -EIO;
		}
		ret = fpc_wait_irq(tac, wait);
		if (ret == -ETIMEDOUT)
			continue;
		if (ret) {
			fprintf(stderr, "fpc-worker: irq wait: %d\n", ret);
			return ret;
		}
		if (tac->protocol != FPC_PROTOCOL_1264) {
			ret = fpc_capture(tac, NULL);
			if (ret == 1)
				continue;
			if (ret < 0)
				return ret;
		}
		return 0;
	}
	return -ECANCELED;
}

struct result {
	uint32_t code, identifier;
};

#define KM_APP_NAME		"keymaster64"
#define KM_CMD_GET_VERSION	0x200u
#define KM_CMD_AUTH_TOKEN_KEY	0x205u
#define KM_CMD_SET_VERSION	0x207u
#define KM_AUTH_TYPE_FP		2u
#define KM_KEY_MAX		512u

static uint32_t km_get32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 |
	       (uint32_t)p[3] << 24;
}

/* One keymaster64 command through /dev/qseecom_app; its replies start with
 * the status word. */
static int km_send(int fd, uint32_t app_id, const uint32_t *req, size_t req_size,
		   uint8_t *rsp, size_t rsp_size)
{
	struct qcom_qseecom_send s = {
		.app_id = app_id,
		.req_len = (uint32_t)req_size,
		.rsp_len = (uint32_t)rsp_size,
		.req_ptr = (uintptr_t)req,
		.rsp_ptr = (uintptr_t)rsp,
	};

	memset(rsp, 0, rsp_size);
	if (ioctl(fd, QCOM_QSEECOM_IOC_SEND, &s) < 0)
		return -errno;
	return km_get32(rsp) ? -EREMOTEIO : 0;
}

/* Hands the application keymaster64's token key, so it can check the token
 * the broker signs with that key. This keymaster64 only hands the key out
 * after the version handshake the stock HAL runs first; the reply carries
 * the key's offset at +4 and its length at +8. */
static int install_token_key(struct fpc_tac *tac)
{
	static const uint32_t get_version[] = { KM_CMD_GET_VERSION };
	static const uint32_t set_version[] = { KM_CMD_SET_VERSION, 4, 5, 4, 5, 0 };
	static const uint32_t get_key[16] = { KM_CMD_AUTH_TOKEN_KEY, KM_AUTH_TYPE_FP };
	struct qcom_qseecom_lookup lk = { .name = KM_APP_NAME };
	uint8_t rsp[1024];
	size_t rsp_len = tac->protocol == FPC_PROTOCOL_1264 ? 960 : sizeof(rsp);
	uint32_t off, len;
	int fd, ret;

	fd = open("/dev/qseecom_app", O_RDWR | O_CLOEXEC);
	if (fd < 0)
		return -errno;
	ret = ioctl(fd, QCOM_QSEECOM_IOC_LOOKUP, &lk) ? -errno : lk.app_id ? 0 : -ENOENT;
	if (!ret && tac->protocol != FPC_PROTOCOL_1264)
		ret = km_send(fd, lk.app_id, get_version, sizeof(get_version), rsp, sizeof(rsp));
	if (!ret && tac->protocol != FPC_PROTOCOL_1264)
		ret = km_send(fd, lk.app_id, set_version, sizeof(set_version), rsp, sizeof(rsp));
	if (!ret)
		ret = km_send(fd, lk.app_id, get_key,
			      tac->protocol == FPC_PROTOCOL_1264 ? sizeof(get_key) : 8,
			      rsp, rsp_len);
	close(fd);
	if (!ret) {
		off = km_get32(rsp + 4);
		len = km_get32(rsp + 8);
		if (off < 12 || !len || len > KM_KEY_MAX || off > rsp_len ||
		    len > rsp_len - off)
			ret = -EBADMSG;
		else
			ret = fpc_token_key(tac, rsp + off, len);
	}
	explicit_bzero(rsp, sizeof(rsp));
	return ret;
}

static int enroll(struct fpc_tac *tac, FILE *records, struct result *result,
		  const char *storage)
{
	uint32_t ids[FPC_TEMPLATE_LIMIT], old[FPC_TEMPLATE_LIMIT];
	size_t count = 0, accepted = 0, total = 0;
	uint64_t challenge;
	uint8_t token[FPC_AUTH_TOKEN_SIZE] = {0};
	uint32_t remaining = 0;
	int status, ret = -1;
	bool committed = false;

	if (fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, &count) || count >= FPC_TEMPLATE_LIMIT)
		return -1;
	memcpy(old, ids, sizeof(old));

	if (fpc_challenge(tac, &challenge)) {
		fprintf(stderr, "fpc-worker: the application refused a challenge\n");
		return -1;
	}
	/* The token comes from Denial's broker, which checks the user's PIN
	 * with the phone's PIN provider: no finger is added without it. */
	status = worker_authorize(NULL, challenge, token);
	if (status) {
		fprintf(stderr, "fpc-worker: no enrollment token (%s)\n",
			strerror(-status));
		return -1;
	}
	status = tac->protocol == FPC_PROTOCOL_1264 ? 0 : install_token_key(tac);
	if (status) {
		explicit_bzero(token, sizeof(token));
		fprintf(stderr, "fpc-worker: token key: %s\n", strerror(-status));
		return -1;
	}
	status = fpc_token(tac, token, sizeof(token));
	if (status) {
		explicit_bzero(token, sizeof(token));
		fprintf(stderr, "fpc-worker: the application refused the token\n");
		return -1;
	}
	if (fpc_begin(tac)) {
		explicit_bzero(token, sizeof(token));
		return -1;
	}

	if (record(records, "UFW1 prepared\n"))
		goto cleanup;
	for (int attempts = 0; attempts < 100 && !worker_stopping; attempts++) {
		uint32_t quality = 0, code;
		int capture;

		if (expect("capture", FPC_TOUCH_TIMEOUT))
			goto cleanup;
		if (fpc_wait_finger(tac, FPC_CAPTURE_TIMEOUT))
			capture = -1;
		else
			capture = fpc_capture_retry(tac, &quality);
		fprintf(stderr, "fpc-worker: capture status %d\n", capture);
		if (record(records, "UFW1 captured\n"))
			goto cleanup;
		code = 3;
		if (capture == 0) {
			status = fpc_enrol(tac, &remaining);
			if (status < 0)
				goto cleanup;
			if (remaining > 100)
				goto cleanup;
			code = (uint32_t)fpc_enrol_sample_code(tac, status, remaining);
			if (code == 0 && !total)
				total = remaining + ++accepted;
			if (status == 0)
				remaining = 0;
			else if (!remaining)
				remaining = 1;
		} else {
			remaining = remaining ? remaining : 1;
		}
		if (record(records, "UFW1 sample %u %u 0 %u\n", code, remaining, total) ||
		    expect("finish", FPC_TOUCH_TIMEOUT))
			goto cleanup;
		/* Never enrol again after a complete one: end at once. */
		if (!code && !remaining) {
			int er;

			/* fpcliu checks the same enrollment token again at commit. */
			if (tac->protocol == FPC_PROTOCOL_1264 &&
			    fpc_token(tac, token, sizeof(token)))
				goto cleanup;
			er = fpc_end(tac, NULL);
			if (worker_stopping || er)
				goto cleanup;
			committed = true;
			{
				size_t after = 0;
				int lr = fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, &after);
				if (lr || after != count + 1)
					goto cleanup;
				/* The new template is the one that was not there
				 * before: this TA's end response does not carry
				 * the identifier where the list does. */
				for (size_t i = 0; i < after; i++) {
					bool known = false;

					for (size_t j = 0; j < count; j++)
						known |= ids[i] == old[j];
					if (!known) {
						result->identifier = ids[i];
						break;
					}
				}
			}
			/* A finger that is not stored is gone after a reboot:
			 * take it out again and fail, as a delete does. */
			if (db_store(tac, storage)) {
				fprintf(stderr,
					"fpc-worker: the database store failed\n");
				if (result->identifier)
					fpc_delete(tac, result->identifier);
				goto cleanup;
			}
			result->code = 0;
			ret = 0;
			break;
		}
		/* The helper gates its next "capture" on the contact withdrawing,
		 * which a rear sensor never reports, so wait for the lift here. */
		if (remaining && fpc_wait_for_lift(tac))
			goto cleanup;
		if (record(records, "UFW1 idle\n"))
			goto cleanup;
	}
cleanup:
	explicit_bzero(token, sizeof(token));
	if (!committed)
		fpc_end(tac, NULL);
	(void)old;
	return worker_stopping ? -1 : ret;
}

/* Whether the helper has written a control line, without waiting. */
static bool control_ready(void)
{
	struct pollfd fd = {.fd = STDIN_FILENO, .events = POLLIN};

	return poll(&fd, 1, 0) > 0;
}

/* Contact=sensor: the worker finds the finger itself. It reports standby,
 * sleeps the sensor on the helper's "suspend" until "resume", and reports
 * "down" on a touch that a trial capture confirms; the helper then asks
 * for the capture. A press during
 * the "down" handshake cannot be suspended: that answers suspend-busy. */
static int wait_down(struct fpc_tac *tac, FILE *records)
{
	char line[16] = "";

	if (record(records, "UFW1 standby\n"))
		return -1;
	while (!worker_stopping) {
		int ret = fpc_arm(tac);

		/* The application answers busy now and then: try again. */
		if (ret == -EIO) {
			usleep(50 * 1000);
			continue;
		}
		if (ret) {
			fprintf(stderr, "fpc-worker: arm: %d\n", ret);
			return -1;
		}
		for (;;) {
			if (worker_stopping)
				return -1;
			if (control_ready()) {
				if (worker_control(line, 100) || strcmp(line, "suspend")) {
					fprintf(stderr, "fpc-worker: standby control '%s'\n", line);
					return -1;
				}
				fprintf(stderr, "fpc-worker: suspended\n");
				fpc_sleep(tac);
				if (record(records, "UFW1 suspended\n"))
					return -1;
				do {
					if (worker_control(line, INT_MAX))
						return -1;
					fprintf(stderr, "fpc-worker: control '%s'\n", line);
				} while (strcmp(line, "resume"));
				if (record(records, "UFW1 resumed\n"))
					return -1;
				break; /* re-arm */
			}
			ret = fpc_wait_irq(tac, 250);
			if (ret == -ETIMEDOUT)
				continue;
			if (ret) {
				fprintf(stderr, "fpc-worker: irq wait: %d\n", ret);
				return -1;
			}
			/* FPC1020 needs a trial capture to reject empty IRQs.
			 * FPC1264 clears its arm pulse in fpc_arm(). */
			ret = tac->protocol == FPC_PROTOCOL_1264 ? 0 : fpc_capture(tac, NULL);
			if (ret == 1)
				break;
			if (ret < 0)
				return ret;
			fprintf(stderr, "fpc-worker: finger down (%d)\n", ret);
			if (record(records, "UFW1 down\n"))
				return -1;
			for (;;) {
				if (worker_control(line, FPC_CAPTURE_TIMEOUT)) {
					fprintf(stderr, "fpc-worker: no capture request\n");
					return -1;
				}
				if (!strcmp(line, "capture"))
					return 0;
				if (strcmp(line, "suspend") ||
				    record(records, "UFW1 suspend-busy\n"))
					return -1;
			}
		}
	}
	return -1;
}

static int verify(struct fpc_tac *tac, FILE *records, struct result *result,
		  const char *storage)
{
	int ret = -1;

	if (tac->protocol == FPC_PROTOCOL_1264 && fpc1264_verify_begin(tac))
		goto cleanup;
	if (wait_down(tac, records))
		goto cleanup;
	{
		uint32_t quality = 0, id = 0;
		int capture, status;
		bool listed = false, imaged = false;

		/* The first image is often of a finger still landing: one that
		 * does not match is taken again while the finger stays. */
		for (int attempt = 0; attempt < 2 && !listed; attempt++) {
			if (attempt) {
				/* A lifted finger answers 1 at once: no retrying. */
				usleep(100 * 1000);
				for (int t = 0; t < 3; t++) {
					capture = fpc_capture(tac, &quality);
					if (capture != 3)
						break;
					usleep(50 * 1000);
				}
				fpc_sleep(tac);
			} else {
				capture = fpc_capture_retry(tac, &quality);
			}
			fprintf(stderr, "fpc-worker: capture status %d\n", capture);
			if (capture)
				break;
			imaged = true;
			{
				uint32_t ids[FPC_TEMPLATE_LIMIT];
				size_t count = 0;

				/* A match only counts for an identifier the
				 * application lists: a reply the worker misreads
				 * must not unlock. */
				id = 0;
				status = fpc_identify(tac, &id);
				if (!status && id &&
				    !fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, &count))
					for (size_t i = 0; i < count; i++)
						listed |= ids[i] == id;
			}
		}
		if (record(records, "UFW1 captured\n"))
			goto cleanup;
		if (tac->db_dirty && db_store(tac, storage))
			goto cleanup;
		if (imaged) {
			result->code = listed ? 0 : 1;
			result->identifier = listed ? id : 0;
		} else {
			result->code = 3;
		}
	}
	if (record(records, "UFW1 sample %u 0 %u 0\n", result->code, result->identifier) ||
	    expect("finish", FPC_CAPTURE_TIMEOUT))
		goto cleanup;
	ret = 0;
cleanup:
	return worker_stopping ? -1 : ret;
}

/* An enrollment session opens and aborts; no image, no template. */
static int check_enroll(struct fpc_tac *tac)
{
	if (fpc_begin(tac))
		return -1;
	return fpc_end(tac, NULL) ? -1 : 0;
}

static int list_templates(struct fpc_tac *tac, uint32_t *ids, size_t *count)
{
	return fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, count);
}

static int delete_template(struct fpc_tac *tac, uint32_t identifier, const char *storage)
{
	uint32_t ids[FPC_TEMPLATE_LIMIT];
	size_t count = 0, after = 0;

	if (fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, &count))
		return -1;
	{
		bool listed = false;
		size_t i;

		for (i = 0; i < count; i++)
			listed |= ids[i] == identifier;
		/* Already gone (a template that was never stored, or one an
		 * earlier delete removed): nothing left to remove. */
		if (!listed)
			return 0;
	}
	if (fpc_delete(tac, identifier))
		return -1;
	if (fpc_list(tac, ids, FPC_TEMPLATE_LIMIT, &after) || after + 1 != count)
		return -1;
	/* The stored copy is what the application reloads after a reboot:
	 * without this the deleted template comes back. */
	if (db_store(tac, storage)) {
		fprintf(stderr, "fpc-worker: the database store failed\n");
		return -1;
	}
	return 0;
}

int main(int argc, char **argv)
{
	bool deleting = argc == 4 && !strcmp(argv[1], "delete");
	const char *operation;
	char storage[256] = FPC_STORAGE_DEFAULT;
	FILE *records;
	struct fpc_tac tac = {.fd = -1};
	struct fpc_files files = {.fd = -1};
	struct result result = {0};
	uint32_t identifier = 0;
	int fd, status = 1;

	if (geteuid() || (argc != 3 && !deleting))
		return 2;
	operation = argv[1];
	if (!valid_operation(operation) && !deleting)
		return 2;
	if (deleting) {
		char *end;

		errno = 0;
		identifier = (uint32_t)strtoul(argv[3], &end, 10);
		if (errno || *end || !identifier || argv[3][0] == '0')
			return 2;
	}
	if (prctl(PR_SET_DUMPABLE, 0))
		return 2;
	conf_get(FPC_CONFIG, "Storage", "Directory", storage, sizeof(storage));
	fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0)
		return 2;
	records = fdopen(fd, "w");
	if (!records) {
		close(fd);
		return 2;
	}
	signal(SIGPIPE, SIG_IGN);
	{
		struct sigaction stop = {.sa_handler = stop_worker};

		sigemptyset(&stop.sa_mask);
		sigaction(SIGTERM, &stop, NULL);
		sigaction(SIGINT, &stop, NULL);
		sigaction(SIGHUP, &stop, NULL);
	}

	if (fpc_detect_protocol(FPC_DRIVER_DIR, &tac.protocol)) {
		fclose(records);
		return 1;
	}

	/* Discovery needs the bound driver and its node, no power and no app. */
	if (!strcmp(operation, "probe") || !strcmp(operation, "open")) {
		status = fpc_present(FPC_DRIVER_DIR, FPC_NODE) ? 1 : 0;
		if (!status && record(records, "UFF1 result 0 0\n"))
			status = 1;
		if (fclose(records))
			status = 1;
		return status;
	}

	if (fpc_tac_open(&tac, FPC_NODE)) {
		fprintf(stderr, "fpc-worker: %s: %s\n", FPC_NODE, strerror(errno));
		goto out;
	}
	/* The file service serves every database access the application makes. */
	if (fpc_files_start(&files, FPC_LISTEN_NODE, storage, &worker_stopping)) {
		fprintf(stderr, "fpc-worker: %s: %s\n", FPC_LISTEN_NODE, strerror(errno));
		goto out;
	}

	/* A verification reports standby once the sensor and database are up:
	 * with Contact=sensor, wait_down() then finds the finger itself. */
	if (sensor_up(&tac)) {
		fprintf(stderr, "fpc-worker: the sensor did not initialise\n");
		goto out;
	}
	if (tac.protocol == FPC_PROTOCOL_1264 &&
	    (fpc_tac_command(&tac, FPC_GROUP_BIOMETRIC, 0, NULL, 0, NULL, 0) ||
	     install_token_key(&tac) || fpc_set_active_set(&tac, FPC_ACTIVE_SET))) {
		fprintf(stderr, "fpc-worker: the biometric subsystem did not initialise\n");
		goto out;
	}
	/* The stock HAL leaves the sensor in its deep sleep after the init and
	 * lets the arm command wake it into touch detection. */
	fpc_sleep(&tac);

	/* Restore the stored database before anything reads or writes
	 * templates: a reloaded trusted application starts with none. */
	if (deleting || !strcmp(operation, "enroll") ||
	    !strcmp(operation, "verify") || !strcmp(operation, "list")) {
		if (db_open(&tac, storage)) {
			fprintf(stderr, "fpc-worker: the database did not load\n");
			goto out;
		}
	}

	if (!strcmp(operation, "enroll"))
		status = enroll(&tac, records, &result, storage);
	else if (!strcmp(operation, "verify"))
		status = verify(&tac, records, &result, storage);
	else if (!strcmp(operation, "check-enroll"))
		status = check_enroll(&tac);
	else if (deleting)
		status = delete_template(&tac, identifier, storage);
	else if (!strcmp(operation, "list"))
		status = 0;

	if (worker_stopping)
		status = -1;
	/* The helper confirms the native cleanup ("cleaned") before it accepts
	 * the final result, so drop the sensor and announce that first. */
	fpc_reset(&tac, 1);
	if ((!strcmp(operation, "enroll") || !strcmp(operation, "verify")) &&
	    record(records, "UFW1 cleaned\n"))
		status = -1;
	/* Metadata while the application still holds its database. */
	if (!status) {
		if (!strcmp(operation, "list")) {
			uint32_t ids[FPC_TEMPLATE_LIMIT];
			size_t count = 0, i;

			if (list_templates(&tac, ids, &count)) {
				fprintf(stderr, "fpc-worker: the template list failed\n");
				status = -1;
			}
			for (i = 0; !status && i < count; i++)
				if (record(records, "UFF1 item %u\n", ids[i]))
					status = -1;
		}
		if (!status && record(records, "UFF1 result %u %u\n",
				      result.code, result.identifier))
			status = -1;
	}
out:
	fpc_files_stop(&files);
	fpc_tac_close(&tac);
	if (fclose(records))
		status = 1;
	return status ? 1 : 0;
}
