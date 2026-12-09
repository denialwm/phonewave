// SPDX-License-Identifier: GPL-2.0-only
// Contact child for the fingerprint helper on a phone whose sensor needs no
// presentation and no touchscreen, such as a rear-mounted one: the worker
// waits for the sensor's own interrupt. It answers the helper's DFP1
// handshake without opening any input device.
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static volatile sig_atomic_t interrupted;
static bool ready, suspended;

static void signal_stop(int signal_number) { (void)signal_number; interrupted = 1; }

/* 1 when finished cleanly, 0 to go on, -1 for a command out of turn. */
static int control_command(const char *command)
{
	if (!strcmp(command, "suspend")) {
		if (suspended) puts("DFP1 suspend-busy");
		else { suspended = true; puts("DFP1 suspended"); }
	} else if (!strcmp(command, "resume") && suspended) {
		suspended = false;
		puts("DFP1 resumed");
	} else if (!strcmp(command, "present") && !ready && !suspended) {
		/* Nothing to light: the sensor is ready as soon as the finger is. */
		ready = true;
		puts("DFP1 ready 1");
	} else if (!strcmp(command, "finish") && ready) {
		puts("DFP1 stopped 1 0");
		return 1;
	} else return -1;
	return 0;
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	signal(SIGINT, signal_stop); signal(SIGTERM, signal_stop); signal(SIGHUP, signal_stop);
	signal(SIGPIPE, SIG_IGN);
	if (geteuid() != 0) return 2;
	puts("DFP1 waiting");
	/* Rear-mounted: nothing is lit and the screen state is irrelevant, so the
	 * "screen down" precondition the helper waits for holds immediately. */
	puts("DFP1 down 1");
	char buffer[32];
	size_t length = 0;
	int status = 2;
	while (!interrupted) {
		struct pollfd fds[1] = {
			{.fd = STDIN_FILENO, .events = POLLIN},
		};
		int count = poll(fds, 1, -1);
		if (count < 0 && errno != EINTR) break;
		if (count <= 0) continue;
		if (fds[0].revents & (POLLHUP | POLLNVAL)) break;
		if (fds[0].revents & POLLIN) {
			ssize_t n = read(STDIN_FILENO, buffer + length, sizeof(buffer) - 1 - length);
			if (n <= 0) break;
			length += (size_t)n;
			buffer[length] = 0;
			char *newline;
			int answer = 0;
			while (!answer && (newline = memchr(buffer, '\n', length))) {
				*newline = 0;
				answer = control_command(buffer);
				size_t used = (size_t)(newline - buffer) + 1;
				memmove(buffer, buffer + used, length - used);
				length -= used;
			}
			if (answer == 1) { status = 0; break; }
			if (answer < 0 || length == sizeof(buffer) - 1) break;
		}
	}
	return status;
}
