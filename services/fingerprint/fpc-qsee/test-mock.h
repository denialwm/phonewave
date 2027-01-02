/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef FPC_TEST_MOCK_H
#define FPC_TEST_MOCK_H

#include <assert.h>
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>

#include "fpc-tac.h"

struct mock_call {
	unsigned long request;
	struct fpc_qsee_cmd command;
	uint8_t reply[FPC_QSEE_PAGE_SIZE];
	int status, error;
	uint32_t timeout;
	int pending;
	bool generated_challenge, authentication_reply;
};

static struct mock_call mock_calls[128];
static size_t mock_count, mock_used, test_count;
static uint64_t mock_challenge;

static void put32(void *buffer, uint32_t value)
{
	memcpy(buffer, &value, sizeof(value));
}

static struct mock_call *mock_command(enum fpc_protocol protocol, uint32_t group,
				     uint32_t command, size_t offset,
				     const void *input, size_t length, int status)
{
	struct mock_call *call;

	assert(mock_count < sizeof(mock_calls) / sizeof(mock_calls[0]));
	call = &mock_calls[mock_count++];
	memset(call, 0, sizeof(*call));
	call->request = FPC_QSEE_IOC_CMD;
	call->command.size = protocol == FPC_PROTOCOL_1264 ? FPC_QSEE_PAGE_SIZE : offset + length;
	put32(call->command.data, group);
	put32(call->command.data + 4, command);
	if (length)
		memcpy(call->command.data + offset, input, length);
	call->status = status;
	/* fpcliu's +8 is data, even when it resembles a status word. */
	put32(call->reply + 8, protocol == FPC_PROTOCOL_1264 ? 0x12345678 : (uint32_t)status);
	return call;
}

static void mock_irq(uint32_t timeout, int pending)
{
	struct mock_call *call = &mock_calls[mock_count++];

	memset(call, 0, sizeof(*call));
	call->request = FPC_QSEE_IOC_WAIT_IRQ;
	call->timeout = timeout;
	call->pending = pending;
}

int ioctl(int fd, unsigned long request, ...)
{
	struct mock_call *call;
	void *argument;
	va_list ap;

	(void)fd;
	assert(mock_used < mock_count);
	call = &mock_calls[mock_used++];
	assert(request == call->request);
	va_start(ap, request);
	argument = va_arg(ap, void *);
	va_end(ap);
	if (call->error) {
		errno = call->error;
		return -1;
	}
	if (request == FPC_QSEE_IOC_CMD) {
		struct fpc_qsee_cmd *c = argument;

		if (call->generated_challenge) {
			memcpy(&mock_challenge, c->data + 8, sizeof(mock_challenge));
			assert(mock_challenge);
			memcpy(call->command.data + 8, &mock_challenge, sizeof(mock_challenge));
		}
		if (call->authentication_reply)
			memcpy(call->reply + 17, &mock_challenge, sizeof(mock_challenge));
		if (c->size != call->command.size ||
		    memcmp(c->data, call->command.data, sizeof(c->data))) {
			uint32_t group, cmd;

			memcpy(&group, c->data, 4);
			memcpy(&cmd, c->data + 4, 4);
			fprintf(stderr, "unexpected call %zu, group %u command %u size %u\n",
				mock_used, group, cmd, c->size);
			assert(0);
		}
		memcpy(c->data, call->reply, sizeof(c->data));
		c->status = call->status;
	} else {
		struct fpc_qsee_irq *irq = argument;

		assert(irq->timeout_ms == call->timeout);
		irq->pending = call->pending;
	}
	return 0;
}

static void mock_done(void)
{
	assert(mock_used == mock_count);
	mock_used = mock_count = 0;
	test_count++;
}

#endif
