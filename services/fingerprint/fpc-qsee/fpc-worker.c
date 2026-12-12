// SPDX-License-Identifier: LGPL-2.1-or-later
/* FPC1020 worker behind the shared fingerprint helper: UFF1 and UFW1 records
 * on the duplicated stdout, commands on stdin. The kernel driver owns the
 * trusted application (/dev/fpc_qsee) and its file-service callbacks
 * (/dev/fpc_qsee_listener); this worker is the only client of both.
 *
 * The sensor is driven by the signed trusted application: reset, interrupt
 * and one command page at a time from here, everything else in the secure
 * world. Only metadata leaves this process; diagnostics go to stderr.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <unistd.h>

#include <linux/fpc_qsee.h>

#include "fpc-present.h"
#include "fpc-tac.h"
#include "fpc-files.h"
#include "fpc-templates.h"
#include "fpc-authorization.h"

#define FPC_DRIVER_DIR "/sys/bus/platform/drivers/fpc-qsee"
#define FPC_NODE "/dev/fpc_qsee"
#define FPC_LISTEN_NODE "/dev/fpc_qsee_listener"
#define FPC_STORAGE_DEFAULT "/var/lib/phonewave-fingerprint/fpc"
/* The phone's one user: the stock HAL's active group 0 (Android user 0,
 * whose database lives under /data/vendor_de/0). */
#define FPC_ACTIVE_SET 0
#define FPC_CAPTURE_TIMEOUT 15000
#define FPC_TOUCH_TIMEOUT 120000
#define FPC_ACTIVATE_TIMEOUT 86400000

volatile sig_atomic_t worker_stopping;
static void stop_worker(int signal_number) { (void)signal_number; worker_stopping = 1; }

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

/* key=value under [group] from the helper's sensor.conf. */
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

	/* The application keeps its template database in its secure storage;
	 * loading the host copy is what restores it after the trusted
	 * application reloads (a reboot, or a driver rebind).  With no stored
	 * copy, ask it for a fresh empty database; a load that finds nothing
	 * would otherwise leave it with no database at all. */
	snprintf(path, sizeof(path), "%s%s", storage, FPC_DB_PATH);
	if (stat(path, &st) || !S_ISREG(st.st_mode))
		return fpc_load_empty(tac) || fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;

	ret = fpc_db_load(tac, FPC_DB_PATH);
	if (!ret)
		return fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;
	if (ret < 0) {
		/* A stored copy the application refuses must not wedge every
		 * later operation: keep it for inspection and start over with
		 * an empty database. */
		snprintf(aside, sizeof(aside), "%s.unreadable.%ld", path, (long)getpid());
		fprintf(stderr, "fpc-worker: stored database %s refused (%d), moved to %s\n",
			path, ret, rename(path, aside) ? "(rename failed)" : aside);
	}
	return fpc_load_empty(tac) || fpc_set_active_set(tac, FPC_ACTIVE_SET) ? -1 : 0;
}


/* The HAL captures up to four times per touch; a lifted finger returns 1. */
/* A rear sensor has no touch contact to withdraw, unlike the presentation
 * and touch contacts, so each enrollment sample must be a fresh press: keep
 * imaging until the finger has lifted (capture reports 1 when it has). */
static int fpc_wait_for_lift(struct fpc_tac *tac)
{
	uint32_t quality = 0;
	unsigned i;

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
	for (i = 0; i < 12; i++) {
		capture = fpc_capture(tac, quality);
		if (capture == 0)
			break;
		usleep(150 * 1000);
	}
	return capture;
}

struct result {
	uint32_t code, identifier;
};

static int enroll(struct fpc_tac *tac, FILE *records, struct result *result)
{
	uint32_t ids[FPC_TEMPLATE_LIMIT], old[FPC_TEMPLATE_LIMIT];
	size_t count = 0, accepted = 0, total = 0;
	uint64_t challenge;
	uint8_t token[FPC_AUTH_TOKEN_SIZE];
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
	status = fpc_worker_authorize(challenge, token);
	if (status == 0) {
		if (fpc_token(tac, token, sizeof(token))) {
			fprintf(stderr, "fpc-worker: the application refused the token\n");
			return -1;
		}
	} else {
		/* No broker: let the application decide. Some builds commit a
		 * template without a token; the end enrol reports it. */
		fprintf(stderr, "fpc-worker: enrolling without a token (%s)\n",
			strerror(-status));
	}
	if (fpc_begin(tac))
		return -1;

	if (record(records, "UFW1 prepared\n"))
		goto cleanup;
	for (int attempts = 0; attempts < 100 && !worker_stopping; attempts++) {
		uint32_t quality = 0, code;
		int capture;

		if (expect("capture", FPC_TOUCH_TIMEOUT))
			goto cleanup;
		if (fpc_arm(tac) || fpc_wait_irq(tac, FPC_CAPTURE_TIMEOUT))
			capture = -1;
		else
			capture = fpc_capture_retry(tac, &quality);
		fprintf(stderr, "fpc-worker: capture status %d quality %u\n",
			capture, quality);
		if (record(records, "UFW1 captured\n"))
			goto cleanup;
		code = 3;
		if (capture == 0) {
			status = fpc_enrol(tac, &remaining);
			if (status < 0)
				goto cleanup;
			code = (uint32_t)fpc_sample_code(status);
			if (code == 0 && !total)
				total = remaining + ++accepted;
			if (status == 0)
				remaining = 0;
		} else {
			remaining = remaining ? remaining : 1;
		}
		if (record(records, "UFW1 sample %u %u 0 %u\n", code, remaining, total) ||
		    expect("finish", FPC_TOUCH_TIMEOUT))
			goto cleanup;
		/* Never enrol again after a complete one: end at once. */
		if (!code && !remaining) {
			int er = fpc_end(tac, NULL);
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
			if (fpc_db_store(tac, FPC_DB_PATH))
				/* The template is live in the TA; the file write
				 * only matters across a reboot. */
				fprintf(stderr,
					"fpc-worker: the database store failed\n");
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
	if (!committed)
		fpc_end(tac, NULL);
	(void)old;
	return worker_stopping ? -1 : ret;
}

static int verify(struct fpc_tac *tac, FILE *records, struct result *result)
{
	int ret = -1;

	if (record(records, "UFW1 prepared\n") || expect("capture", FPC_CAPTURE_TIMEOUT))
		goto cleanup;
	{
		uint32_t quality = 0, id = 0;
		int capture, status;

		if (fpc_arm(tac) || fpc_wait_irq(tac, FPC_CAPTURE_TIMEOUT))
			capture = -1;
		else
			capture = fpc_capture_retry(tac, &quality);
		fprintf(stderr, "fpc-worker: capture status %d quality %u\n",
			capture, quality);
		if (record(records, "UFW1 captured\n"))
			goto cleanup;
		if (capture == 0) {
			status = fpc_identify(tac, &id);
			result->code = status || !id ? 1 : 0;
			result->identifier = id;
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

static int delete_template(struct fpc_tac *tac, uint32_t identifier)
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
	if (fpc_db_store(tac, FPC_DB_PATH)) {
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
	char conf[4096];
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
	snprintf(conf, sizeof(conf), "%s", argv[2]);
	conf_get(conf, "Storage", "Directory", storage, sizeof(storage));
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

	if (!strcmp(operation, "verify")) {
		if (record(records, "UFW1 standby\n") ||
		    expect("activate", FPC_ACTIVATE_TIMEOUT))
			goto out;
	}
	if (sensor_up(&tac)) {
		fprintf(stderr, "fpc-worker: the sensor did not initialise\n");
		goto out;
	}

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
		status = enroll(&tac, records, &result);
	else if (!strcmp(operation, "verify"))
		status = verify(&tac, records, &result);
	else if (!strcmp(operation, "check-enroll"))
		status = check_enroll(&tac);
	else if (deleting)
		status = delete_template(&tac, identifier);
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
