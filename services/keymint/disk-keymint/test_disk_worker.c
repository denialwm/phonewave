/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Host ASan/UBSan tests for keymint-disk-worker.c using a mock KeyMint
 * backend over a local AF_UNIX socketpair. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "keymint-disk-proto.h"

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

extern int keymint_disk_worker_serve(int fd, struct keymint_backend *backend);

struct keymint_backend {
	uint64_t next_handle;
	uint64_t open_handle;
	bool require_upgrade;
	int abort_calls;
	int delete_calls;
	int upgrade_calls;
};

int keymint_backend_open(struct keymint_backend **backend)
{
	(void)backend;
	return -ENOSYS;
}

void keymint_backend_close(struct keymint_backend *backend)
{
	(void)backend;
}

int keymint_backend_setup(struct keymint_backend *backend,
	const struct keymint_boot_config *config,
	struct keymint_hw_info *hw_info,
	struct keymint_result *result)
{
	(void)backend; (void)config; (void)hw_info; (void)result;
	return -ENOSYS;
}

int keymint_backend_generate_key(struct keymint_backend *backend,
	uint64_t secure_user_id,
	struct keymint_key_blob *key_out,
	struct keymint_result *result)
{
	(void)backend; (void)result;
	memset(key_out->data, 0x42, 32);
	for (unsigned i = 0; i < 8; i++)
		key_out->data[i] = (uint8_t)(secure_user_id >> (8 * i));
	key_out->size = 32;
	return 0;
}

int keymint_backend_begin(struct keymint_backend *backend,
	enum keymint_purpose purpose,
	const struct keymint_key_blob *key,
	const uint8_t nonce_in[KEYMINT_GCM_NONCE_SIZE],
	uint64_t *op_handle,
	uint8_t nonce_out[KEYMINT_GCM_NONCE_SIZE],
	struct keymint_result *result)
{
	(void)key; (void)nonce_in;
	if (backend->require_upgrade) {
		if (result)
			result->km_error = KEYMINT_ERR_KEY_REQUIRES_UPGRADE;
		return -ESTALE;
	}
	*op_handle = ++backend->next_handle;
	backend->open_handle = *op_handle;
	if (purpose == KEYMINT_PURPOSE_ENCRYPT && nonce_out) {
		for (unsigned i = 0; i < KEYMINT_GCM_NONCE_SIZE; i++)
			nonce_out[i] = (uint8_t)(0xa0 + i);
	}
	return 0;
}

int keymint_backend_update(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	size_t *consumed,
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result)
{
	(void)aad; (void)aad_size;
	if (op_handle != backend->open_handle)
		return -ENOENT;
	if (!auth_token || auth_token[0] != 0) {
		if (result)
			result->km_error = KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED;
		return -EACCES;
	}
	if (input_size > output_cap)
		return -EMSGSIZE;
	for (size_t i = 0; i < input_size; i++)
		output[i] = input[i] ^ 0x5a;
	*consumed = input_size;
	*output_size = input_size;
	return 0;
}

int keymint_backend_finish(struct keymint_backend *backend,
	uint64_t op_handle,
	const uint8_t *aad, size_t aad_size,
	const uint8_t *input, size_t input_size,
	const uint8_t auth_token[KEYMINT_HAT_SIZE],
	uint8_t *output, size_t output_cap, size_t *output_size,
	struct keymint_result *result)
{
	(void)aad; (void)aad_size;
	if (op_handle != backend->open_handle)
		return -ENOENT;
	if (!auth_token || auth_token[0] != 0) {
		if (result)
			result->km_error = KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED;
		return -EACCES;
	}
	if (input_size > output_cap)
		return -EMSGSIZE;
	for (size_t i = 0; i < input_size; i++)
		output[i] = input[i] ^ 0x5a;
	*output_size = input_size;
	backend->open_handle = 0;
	return 0;
}

int keymint_backend_abort(struct keymint_backend *backend,
	uint64_t op_handle,
	struct keymint_result *result)
{
	(void)result;
	backend->abort_calls++;
	if (backend->open_handle == op_handle)
		backend->open_handle = 0;
	return 0;
}

int keymint_backend_upgrade_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_key_blob *upgraded_out,
	struct keymint_result *result)
{
	(void)result;
	backend->upgrade_calls++;
	backend->require_upgrade = false;
	memcpy(upgraded_out->data, key->data, key->size);
	upgraded_out->data[0] ^= 0xff;
	upgraded_out->size = key->size;
	return 0;
}

int keymint_backend_delete_key(struct keymint_backend *backend,
	const struct keymint_key_blob *key,
	struct keymint_result *result)
{
	(void)key; (void)result;
	backend->delete_calls++;
	return 0;
}

struct server_arg {
	int fd;
	struct keymint_backend *km;
};

static void *server_thread(void *arg)
{
	struct server_arg *sa = arg;
	(void)keymint_disk_worker_serve(sa->fd, sa->km);
	close(sa->fd);
	return NULL;
}

static void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v; p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16); p[3] = (uint8_t)(v >> 24);
}
static void put_le64(uint8_t *p, uint64_t v)
{
	for (unsigned i = 0; i < 8; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static uint32_t get_le32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}
static uint64_t get_le64(const uint8_t *p)
{
	uint64_t v = 0;
	for (unsigned i = 0; i < 8; i++) v |= (uint64_t)p[i] << (8 * i);
	return v;
}

static void send_req(int fd, uint32_t op, uint64_t arg,
	const void *p1, uint32_t l1, const void *p2, uint32_t l2,
	const void *p3, uint32_t l3)
{
	uint8_t hdr[KEYMINT_DISK_HEADER_SIZE];
	memcpy(hdr, KEYMINT_DISK_REQ_MAGIC, 8);
	put_le32(hdr + 8, op);
	put_le32(hdr + 12, l1);
	put_le64(hdr + 16, arg);
	put_le32(hdr + 24, l2);
	put_le32(hdr + 28, l3);
	assert(write(fd, hdr, sizeof(hdr)) == (ssize_t)sizeof(hdr));
	if (l1) assert(write(fd, p1, l1) == (ssize_t)l1);
	if (l2) assert(write(fd, p2, l2) == (ssize_t)l2);
	if (l3) assert(write(fd, p3, l3) == (ssize_t)l3);
}

static void recv_rsp(int fd, int32_t *st, int32_t *km_err, uint64_t *aux,
	uint8_t *out, uint32_t cap, uint32_t *out_len)
{
	uint8_t hdr[KEYMINT_DISK_HEADER_SIZE];
	size_t done = 0;
	while (done < sizeof(hdr)) {
		ssize_t r = read(fd, hdr + done, sizeof(hdr) - done);
		assert(r > 0);
		done += (size_t)r;
	}
	assert(memcmp(hdr, KEYMINT_DISK_RSP_MAGIC, 8) == 0);
	*st = (int32_t)get_le32(hdr + 8);
	*km_err = (int32_t)get_le32(hdr + 12);
	*aux = get_le64(hdr + 16);
	uint32_t len = get_le32(hdr + 24);
	assert(len <= cap);
	*out_len = len;
	done = 0;
	while (done < len) {
		ssize_t r = read(fd, out + done, len - done);
		assert(r > 0);
		done += (size_t)r;
	}
}

static void test_full_lifecycle(void)
{
	int sv[2];
	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
	struct keymint_backend km = { .next_handle = 100 };
	struct server_arg sa = { .fd = sv[1], .km = &km };
	pthread_t thr;
	assert(pthread_create(&thr, NULL, server_thread, &sa) == 0);

	int32_t st = 0, ke = 0;
	uint64_t aux = 0;
	uint8_t blob[64] = { 0 }, nonce[16] = { 0 }, out[64] = { 0 };
	uint32_t blen = 0, nlen = 0, olen = 0;

	/* Generate key. */
	send_req(sv[0], KEYMINT_DISK_OP_GENERATE_KEY, 0x123456789abcdef0ULL,
		 NULL, 0, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, blob, sizeof(blob), &blen);
	assert(st == 0 && ke == 0 && blen == 32);

	/* Begin encrypt + reject second begin (-EBUSY). */
	send_req(sv[0], KEYMINT_DISK_OP_BEGIN, KEYMINT_PURPOSE_ENCRYPT,
		 blob, blen, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, nonce, sizeof(nonce), &nlen);
	assert(st == 0 && aux == 101 && nlen == KEYMINT_GCM_NONCE_SIZE);
	uint64_t op = aux;

	send_req(sv[0], KEYMINT_DISK_OP_BEGIN, KEYMINT_PURPOSE_ENCRYPT,
		 blob, blen, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, out, sizeof(out), &olen);
	assert(st == -EBUSY);

	/* Finish without token -> -EACCES and worker aborts open op. */
	const uint8_t pt[16] = "hello-disk-key!";
	send_req(sv[0], KEYMINT_DISK_OP_FINISH, op, "aad", 3, pt, sizeof(pt), NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, out, sizeof(out), &olen);
	assert(st == -EACCES && ke == KEYMINT_ERR_KEY_USER_NOT_AUTHENTICATED);

	/* Begin again (possible because failed finish aborted previous op) + Finish with HAT. */
	send_req(sv[0], KEYMINT_DISK_OP_BEGIN, KEYMINT_PURPOSE_ENCRYPT,
		 blob, blen, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, nonce, sizeof(nonce), &nlen);
	assert(st == 0 && aux == 102);
	op = aux;

	uint8_t hat[KEYMINT_HAT_SIZE] = { 0 };
	hat[1] = 1;
	send_req(sv[0], KEYMINT_DISK_OP_FINISH, op, "aad", 3, pt, sizeof(pt), hat, sizeof(hat));
	recv_rsp(sv[0], &st, &ke, &aux, out, sizeof(out), &olen);
	assert(st == 0 && olen == sizeof(pt));

	/* Upgrade key after -ESTALE. */
	km.require_upgrade = true;
	send_req(sv[0], KEYMINT_DISK_OP_BEGIN, KEYMINT_PURPOSE_DECRYPT,
		 blob, blen, nonce, KEYMINT_GCM_NONCE_SIZE, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, out, sizeof(out), &olen);
	assert(st == -ESTALE && ke == KEYMINT_ERR_KEY_REQUIRES_UPGRADE);

	uint8_t upgraded[64] = { 0 };
	uint32_t ulen = 0;
	send_req(sv[0], KEYMINT_DISK_OP_UPGRADE_KEY, 0, blob, blen, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, upgraded, sizeof(upgraded), &ulen);
	assert(st == 0 && ulen == blen && upgraded[0] == (uint8_t)(blob[0] ^ 0xff));

	/* Delete key. */
	send_req(sv[0], KEYMINT_DISK_OP_DELETE_KEY, 0, upgraded, ulen, NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, out, sizeof(out), &olen);
	assert(st == 0);

	close(sv[0]);
	assert(pthread_join(thr, NULL) == 0);
	assert(km.abort_calls == 1);
	assert(km.upgrade_calls == 1);
	assert(km.delete_calls == 1);
	assert(km.open_handle == 0);
}

static void test_disconnect_auto_aborts(void)
{
	int sv[2];
	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
	struct keymint_backend km = { .next_handle = 200 };
	struct server_arg sa = { .fd = sv[1], .km = &km };
	pthread_t thr;
	assert(pthread_create(&thr, NULL, server_thread, &sa) == 0);

	uint8_t blob[32] = { 1 }, nonce[16] = { 0 };
	int32_t st = 0, ke = 0;
	uint64_t aux = 0;
	uint32_t nlen = 0;
	send_req(sv[0], KEYMINT_DISK_OP_BEGIN, KEYMINT_PURPOSE_ENCRYPT,
		 blob, sizeof(blob), NULL, 0, NULL, 0);
	recv_rsp(sv[0], &st, &ke, &aux, nonce, sizeof(nonce), &nlen);
	assert(st == 0 && aux == 201);

	/* Disconnect without calling finish or abort. */
	close(sv[0]);
	assert(pthread_join(thr, NULL) == 0);
	assert(km.abort_calls == 1);
	assert(km.open_handle == 0);
}

int main(void)
{
	test_full_lifecycle();
	test_disconnect_auto_aborts();
	printf("test_disk_worker: all tests passed\n");
	return 0;
}
