// SPDX-License-Identifier: LGPL-2.1-or-later
/* Host tests for the enroll-broker client against a fake broker. Run:
 * cc -Wall -Wextra -Werror -o /tmp/test-auth test-authorization.c
 *   -Dworker_stopping=fake_stop && /tmp/test-auth */
#define _GNU_SOURCE
#include <assert.h>
#include <signal.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

volatile sig_atomic_t fake_stop;
#define worker_stopping fake_stop

#pragma GCC diagnostic ignored "-Wunused-function"
#define main fpc_authorization_main
#include "fpc-authorization.h"
#undef main

static void serve_broker(int cfd, uint64_t challenge, const uint8_t *token, int fail_status)
{
	uint8_t request[24], reply[16] = "NXER1";
	ssize_t n;

	n = read(cfd, request, sizeof(request));
	assert(n == (ssize_t)sizeof(request));
	assert(!memcmp(request, "NXEA1", 5));
	{
		uint64_t got;
		uint32_t uid;

		memcpy(&got, request + 8, 8);
		memcpy(&uid, request + 16, 4);
		assert(got == challenge);
		assert(uid == FPC_AUTH_GROUP);
	}
	memcpy(reply + 8, &(int32_t){fail_status}, 4);
	(void)write(cfd, reply, sizeof(reply));
	if (!fail_status)
		(void)write(cfd, token, FPC_AUTH_TOKEN_SIZE);
	(void)n;
	close(cfd);
}

int main(void)
{
	int pair[2];
	uint8_t token[FPC_AUTH_TOKEN_SIZE];
	uint8_t expect[FPC_AUTH_TOKEN_SIZE];
	uint64_t challenge = 0x806371e083b3800cULL;
	unsigned i;

	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
	for (i = 0; i < FPC_AUTH_TOKEN_SIZE; i++)
		expect[i] = (uint8_t)(i * 7 + 1);
	if (fork() == 0) {
		close(pair[0]);
		serve_broker(pair[1], challenge, expect, 0);
		_exit(0);
	}
	close(pair[1]);
	/* The client is pointed at the fake broker through a bound socket only
	 * in production; here we exercise the exchange directly. */
	assert(fpc_authorization_exchange(pair[0], challenge, token) == 0);
	assert(!memcmp(token, expect, sizeof(token)));
	close(pair[0]);

	/* A refused enrollment is an error and the token is wiped. */
	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
	if (fork() == 0) {
		close(pair[0]);
		serve_broker(pair[1], challenge, expect, -1);
		_exit(0);
	}
	close(pair[1]);
	assert(fpc_authorization_exchange(pair[0], challenge, token) == -1);
	for (i = 0; i < FPC_AUTH_TOKEN_SIZE; i++)
		assert(!token[i]);
	close(pair[0]);

	printf("test-authorization: OK\n");
	return 0;
}
