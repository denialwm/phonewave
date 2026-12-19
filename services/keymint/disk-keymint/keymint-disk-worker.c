/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* TEE-neutral root-only socket-activated worker exposing keymint-backend.h
 * on /run/phonewave-keymint/disk.sock for phonewave-encryption.
 *
 * One connection holds one keymint_backend session across a single
 * BEGIN -> Gatekeeper VERIFY -> [UPDATE] -> FINISH (or ABORT) sequence.
 * Any open operation handle is aborted automatically on disconnect or error.
 * Nothing here logs keys, tokens, nonces, or plaintext. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "keymint-backend.h"
#include "keymint-disk-proto.h"

#include <errno.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

static uint32_t get_le32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	       ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static uint64_t get_le64(const uint8_t *p)
{
	uint64_t v = 0;
	for (unsigned i = 0; i < 8u; i++)
		v |= (uint64_t)p[i] << (8u * i);
	return v;
}

static void put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static void put_le64(uint8_t *p, uint64_t v)
{
	for (unsigned i = 0; i < 8u; i++)
		p[i] = (uint8_t)(v >> (8u * i));
}

static int read_exact(int fd, uint8_t *buf, size_t n, bool allow_eof_at_start)
{
	size_t done = 0;
	while (done < n) {
		ssize_t r = read(fd, buf + done, n - done);
		if (r < 0) {
			if (errno == EINTR)
				continue;
			return -errno;
		}
		if (r == 0)
			return (done == 0 && allow_eof_at_start) ? 1 : -EPIPE;
		done += (size_t)r;
	}
	return 0;
}

static int write_exact(int fd, const uint8_t *buf, size_t n)
{
	size_t done = 0;
	while (done < n) {
		ssize_t w = send(fd, buf + done, n - done, MSG_NOSIGNAL);
		if (w < 0) {
			if (errno == EINTR)
				continue;
			return -errno;
		}
		if (w == 0)
			return -EPIPE;
		done += (size_t)w;
	}
	return 0;
}

static int send_reply(int fd, int32_t status, int32_t km_error, uint64_t aux,
	const uint8_t *payload, uint32_t len1)
{
	uint8_t hdr[KEYMINT_DISK_HEADER_SIZE];
	memcpy(hdr, KEYMINT_DISK_RSP_MAGIC, 8u);
	put_le32(hdr + 8u, (uint32_t)status);
	put_le32(hdr + 12u, (uint32_t)km_error);
	put_le64(hdr + 16u, aux);
	put_le32(hdr + 24u, len1);
	put_le32(hdr + 28u, 0u);

	int ret = write_exact(fd, hdr, sizeof(hdr));
	if (!ret && len1 > 0)
		ret = write_exact(fd, payload, len1);
	return ret;
}

struct worker_bufs {
	struct keymint_key_blob key_in;
	struct keymint_key_blob key_out;
	uint8_t aad[KEYMINT_AAD_MAX];
	uint8_t input[KEYMINT_DATA_MAX];
	uint8_t output[KEYMINT_DATA_MAX + KEYMINT_GCM_TAG_SIZE];
	uint8_t nonce[KEYMINT_GCM_NONCE_SIZE];
	uint8_t hat[KEYMINT_HAT_SIZE];
};

int keymint_disk_worker_serve(int fd, struct keymint_backend *backend)
{
	if (fd < 0 || !backend)
		return -EINVAL;

	struct worker_bufs *b = calloc(1, sizeof(*b));
	if (!b)
		return -ENOMEM;
	bool locked = (mlock(b, sizeof(*b)) == 0);

	uint64_t active_op = 0;
	int exit_ret = 0;

	for (unsigned iter = 0; iter < KEYMINT_DISK_MAX_OPS; iter++) {
		uint8_t hdr[KEYMINT_DISK_HEADER_SIZE];
		int ret = read_exact(fd, hdr, sizeof(hdr), true);
		if (ret == 1)
			break; /* Clean EOF. */
		if (ret < 0) {
			exit_ret = ret;
			break;
		}
		if (memcmp(hdr, KEYMINT_DISK_REQ_MAGIC, 8u) != 0) {
			(void)send_reply(fd, -EPROTO, 0, 0, NULL, 0);
			exit_ret = -EPROTO;
			break;
		}

		uint32_t op = get_le32(hdr + 8u);
		uint32_t len1 = get_le32(hdr + 12u);
		uint64_t arg = get_le64(hdr + 16u);
		uint32_t len2 = get_le32(hdr + 24u);
		uint32_t len3 = get_le32(hdr + 28u);

		struct keymint_result res = { 0 };
		keymint_clear(b, sizeof(*b));

		switch (op) {
		case KEYMINT_DISK_OP_GENERATE_KEY:
			if (len1 != 0 || len2 != 0 || len3 != 0 || arg == 0) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			ret = keymint_backend_generate_key(backend, arg, &b->key_out, &res);
			if (ret) {
				ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			} else {
				ret = send_reply(fd, 0, 0, 0, b->key_out.data,
						 (uint32_t)b->key_out.size);
			}
			break;

		case KEYMINT_DISK_OP_BEGIN: {
			if (len1 == 0 || len1 > KEYMINT_KEY_BLOB_MAX || len3 != 0) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			enum keymint_purpose purpose;
			if (arg == KEYMINT_PURPOSE_ENCRYPT) {
				if (len2 != 0) {
					(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
					exit_ret = -EINVAL;
					goto done;
				}
				purpose = KEYMINT_PURPOSE_ENCRYPT;
			} else if (arg == KEYMINT_PURPOSE_DECRYPT) {
				if (len2 != KEYMINT_GCM_NONCE_SIZE) {
					(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
					exit_ret = -EINVAL;
					goto done;
				}
				purpose = KEYMINT_PURPOSE_DECRYPT;
			} else {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			ret = read_exact(fd, b->key_in.data, len1, false);
			if (ret) {
				exit_ret = ret;
				goto done;
			}
			b->key_in.size = len1;
			if (len2) {
				ret = read_exact(fd, b->nonce, len2, false);
				if (ret) {
					exit_ret = ret;
					goto done;
				}
			}
			if (active_op != 0) {
				ret = send_reply(fd, -EBUSY, 0, 0, NULL, 0);
				break;
			}
			uint64_t handle = 0;
			ret = keymint_backend_begin(backend, purpose, &b->key_in,
				len2 ? b->nonce : NULL, &handle,
				purpose == KEYMINT_PURPOSE_ENCRYPT ? b->nonce : NULL,
				&res);
			if (ret) {
				ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			} else {
				active_op = handle;
				ret = send_reply(fd, 0, 0, handle,
					purpose == KEYMINT_PURPOSE_ENCRYPT ? b->nonce : NULL,
					purpose == KEYMINT_PURPOSE_ENCRYPT ? KEYMINT_GCM_NONCE_SIZE : 0u);
			}
			break;
		}

		case KEYMINT_DISK_OP_UPDATE: {
			if (len1 > KEYMINT_AAD_MAX || len2 > KEYMINT_DATA_MAX ||
			    (len3 != 0 && len3 != KEYMINT_HAT_SIZE)) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			if (len1 && (ret = read_exact(fd, b->aad, len1, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (len2 && (ret = read_exact(fd, b->input, len2, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (len3 && (ret = read_exact(fd, b->hat, len3, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (active_op == 0 || arg != active_op) {
				ret = send_reply(fd, -ENOENT, 0, 0, NULL, 0);
				break;
			}
			size_t consumed = 0, out_len = 0;
			ret = keymint_backend_update(backend, active_op,
				len1 ? b->aad : NULL, len1,
				len2 ? b->input : NULL, len2,
				len3 ? b->hat : NULL,
				&consumed, b->output, sizeof(b->output),
				&out_len, &res);
			if (ret) {
				ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			} else {
				ret = send_reply(fd, 0, 0, (uint64_t)consumed,
						 b->output, (uint32_t)out_len);
			}
			break;
		}

		case KEYMINT_DISK_OP_FINISH: {
			if (len1 > KEYMINT_AAD_MAX || len2 > KEYMINT_DATA_MAX ||
			    (len3 != 0 && len3 != KEYMINT_HAT_SIZE)) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			if (len1 && (ret = read_exact(fd, b->aad, len1, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (len2 && (ret = read_exact(fd, b->input, len2, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (len3 && (ret = read_exact(fd, b->hat, len3, false)) != 0) {
				exit_ret = ret;
				goto done;
			}
			if (active_op == 0 || arg != active_op) {
				ret = send_reply(fd, -ENOENT, 0, 0, NULL, 0);
				break;
			}
			size_t out_len = 0;
			ret = keymint_backend_finish(backend, active_op,
				len1 ? b->aad : NULL, len1,
				len2 ? b->input : NULL, len2,
				len3 ? b->hat : NULL,
				b->output, sizeof(b->output), &out_len, &res);
			if (ret) {
				/* Ensure the TA releases the operation slot. */
				(void)keymint_backend_abort(backend, active_op, NULL);
				active_op = 0;
				ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			} else {
				active_op = 0;
				ret = send_reply(fd, 0, 0, 0, b->output, (uint32_t)out_len);
			}
			break;
		}

		case KEYMINT_DISK_OP_ABORT:
			if (len1 != 0 || len2 != 0 || len3 != 0) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			if (active_op == 0 || arg != active_op) {
				ret = send_reply(fd, -ENOENT, 0, 0, NULL, 0);
				break;
			}
			ret = keymint_backend_abort(backend, active_op, &res);
			active_op = 0;
			ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			break;

		case KEYMINT_DISK_OP_UPGRADE_KEY:
			if (len1 == 0 || len1 > KEYMINT_KEY_BLOB_MAX ||
			    len2 != 0 || len3 != 0 || arg != 0) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			ret = read_exact(fd, b->key_in.data, len1, false);
			if (ret) {
				exit_ret = ret;
				goto done;
			}
			b->key_in.size = len1;
			ret = keymint_backend_upgrade_key(backend, &b->key_in,
							  &b->key_out, &res);
			if (ret) {
				ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			} else {
				ret = send_reply(fd, 0, 0, 0,
					b->key_out.size ? b->key_out.data : NULL,
					(uint32_t)b->key_out.size);
			}
			break;

		case KEYMINT_DISK_OP_DELETE_KEY:
			if (len1 == 0 || len1 > KEYMINT_KEY_BLOB_MAX ||
			    len2 != 0 || len3 != 0 || arg != 0) {
				(void)send_reply(fd, -EINVAL, 0, 0, NULL, 0);
				exit_ret = -EINVAL;
				goto done;
			}
			ret = read_exact(fd, b->key_in.data, len1, false);
			if (ret) {
				exit_ret = ret;
				goto done;
			}
			b->key_in.size = len1;
			ret = keymint_backend_delete_key(backend, &b->key_in, &res);
			ret = send_reply(fd, ret, res.km_error, 0, NULL, 0);
			break;

		default:
			(void)send_reply(fd, -ENOSYS, 0, 0, NULL, 0);
			exit_ret = -ENOSYS;
			goto done;
		}

		keymint_clear(b, sizeof(*b));
		if (ret) {
			exit_ret = ret;
			break;
		}
	}

done:
	if (active_op != 0)
		(void)keymint_backend_abort(backend, active_op, NULL);
	keymint_clear(b, sizeof(*b));
	if (locked)
		munlock(b, sizeof(*b));
	free(b);
	return exit_ret;
}

#ifndef KEYMINT_DISK_WORKER_NO_MAIN
int main(void)
{
	prctl(PR_SET_DUMPABLE, 0, 0, 0, 0);
	signal(SIGPIPE, SIG_IGN);

	struct ucred peer = { .pid = 0, .uid = (uid_t)-1, .gid = (gid_t)-1 };
	socklen_t peer_len = sizeof(peer);
	if (getsockopt(STDIN_FILENO, SOL_SOCKET, SO_PEERCRED, &peer, &peer_len) < 0 ||
	    peer.uid != 0) {
		fprintf(stderr, "keymint-disk-worker: refused non-root peer (uid=%u)\n",
			(unsigned)peer.uid);
		return 1;
	}

	struct timeval tv = { .tv_sec = 30, .tv_usec = 0 };
	(void)setsockopt(STDIN_FILENO, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
	(void)setsockopt(STDIN_FILENO, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

	struct keymint_backend *backend = NULL;
	int ret = keymint_backend_open(&backend);
	if (ret) {
		fprintf(stderr, "keymint-disk-worker: open backend failed: %s\n",
			strerror(-ret));
		(void)send_reply(STDIN_FILENO, ret, 0, 0, NULL, 0);
		return 1;
	}

	ret = keymint_disk_worker_serve(STDIN_FILENO, backend);
	keymint_backend_close(backend);
	return ret ? 1 : 0;
}
#endif
