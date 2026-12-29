// SPDX-License-Identifier: LGPL-2.1-or-later
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <assert.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>

/* Synthetic authorization for host tests only. */
#define GOODIX_AUTHORIZATION_H
static int authorization_error;
static int worker_authorize(void *opaque, uint64_t challenge, uint8_t token[69])
{
	(void)opaque;
	assert(challenge == 123);
	memset(token, 0, 69);
	return authorization_error;
}

#define main fpc_worker_main
#include "fpc-worker.c"
#undef main
#include "test-mock.h"

static void input_lines(const char *lines)
{
	int pipefd[2];

	assert(pipe(pipefd) == 0);
	assert(write(pipefd[1], lines, strlen(lines)) == (ssize_t)strlen(lines));
	close(pipefd[1]);
	assert(dup2(pipefd[0], STDIN_FILENO) == STDIN_FILENO);
	close(pipefd[0]);
}

static void list_call(uint32_t count)
{
	struct mock_call *call = mock_command(FPC_PROTOCOL_1264, 11, 8, 8,
					      &(uint32_t){5}, 4, 0);

	put32(call->reply + 8, count);
	put32(call->reply + 12, 42);
}

static void authorize_call(void)
{
	struct mock_call *call;

	list_call(0);
	call = mock_command(FPC_PROTOCOL_1264, 3, 2, 12, NULL, 0, 0);
	memcpy(call->reply + 8, &(uint64_t){123}, 8);
}

static void token_call(void)
{
	uint8_t token[73] = {0};

	put32(token, 69);
	mock_command(FPC_PROTOCOL_1264, 3, 3, 12, token, sizeof(token), 0);
}

static void capture_call(void)
{
	mock_irq(0, 0);
	mock_command(FPC_PROTOCOL_1264, 10, 3, 12, NULL, 0, 0);
	mock_irq(0, 0);
	mock_irq(1000, 1);
	mock_command(FPC_PROTOCOL_1264, 10, 4, 8, &(uint32_t){1}, 4, 0);
	mock_command(FPC_PROTOCOL_1264, 10, 5, 12, NULL, 0, 0);
}

static void test_enroll(void)
{
	char storage[] = "/tmp/fpc1264-enroll-XXXXXX", path[256];
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	struct result result = {0};
	struct mock_call *call;
	FILE *records = tmpfile();
	uint32_t init[] = {0, 17};
	char output[1024] = {0};

	assert(mkdtemp(storage) && records);
	authorize_call();
	token_call();
	mock_command(tac.protocol, 11, 1, 8, NULL, 0, 0);
	capture_call();
	call = mock_command(tac.protocol, 11, 2, 8, NULL, 0, 0);
	put32(call->reply + 8, 0);
	/* The original enrollment token is sent again before end-enrol. */
	token_call();
	mock_command(tac.protocol, 11, 3, 8, NULL, 0, 0);
	list_call(1);
	call = mock_command(tac.protocol, 4, 6, 12, NULL, 0, 0);
	put32(call->reply + 12, 17);
	mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), 0);
	call = mock_command(tac.protocol, 4, 16, 12, &(uint32_t){17}, 4, 0);
	memset(call->reply + 16, 0x5a, 17);
	mock_command(tac.protocol, 4, 15, 12, NULL, 0, 0);
	input_lines("capture\nfinish\n");
	assert(enroll(&tac, records, &result, storage) == 0);
	assert(result.code == 0 && result.identifier == 42);
	mock_done();
	rewind(records);
	assert(fread(output, 1, sizeof(output) - 1, records) > 0);
	assert(!strcmp(output, "UFW1 prepared\nUFW1 captured\nUFW1 sample 0 0 0 1\n"));
	fclose(records);
	snprintf(path, sizeof(path), "%s/user_0.db", storage);
	unlink(path);
	rmdir(storage);
}

static void test_enroll_denied(void)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	struct result result = {0};
	FILE *records = tmpfile();

	assert(records);
	authorization_error = -ENOKEY;
	authorize_call();
	assert(enroll(&tac, records, &result, "/unused") != 0);
	assert(ftell(records) == 0 && !result.identifier);
	mock_done();
	authorization_error = 0;
	fclose(records);
}

static void test_enroll_cancel(void)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	struct result result = {0};
	FILE *records = tmpfile();

	assert(records);
	authorize_call();
	token_call();
	mock_command(tac.protocol, 11, 1, 8, NULL, 0, 0);
	mock_command(tac.protocol, 11, 3, 8, NULL, 0, 0);
	input_lines("cancel\n");
	assert(enroll(&tac, records, &result, "/unused") != 0);
	assert(!result.identifier);
	mock_done();
	fclose(records);
}

struct verify_control {
	int fd;
	unsigned code, id;
};

static void *verify_control(void *opaque)
{
	struct verify_control *control = opaque;
	char line[128];
	size_t length = 0;
	bool down = false;

	for (;;) {
		char byte;

		assert(read(control->fd, &byte, 1) == 1);
		assert(length < sizeof(line) - 1);
		line[length++] = byte;
		if (byte != '\n')
			continue;
		line[length] = 0;
		length = 0;
		if (!strcmp(line, "UFW1 down\n")) {
			down = true;
			assert(write(control->fd, "capture\n", 8) == 8);
		} else if (!strncmp(line, "UFW1 sample ", 12)) {
			char expected[128];

			snprintf(expected, sizeof(expected), "UFW1 sample %u 0 %u 0\n",
				 control->code, control->id);
			assert(down && !strcmp(line, expected));
			assert(write(control->fd, "finish\n", 7) == 7);
			return NULL;
		}
	}
}

static void test_verify(unsigned failure)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	struct result result = {0};
	struct mock_call *call;
	struct verify_control control = {.code = failure ? 1 : 0, .id = failure ? 0 : 42};
	int sockets[2];
	pthread_t thread;
	FILE *records;

	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0);
	assert(dup2(sockets[0], STDIN_FILENO) == STDIN_FILENO);
	records = fdopen(sockets[0], "w");
	assert(records);
	control.fd = sockets[1];
	call = mock_command(tac.protocol, 3, 1, 8, &(uint64_t){0}, 8, 0);
	call->generated_challenge = true;
	mock_irq(0, 0);
	mock_command(tac.protocol, 10, 3, 12, NULL, 0, 0);
	mock_irq(0, 0);
	mock_irq(250, 1);
	mock_command(tac.protocol, 10, 4, 8, &(uint32_t){1}, 4, 0);
	mock_command(tac.protocol, 10, 5, 12, NULL, 0, 0);
	call = mock_command(tac.protocol, 11, 4, 8, NULL, 0, 0);
	put32(call->reply + 8, failure == 2 ? 55 : 42);
	call = mock_command(tac.protocol, 3, 4, 12, &(uint32_t){69}, 4, 0);
	call->reply[16] = 0;
	call->authentication_reply = failure != 1;
	if (failure != 1) {
		call = mock_command(tac.protocol, 11, 5, 12, NULL, 0, 0);
		put32(call->reply + 8, 0);
		list_call(1);
	}
	if (failure) {
		mock_command(tac.protocol, 10, 4, 8, &(uint32_t){1}, 4, 1);
		mock_command(tac.protocol, 10, 5, 12, NULL, 0, 0);
	}
	assert(pthread_create(&thread, NULL, verify_control, &control) == 0);
	assert(verify(&tac, records, &result, "/unused") == 0);
	assert(pthread_join(thread, NULL) == 0);
	assert(result.code == control.code && result.identifier == control.id);
	mock_done();
	fclose(records);
	close(sockets[1]);
}

int main(void)
{
	int saved_stdin = dup(STDIN_FILENO);

	assert(saved_stdin >= 0);
	test_enroll();
	test_enroll_denied();
	test_enroll_cancel();
	for (unsigned failure = 0; failure < 3; failure++)
		test_verify(failure);
	assert(dup2(saved_stdin, STDIN_FILENO) == STDIN_FILENO);
	close(saved_stdin);
	printf("test-worker passed %zu cases\n", test_count);
	return 0;
}
