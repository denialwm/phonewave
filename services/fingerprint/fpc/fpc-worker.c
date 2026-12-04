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
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

#include "fpc-present.h"

#define FPC_DRIVER_DIR "/sys/bus/platform/drivers/fpc-qsee"
#define FPC_NODE "/dev/fpc_qsee"

static volatile sig_atomic_t worker_stopping;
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

int main(int argc, char **argv)
{
	bool deleting = argc == 4 && !strcmp(argv[1], "delete");
	const char *operation;
	FILE *records;
	int fd, status = 1;

	if (geteuid() || (argc != 3 && !deleting))
		return 2;
	operation = argv[1];
	if (!valid_operation(operation) && !deleting)
		return 2;
	if (deleting) {
		char *end;
		unsigned long value;

		errno = 0;
		value = strtoul(argv[3], &end, 10);
		if (errno || *end || !value || value > 0xffffffffUL || argv[3][0] == '0')
			return 2;
	}
	if (prctl(PR_SET_DUMPABLE, 0))
		return 2;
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

	if (!strcmp(operation, "probe") || !strcmp(operation, "open")) {
		status = fpc_present(FPC_DRIVER_DIR, FPC_NODE) ? 1 : 0;
		if (!status && record(records, "UFF1 result 0 0\n"))
			status = 1;
		if (fclose(records))
			status = 1;
		return status;
	}

	fprintf(stderr, "fpc-worker: %s is not implemented\n", operation);
	if (fclose(records))
		status = 1;
	return status;
}
