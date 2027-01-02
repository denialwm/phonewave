// SPDX-License-Identifier: LGPL-2.1-or-later
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <fcntl.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

#include "test-mock.h"
#include "fpc-present.h"
#include "fpc-templates.h"
#include "fpc1264.h"

static void test_templates(enum fpc_protocol protocol)
{
	struct fpc_tac tac = {.fd = 17, .protocol = protocol};
	bool liu = protocol == FPC_PROTOCOL_1264;
	size_t offset = liu ? 8 : 12, count;
	struct mock_call *call;
	uint32_t id, remaining, ids[FPC_TEMPLATE_LIMIT], input = FPC_TEMPLATE_LIMIT;
	uint64_t challenge;

	call = mock_command(protocol, 3, 2, 12, NULL, 0, 0);
	memcpy(call->reply + (liu ? 8 : 16), &(uint64_t){0x123456789abcdef}, 8);
	assert(fpc_challenge(&tac, &challenge) == 0 && challenge == 0x123456789abcdef);
	mock_done();

	call = mock_command(protocol, 3, 2, 12, NULL, 0, 0);
	memset(call->reply + (liu ? 8 : 16), 0, 8);
	assert(fpc_challenge(&tac, &challenge) == -EPROTO);
	mock_done();

	mock_command(protocol, 11, liu ? 1 : 0, offset, NULL, 0, 0);
	assert(fpc_begin(&tac) == 0);
	mock_done();

	call = mock_command(protocol, 11, liu ? 2 : 1, offset, NULL, 0, 1);
	put32(call->reply + offset, 13);
	assert(fpc_enrol(&tac, &remaining) == 1 && remaining == 13);
	assert(fpc_enrol_sample_code(&tac, 1, remaining) == 0);
	mock_done();

	call = mock_command(protocol, 11, liu ? 3 : 2, offset, NULL, 0, 0);
	put32(call->reply + (liu ? 8 : 16), 42);
	assert(fpc_end(&tac, &id) == 0 && id == 42);
	mock_done();

	call = mock_command(protocol, 11, liu ? 8 : 7, offset, &input, 4, 0);
	put32(call->reply + offset, 2);
	put32(call->reply + offset + 4, 41);
	put32(call->reply + offset + 8, 42);
	assert(fpc_list(&tac, ids, FPC_TEMPLATE_LIMIT, &count) == 0);
	assert(count == 2 && ids[0] == 41 && ids[1] == 42);
	mock_done();

	call = mock_command(protocol, 11, liu ? 8 : 7, offset, &input, 4, 0);
	put32(call->reply + offset, 6);
	assert(fpc_list(&tac, ids, FPC_TEMPLATE_LIMIT, &count) == -EPROTO && !count);
	mock_done();

	call = mock_command(protocol, 11, liu ? 8 : 7, offset, &input, 4, 0);
	put32(call->reply + offset, 2);
	put32(call->reply + offset + 4, 42);
	put32(call->reply + offset + 8, 42);
	assert(fpc_list(&tac, ids, FPC_TEMPLATE_LIMIT, &count) == -EPROTO && !count);
	mock_done();

	input = 42;
	mock_command(protocol, 11, liu ? 9 : 8, offset, &input, 4, 0);
	assert(fpc_delete(&tac, input) == 0);
	mock_done();

	input = 0;
	mock_command(protocol, 11, liu ? 20 : 9, offset, &input, 4, 0);
	assert(fpc_set_active_set(&tac, input) == 0);
	mock_done();

	mock_command(protocol, 11, liu ? 7 : 6, offset, NULL, 0, 0);
	assert(fpc_load_empty(&tac) == 0);
	mock_done();

	mock_command(protocol, 11, liu ? 4 : 3, offset, NULL, 0, 2);
	id = 42;
	assert(fpc_identify(&tac, &id) == -ENOENT && !id);
	mock_done();

	if (!liu) {
		call = mock_command(protocol, 11, 3, offset, NULL, 0, 0);
		put32(call->reply + offset, 42);
		assert(fpc_identify(&tac, &id) == 0 && id == 42);
		mock_done();
	}
}

static void test_transport(void)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	struct mock_call *call;
	uint8_t out[32], token[69] = {0}, blob[73] = {0};
	uint32_t flag = 1;

	call = mock_command(tac.protocol, 10, 0, 12, NULL, 0, 0);
	call->error = EIO;
	memset(out, 0xff, sizeof(out));
	assert(fpc_tac_command(&tac, 10, 0, NULL, 0, out, sizeof(out)) == -EIO);
	assert(!memcmp(out, (uint8_t[32]){0}, sizeof(out)));
	mock_done();

	assert(fpc_tac_command_at(&tac, 10, 0, 9, NULL, 0, out, sizeof(out)) == -EINVAL);
	assert(fpc_tac_command(&tac, 10, 0, out, FPC_QSEE_PAGE_SIZE, NULL, 0) == -EINVAL);
	mock_done();

	mock_command(tac.protocol, 10, 4, 8, &flag, 4, 0);
	assert(fpc_capture(&tac, &flag) == 0 && !flag);
	mock_done();

	mock_irq(0, 0);
	mock_command(tac.protocol, 10, 3, 12, NULL, 0, 0);
	mock_irq(0, 0);
	assert(fpc_arm(&tac) == 0);
	mock_done();

	mock_command(tac.protocol, 10, 5, 12, NULL, 0, -12);
	assert(fpc_sleep(&tac) == -EIO);
	mock_done();

	put32(blob, sizeof(token));
	mock_command(tac.protocol, 3, 3, 12, blob, sizeof(blob), 0);
	assert(fpc_token(&tac, token, sizeof(token)) == 0);
	mock_done();

	tac.protocol = FPC_PROTOCOL_1020;
	mock_irq(0, 0);
	mock_command(tac.protocol, 10, 3, 12, NULL, 0, 0);
	assert(fpc_arm(&tac) == 0);
	mock_done();
}

static void test_auth(void)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264,
		.auth_challenge = 0x123456789abcdef};
	struct mock_call *call;
	uint32_t id, len = 69;

	for (unsigned failure = 0; failure < 4; failure++) {
		call = mock_command(tac.protocol, 11, 4, 8, NULL, 0, 0);
		put32(call->reply + 8, 42);
		call = mock_command(tac.protocol, 3, 4, 12, &len, 4, failure == 3 ? -EIO : 0);
		call->reply[16] = failure == 1 ? 1 : 0;
		memcpy(call->reply + 17, &(uint64_t){failure == 2 ? 1 : tac.auth_challenge}, 8);
		if (!failure) {
			call = mock_command(tac.protocol, 11, 5, 12, NULL, 0, 0);
			put32(call->reply + 8, 1);
		}
		id = 0;
		if (failure)
			assert(fpc_identify(&tac, &id) == -EACCES && !id);
		else
			assert(fpc_identify(&tac, &id) == 0 && id == 42 && tac.db_dirty);
		mock_done();
	}
	tac.auth_challenge = 0;
	call = mock_command(tac.protocol, 11, 4, 8, NULL, 0, 0);
	put32(call->reply + 8, 42);
	assert(fpc_identify(&tac, &id) == -EACCES && !id);
	mock_done();
}

static void test_database(void)
{
	char storage[] = "/tmp/fpc1264-db-XXXXXX", path[256];
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264, .db_dirty = true};
	struct mock_call *call;
	uint8_t data[4097], input[FPC_QSEE_PAGE_SIZE - 12];
	uint32_t init[] = {0, sizeof(data)};
	int fd;

	assert(mkdtemp(storage));
	snprintf(path, sizeof(path), "%s/user_0.db", storage);
	mock_command(tac.protocol, 11, 7, 8, NULL, 0, 0);
	mock_command(tac.protocol, 11, 10, 12, NULL, 0, 0);
	assert(fpc1264_db_load(&tac, storage) == 0 && access(path, F_OK));
	mock_done();

	for (size_t i = 0; i < sizeof(data); i++)
		data[i] = (uint8_t)i;
	call = mock_command(tac.protocol, 4, 6, 12, NULL, 0, 0);
	put32(call->reply + 12, sizeof(data));
	mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), 0);
	call = mock_command(tac.protocol, 4, 16, 12, &(uint32_t){4080}, 4, 17);
	memcpy(call->reply + 16, data, 4080);
	call = mock_command(tac.protocol, 4, 16, 12, &(uint32_t){17}, 4, 0);
	memcpy(call->reply + 16, data + 4080, 17);
	mock_command(tac.protocol, 4, 15, 12, NULL, 0, 0);
	assert(fpc1264_db_store(&tac, storage) == 0 && !tac.db_dirty);
	mock_done();
	fd = open(path, O_RDONLY);
	assert(fd >= 0);
	assert(read(fd, input, sizeof(input)) == sizeof(input));
	assert(!memcmp(input, data, sizeof(input)));
	assert(read(fd, input, 13) == 13);
	assert(!memcmp(input, data + 4084, 13));
	assert(read(fd, input, 1) == 0);
	close(fd);

	init[0] = 1;
	mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), 0);
	put32(input, 4080);
	memcpy(input + 4, data, 4080);
	mock_command(tac.protocol, 4, 17, 12, input, sizeof(input), 17);
	put32(input, 17);
	memcpy(input + 4, data + 4080, 17);
	mock_command(tac.protocol, 4, 17, 12, input, 21, 0);
	mock_command(tac.protocol, 4, 15, 12, NULL, 0, 0);
	mock_command(tac.protocol, 11, 10, 12, NULL, 0, 0);
	mock_command(tac.protocol, 11, 19, 12, NULL, 0, 0);
	assert(fpc1264_db_load(&tac, storage) == 0);
	mock_done();

	init[0] = 0;
	call = mock_command(tac.protocol, 4, 6, 12, NULL, 0, 0);
	put32(call->reply + 12, sizeof(data));
	mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), 0);
	mock_command(tac.protocol, 4, 16, 12, &(uint32_t){4080}, 4, 18);
	mock_command(tac.protocol, 4, 15, 12, NULL, 0, 0);
	assert(fpc1264_db_store(&tac, storage) == -EPROTO);
	mock_done();
	fd = open(path, O_RDONLY);
	assert(fd >= 0 && read(fd, input, 32) == 32 && !memcmp(input, data, 32));
	close(fd);

	unlink(path);
	assert(symlink("/etc/passwd", path) == 0);
	assert(fpc1264_db_load(&tac, storage) == -ELOOP);
	mock_done();
	unlink(path);
	rmdir(storage);
}

static void test_database_failures(void)
{
	char storage[] = "/tmp/fpc1264-failure-XXXXXX", path[256];
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	uint8_t original[4097], reply[4097];
	uint32_t init[] = {0, sizeof(original)};
	struct mock_call *call;
	int fd;

	assert(mkdtemp(storage));
	snprintf(path, sizeof(path), "%s/user_0.db", storage);
	memset(original, 0x73, sizeof(original));
	fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
	assert(fd >= 0 && write(fd, original, sizeof(original)) == sizeof(original));
	close(fd);
	for (unsigned failure = 0; failure < 4; failure++) {
		call = mock_command(tac.protocol, 4, 6, 12, NULL, 0, 0);
		put32(call->reply + 12, sizeof(original));
		mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), failure == 0 ? -EIO : 0);
		if (!failure) {
			mock_command(tac.protocol, 4, 15, 12, NULL, 0, 0);
			mock_command(tac.protocol, 4, 14, 12, init, sizeof(init), -EIO);
		} else {
			mock_command(tac.protocol, 4, 16, 12, &(uint32_t){4080}, 4, failure == 1 ? -EIO : 17);
			if (failure != 1)
				mock_command(tac.protocol, 4, 16, 12, &(uint32_t){17}, 4, failure == 2 ? -EIO : 0);
			mock_command(tac.protocol, 4, 15, 12, NULL, 0, failure == 3 ? -EIO : 0);
		}
		assert(fpc1264_db_store(&tac, storage) == -EIO);
		mock_done();
		fd = open(path, O_RDONLY);
		assert(fd >= 0 && read(fd, reply, sizeof(reply)) == sizeof(reply));
		assert(!memcmp(original, reply, sizeof(reply)));
		close(fd);
	}
	call = mock_command(tac.protocol, 4, 6, 12, NULL, 0, 0);
	put32(call->reply + 12, 16 * 1024 * 1024 + 1);
	assert(fpc1264_db_store(&tac, storage) == -EFBIG);
	mock_done();

	assert(chmod(path, 0644) == 0);
	assert(fpc1264_db_load(&tac, storage) == -EACCES);
	mock_done();
	assert(chmod(path, 0600) == 0);
	assert(truncate(path, 16 * 1024 * 1024 + 1) == 0);
	assert(fpc1264_db_load(&tac, storage) == -EFBIG);
	mock_done();

	assert(truncate(path, 0) == 0);
	mock_command(tac.protocol, 11, 7, 8, NULL, 0, 0);
	mock_command(tac.protocol, 11, 10, 12, NULL, 0, 0);
	assert(fpc1264_db_load(&tac, storage) == 0);
	mock_done();
	unlink(path);
	/* No failed store leaves its temporary file behind. */
	assert(rmdir(storage) == 0);
}

static void test_lift(void)
{
	struct fpc_tac tac = {.fd = 17, .protocol = FPC_PROTOCOL_1264};
	volatile sig_atomic_t stop = 0;

	mock_command(tac.protocol, 10, 1, 12, NULL, 0, 1);
	assert(fpc1264_wait_lift(&tac, &stop) == 0);
	mock_done();
	mock_command(tac.protocol, 10, 1, 12, NULL, 0, -EIO);
	assert(fpc1264_wait_lift(&tac, &stop) == -EIO);
	mock_done();
	mock_command(tac.protocol, 10, 1, 12, NULL, 0, 0);
	mock_irq(0, 0);
	mock_command(tac.protocol, 10, 2, 12, NULL, 0, 0);
	mock_irq(200, 1);
	mock_command(tac.protocol, 10, 11, 12, NULL, 0, 1);
	mock_command(tac.protocol, 10, 1, 12, NULL, 0, 1);
	assert(fpc1264_wait_lift(&tac, &stop) == 0);
	mock_done();
}

static void test_protocol_discovery(void)
{
	char dir[] = "/tmp/fpc-protocol-XXXXXX", device[256], node[256], path[256];
	enum fpc_protocol protocol;
	FILE *file;

	assert(mkdtemp(dir));
	assert(fpc_detect_protocol(dir, &protocol) == -ENODEV);
	mock_done();
	snprintf(device, sizeof(device), "%s/fingerprint", dir);
	snprintf(node, sizeof(node), "%s/fingerprint/of_node", dir);
	snprintf(path, sizeof(path), "%s/fingerprint/of_node/compatible", dir);
	assert(mkdir(device, 0700) == 0 && mkdir(node, 0700) == 0);
	file = fopen(path, "w");
	assert(file && fwrite("fpc,fpc1264", 1, 12, file) == 12 && fclose(file) == 0);
	assert(fpc_detect_protocol(dir, &protocol) == 0 && protocol == FPC_PROTOCOL_1264);
	mock_done();
	file = fopen(path, "w");
	assert(file && fwrite("fpc,fpc1020", 1, 12, file) == 12 && fclose(file) == 0);
	assert(fpc_detect_protocol(dir, &protocol) == 0 && protocol == FPC_PROTOCOL_1020);
	mock_done();
	file = fopen(path, "w");
	assert(file && fwrite("fpc,fpc1264", 1, 11, file) == 11 && fclose(file) == 0);
	assert(fpc_detect_protocol(dir, &protocol) == -ENODEV);
	mock_done();
	unlink(path);
	rmdir(node);
	rmdir(device);
	rmdir(dir);
}

int main(void)
{
	test_templates(FPC_PROTOCOL_1020);
	test_templates(FPC_PROTOCOL_1264);
	test_transport();
	test_auth();
	test_database();
	test_database_failures();
	test_lift();
	test_protocol_discovery();
	printf("test-variants passed %zu cases\n", test_count);
	return 0;
}
