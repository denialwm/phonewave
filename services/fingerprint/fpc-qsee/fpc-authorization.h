// SPDX-License-Identifier: LGPL-2.1-or-later
/* Root-only, one-enrollment Denial broker. No PIN enters this process. The
 * request and the signed 69-byte token are the same wire shape the Goodix
 * worker uses; only the group ID differs. */
#ifndef FPC_AUTHORIZATION_H
#define FPC_AUTHORIZATION_H

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define FPC_AUTH_SOCKET "/run/fingerprint-enroll/enroll.sock"
/* Denial's broker only answers requests carrying its own Gatekeeper uid. */
#define FPC_AUTH_GROUP 941003u
#define FPC_AUTH_TOKEN_SIZE 69u

/* The including worker defines this. */
extern volatile sig_atomic_t worker_stopping;

static int fpc_authorization_available(void)
{
	struct stat parent, socket_node;

	return !lstat("/run/fingerprint-enroll", &parent) && S_ISDIR(parent.st_mode) &&
	       !parent.st_uid && (parent.st_mode & 0777) == 0700 &&
	       !lstat(FPC_AUTH_SOCKET, &socket_node) && S_ISSOCK(socket_node.st_mode) &&
	       !socket_node.st_uid && (socket_node.st_mode & 0777) == 0600;
}

static int fpc_authorization_transfer(int fd, void *data, size_t size, int sending)
{
	struct timespec start, now;
	uint8_t *p = data;

	if (clock_gettime(CLOCK_MONOTONIC, &start))
		return -EIO;
	while (size) {
		struct pollfd f = {.fd = fd, .events = sending ? POLLOUT : POLLIN};
		int ready;

		if (worker_stopping)
			return -ECANCELED;
		if (clock_gettime(CLOCK_MONOTONIC, &now))
			return -EIO;
		if (now.tv_sec - start.tv_sec >= 28)
			return -ETIMEDOUT;
		ready = poll(&f, 1, 100);
		if (ready < 0 && errno == EINTR)
			continue;
		if (ready < 0 || f.revents & (POLLERR | POLLNVAL))
			return -EIO;
		if (!ready)
			continue;
		{
			ssize_t n = sending ? send(fd, p, size, MSG_NOSIGNAL) : read(fd, p, size);

			if (n < 0 && (errno == EINTR || errno == EAGAIN))
				continue;
			if (n <= 0)
				return -EPIPE;
			p += n;
			size -= n;
		}
	}
	return 0;
}

/* Zero on success: token holds the broker's 69-byte signed answer. */
static int fpc_authorization_exchange(int fd, uint64_t challenge, uint8_t token[69])
{
	uint8_t request[24] = {'N', 'X', 'E', 'A', '1'}, reply[16] = {0};
	uint32_t uid = FPC_AUTH_GROUP, status;
	unsigned i;
	int ret;

	memset(token, 0, FPC_AUTH_TOKEN_SIZE);
	for (i = 0; i < 8; i++)
		request[8 + i] = challenge >> (8 * i);
	for (i = 0; i < 4; i++)
		request[16 + i] = uid >> (8 * i);
	ret = fpc_authorization_transfer(fd, request, sizeof(request), 1);
	if (!ret)
		ret = fpc_authorization_transfer(fd, reply, sizeof(reply), 0);
	if (!ret && memcmp(reply, "NXER1\0\0\0", 8))
		ret = -EPROTO;
	if (!ret) {
		memcpy(&status, reply + 8, sizeof(status));
		if (status)
			ret = (int32_t)status < 0 ? (int32_t)status : -EPROTO;
	}
	if (!ret && (reply[12] || reply[13] || reply[14] || reply[15]))
		ret = -EPROTO;
	if (!ret)
		ret = fpc_authorization_transfer(fd, token, FPC_AUTH_TOKEN_SIZE, 0);
	if (ret)
		explicit_bzero(token, FPC_AUTH_TOKEN_SIZE);
	return ret;
}

static int fpc_worker_authorize(uint64_t challenge, uint8_t token[FPC_AUTH_TOKEN_SIZE])
{
	struct sockaddr_un address = {.sun_family = AF_UNIX};
	struct ucred peer;
	socklen_t n = sizeof(peer);
	int fd, ret;

	memset(token, 0, FPC_AUTH_TOKEN_SIZE);
	if (!challenge || !fpc_authorization_available())
		return -ENOKEY;
	fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
	if (fd < 0)
		return -errno;
	memcpy(address.sun_path, FPC_AUTH_SOCKET, sizeof(FPC_AUTH_SOCKET));
	ret = -EACCES;
	if (!connect(fd, (struct sockaddr *)&address, sizeof(address)) &&
	    !getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &n) && n == sizeof(peer) &&
	    !peer.uid)
		ret = fpc_authorization_exchange(fd, challenge, token);
	close(fd);
	if (ret)
		explicit_bzero(token, FPC_AUTH_TOKEN_SIZE);
	return ret;
}

#endif
