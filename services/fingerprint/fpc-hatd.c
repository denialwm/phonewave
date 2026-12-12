// SPDX-License-Identifier: LGPL-2.1-or-later
/* The root HAT provider for barbet's FPC worker: a request carries an FPC
 * enroll challenge, and the reply is the 69-byte hw_auth_token_t the
 * trusted application requires before it commits a template.
 *
 * The provider owns a synthetic Gatekeeper credential (a throwaway
 * password; the token's MAC and challenge are what the application
 * validates) and never sees the phone's PIN. Keymaster64 runs through
 * /dev/qsee_app; the FPC trusted application through /dev/fpc_qsee.
 *
 * Wire shape (the Goodix worker's, with the FPC group id):
 *   request  "NXEA1\0\0\0" + u64 challenge + u32 uid + 4 pad   (24 bytes)
 *   reply    "NXER1\0\0\0" + s32 status + 4 pad                (16 bytes)
 *   then the 69-byte token, only when the status is zero.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fpc_qsee.h>
#include <linux/qsee_app.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define SOCKET_DIRECTORY "/run/fingerprint-enroll"
#define SOCKET_PATH SOCKET_DIRECTORY "/enroll.sock"
#define STATE_DIRECTORY "/var/lib/fpc-hatd"
#define STATE_PATH STATE_DIRECTORY "/state"
#define STATE_MAGIC "NXHS1\0\0\0"

#define KEYMASTER_NAME "keymaster64"
#define FPC_GROUP 3u
#define FPC_CMD_UNWRAP_KEY 5u

/* barbet's proven synthetic credential; the token MAC is what matters. */
static const uint8_t password[] = "0000";

#define TOKEN_SIZE 69u
#define KM_BUF_SIZE QSEE_APP_BUF_SIZE
#define CREDENTIAL_MAX 256u
#define DEADLINE_MS 10000

static volatile sig_atomic_t stopping;
static void stop(int sig) { (void)sig; stopping = 1; }

static int64_t ms(void)
{
	struct timespec t;
	if (clock_gettime(CLOCK_MONOTONIC, &t))
		return -1;
	return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static bool dead(int64_t start)
{
	int64_t now = ms();
	return now < 0 || now - start >= DEADLINE_MS;
}

static int write_all(int fd, const void *data, size_t size)
{
	const uint8_t *p = data;
	int64_t start = ms();
	while (size) {
		struct pollfd f = {.fd = fd, .events = POLLOUT};
		if (stopping || dead(start))
			return -ETIMEDOUT;
		if (poll(&f, 1, 100) <= 0)
			continue;
		ssize_t n = write(fd, p, size);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EPIPE;
		p += n;
		size -= n;
	}
	return 0;
}

static int read_all(int fd, void *data, size_t size)
{
	uint8_t *p = data;
	int64_t start = ms();
	while (size) {
		struct pollfd f = {.fd = fd, .events = POLLIN};
		if (stopping || dead(start))
			return -ETIMEDOUT;
		if (poll(&f, 1, 100) <= 0)
			continue;
		ssize_t n = read(fd, p, size);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			return -EPIPE;
		p += n;
		size -= n;
	}
	return 0;
}

static uint32_t get32(const uint8_t *p)
{ return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }

static void put32(uint8_t *p, uint32_t v)
{ for (unsigned i = 0; i < 4; i++) p[i] = v >> (8 * i); }

/* One keymaster command: write {app id + request}, read the zeroed reply
 * buffer. Returns the reply's status; on zero status the caller reads the
 * reply itself (the reply layouts differ per command). */
static int32_t km_send(int km, uint32_t app_id, const void *request,
		       size_t size, uint8_t *reply)
{
	uint8_t buf[4 + KM_BUF_SIZE];
	if (size > KM_BUF_SIZE)
		return -EMSGSIZE;
	memcpy(buf, &app_id, 4);
	memcpy(buf + 4, request, size);
	if (write(km, buf, 4 + size) < 0)
		return -errno;
	memset(reply, 0, KM_BUF_SIZE);
	if (read(km, reply, KM_BUF_SIZE) < 0)
		return -errno;
	return (int32_t)get32(reply);
}

/* Reply layouts with an {u32 offset, u32 length} payload pair. */
static int32_t km_payload(int km, uint32_t app_id, const void *request,
			  size_t size, uint8_t *reply, void *out,
			  size_t out_max, size_t *out_size)
{
	int32_t status = km_send(km, app_id, request, size, reply);
	if (status)
		return status;
	uint32_t off = get32(reply + 4), len = get32(reply + 8);
	if (off > KM_BUF_SIZE || len > KM_BUF_SIZE - off || len > out_max)
		return -EBADMSG;
	memcpy(out, reply + off, len);
	if (out_size)
		*out_size = len;
	return 0;
}

struct keymaster {
	int fd;
	uint32_t app_id;
};

/* The wrapped auth-token key. The 0x205 reply carries it at the fixed
 * offset 12 with its length at +8. */
static int32_t token_key(int km, uint32_t app_id, uint8_t *blob, size_t blob_max,
			 size_t *blob_size)
{
	uint8_t reply[KM_BUF_SIZE];
	uint32_t atk[2] = {0x205, 2};
	int32_t status = km_send(km, app_id, atk, sizeof(atk), reply);
	if (status)
		return status;
	uint32_t len = get32(reply + 8);
	if (len > KM_BUF_SIZE - 12 || len > blob_max)
		return -EBADMSG;
	memcpy(blob, reply + 12, len);
	*blob_size = len;
	return 0;
}

/* Install the token key into the FPC application: cmd (3,5) reads the
 * wrapped-key length from page+0xc and the blob from page+0x10. The page
 * lives in the command block's data; the application's own status lands in
 * the block's third word. */
static int install_token_key(int km, uint32_t app_id, int fpc)
{
	uint8_t blob[KM_BUF_SIZE];
	size_t blob_size = 0;
	int32_t status = token_key(km, app_id, blob, sizeof(blob), &blob_size);
	if (status)
		return status > 0 ? -EPROTO : status;

	struct fpc_qsee_cmd cmd = {0};
	cmd.size = 16 + blob_size;
	uint8_t *page = cmd.data;
	put32(page, FPC_GROUP);
	put32(page + 4, FPC_CMD_UNWRAP_KEY);
	put32(page + 8, 0);
	put32(page + 12, blob_size);
	memcpy(page + 16, blob, blob_size);
	explicit_bzero(blob, sizeof(blob));

	if (ioctl(fpc, FPC_QSEE_IOC_CMD, &cmd))
		return -errno;
	int32_t real = (int32_t)get32(page + 8);
	explicit_bzero(page, sizeof(cmd.data));
	if (real)
		return real > 0 ? -EPROTO : real;
	return 0;
}

struct credential {
	uint32_t uid;
	uint8_t handle[CREDENTIAL_MAX];
	size_t handle_size;
};

static int credential_load(struct credential *c)
{
	uint8_t buf[8 + 8 + CREDENTIAL_MAX];
	int fd = open(STATE_PATH, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return -errno;
	ssize_t n = read(fd, buf, sizeof(buf));
	close(fd);
	if (n < 16 || memcmp(buf, STATE_MAGIC, 8))
		return -EBADMSG;
	uint32_t uid = get32(buf + 8), size = get32(buf + 12);
	if (!size || size > CREDENTIAL_MAX)
		return -EBADMSG;
	c->uid = uid;
	c->handle_size = size;
	memcpy(c->handle, buf + 16, size);
	explicit_bzero(buf, sizeof(buf));
	return 0;
}

static void credential_save(const struct credential *c)
{
	mkdir(STATE_DIRECTORY, 0700);
	uint8_t buf[8 + 8 + CREDENTIAL_MAX];
	memcpy(buf, STATE_MAGIC, 8);
	put32(buf + 8, c->uid);
	put32(buf + 12, c->handle_size);
	memcpy(buf + 16, c->handle, c->handle_size);
	int fd = open(STATE_PATH, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
	if (fd >= 0) {
		if (write(fd, buf, 16 + c->handle_size) < 0)
			fprintf(stderr, "fpc-hatd: state save: %s\n", strerror(errno));
		close(fd);
	}
	explicit_bzero(buf, sizeof(buf));
}

static int32_t gk_enroll(int km, uint32_t app_id, struct credential *c)
{
	uint8_t reply[KM_BUF_SIZE];
	uint32_t words[8] = {0x1001, c->uid, 0, 0, 0, 0, 32, sizeof(password)};
	uint8_t request[32 + sizeof(password)];
	memcpy(request, words, 32);
	memcpy(request + 32, password, sizeof(password));
	int32_t status = km_payload(km, app_id, request, sizeof(request), reply,
				    c->handle, CREDENTIAL_MAX, &c->handle_size);
	if (status)
		return status;
	credential_save(c);
	return 0;
}

static int32_t gk_verify(int km, uint32_t app_id, const struct credential *c,
			 uint64_t challenge, uint8_t token[TOKEN_SIZE])
{
	uint8_t reply[KM_BUF_SIZE];
	uint32_t words[8] = {0x1002, c->uid};
	uint32_t hdl_off = 32, pw_off = 32 + (uint32_t)c->handle_size;
	uint8_t request[32 + CREDENTIAL_MAX + sizeof(password)];
	memcpy(words + 2, &challenge, 8);
	words[4] = hdl_off;
	words[5] = c->handle_size;
	words[6] = pw_off;
	words[7] = sizeof(password);
	memcpy(request, words, 32);
	memcpy(request + hdl_off, c->handle, c->handle_size);
	memcpy(request + pw_off, password, sizeof(password));
	size_t token_size = 0;
	int32_t status = km_payload(km, app_id, request, pw_off + sizeof(password),
				    reply, token, TOKEN_SIZE, &token_size);
	if (status)
		return status;
	if (token_size != TOKEN_SIZE)
		return -EBADMSG;
	return 0;
}

/* The version handshake the legacy commands want before anything else;
 * the proven flow runs it before every Gatekeeper exchange. */
static int32_t keymaster_handshake(struct keymaster *km)
{
	uint8_t reply[KM_BUF_SIZE];
	uint32_t version = 0x200;
	int32_t status = km_send(km->fd, km->app_id, &version, 4, reply);
	if (status)
		return status;
	uint32_t set_version[6] = {0x207, 4, 5, 4, 5, 0};
	return km_send(km->fd, km->app_id, set_version, sizeof(set_version), reply);
}

static int32_t make_hat(struct keymaster *km, int fpc, uint32_t uid_in,
			uint64_t challenge, uint8_t token[TOKEN_SIZE])
{
	int32_t status = keymaster_handshake(km);
	if (status) {
		fprintf(stderr, "fpc-hatd: handshake: %d\n", status);
		return status;
	}
	status = install_token_key(km->fd, km->app_id, fpc);
	if (status) {
		fprintf(stderr, "fpc-hatd: token key: %d\n", status);
		return status;
	}

	struct credential c = {0};
	c.uid = uid_in ? uid_in : 941003u;
	struct credential stored = {0};
	if (credential_load(&stored) || stored.uid != c.uid || !stored.handle_size)
		status = gk_enroll(km->fd, km->app_id, &c);
	else
		c = stored;
	if (status)
		return status;

	status = gk_verify(km->fd, km->app_id, &c, challenge, token);
	if (status) {
		/* A stale handle (the store moved underneath us): enroll
		 * once more and retry before giving up. */
		fprintf(stderr, "fpc-hatd: verify %d, re-enrolling\n", status);
		status = gk_enroll(km->fd, km->app_id, &c);
		if (status) {
			fprintf(stderr, "fpc-hatd: re-enroll: %d\n", status);
			return status;
		}
		status = gk_verify(km->fd, km->app_id, &c, challenge, token);
	}
	return status;
}

static void handle_connection(int conn, struct keymaster *km, int fpc)
{
	uint8_t request[24];
	if (read_all(conn, request, sizeof(request)) ||
	    memcmp(request, "NXEA1\0\0\0", 8))
		return;
	uint64_t challenge;
	memcpy(&challenge, request + 8, 8);
	uint32_t uid;
	memcpy(&uid, request + 16, 4);

	uint8_t token[TOKEN_SIZE] = {0};
	int32_t status = make_hat(km, fpc, uid, challenge, token);
	if (status)
		explicit_bzero(token, sizeof(token));
	fprintf(stderr, "fpc-hatd: uid %u challenge %016llx -> %d\n",
		uid, (unsigned long long)challenge, status);

	uint8_t reply[16] = "NXER1\0\0\0";
	put32(reply + 8, (uint32_t)status);
	if (!write_all(conn, reply, sizeof(reply)) && !status)
		write_all(conn, token, sizeof(token));
	explicit_bzero(token, sizeof(token));
}

int main(void)
{
	struct sigaction sa = {.sa_handler = stop};
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	mkdir(SOCKET_DIRECTORY, 0700);
	chmod(SOCKET_DIRECTORY, 0700);
	unlink(SOCKET_PATH);

	struct keymaster km = {.fd = -1};
	km.fd = open("/dev/qsee_app", O_RDWR | O_CLOEXEC);
	if (km.fd < 0) {
		fprintf(stderr, "fpc-hatd: /dev/qsee_app: %s\n", strerror(errno));
		return 1;
	}
	struct qsee_app_id id = {0};
	strcpy(id.name, KEYMASTER_NAME);
	if (ioctl(km.fd, QSEE_APP_GET_ID, &id) || !id.id) {
		fprintf(stderr, "fpc-hatd: keymaster64 not found\n");
		return 1;
	}
	km.app_id = id.id;

	int fpc = open("/dev/fpc_qsee", O_RDWR | O_CLOEXEC);
	if (fpc < 0) {
		fprintf(stderr, "fpc-hatd: /dev/fpc_qsee: %s\n", strerror(errno));
		return 1;
	}

	/* The application validates every signed token against the auth-token
	 * key, so install it once at boot: a reader operation must not depend
	 * on a HAT request having primed it first. */
	int32_t key_status = keymaster_handshake(&km);
	if (!key_status)
		key_status = install_token_key(km.fd, km.app_id, fpc);
	if (key_status)
		fprintf(stderr, "fpc-hatd: token key at startup: %d\n", key_status);
	else
		fprintf(stderr, "fpc-hatd: token key installed\n");

	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	struct sockaddr_un address = {.sun_family = AF_UNIX};
	memcpy(address.sun_path, SOCKET_PATH, sizeof(SOCKET_PATH));
	if (bind(listener, (struct sockaddr *)&address, sizeof(address))) {
		fprintf(stderr, "fpc-hatd: bind: %s\n", strerror(errno));
		return 1;
	}
	chmod(SOCKET_PATH, 0600);
	if (listen(listener, 4)) {
		fprintf(stderr, "fpc-hatd: listen: %s\n", strerror(errno));
		return 1;
	}
	fprintf(stderr, "fpc-hatd: serving %s (keymaster64 app %u)\n",
		SOCKET_PATH, km.app_id);

	while (!stopping) {
		int conn = accept(listener, NULL, NULL);
		if (conn < 0) {
			if (errno == EINTR)
				continue;
			return 1;
		}
		struct ucred peer;
		socklen_t n = sizeof(peer);
		if (getsockopt(conn, SOL_SOCKET, SO_PEERCRED, &peer, &n) || peer.uid) {
			fprintf(stderr, "fpc-hatd: non-root connection refused\n");
			close(conn);
			continue;
		}
		handle_connection(conn, &km, fpc);
		close(conn);
	}
	unlink(SOCKET_PATH);
	close(km.fd);
	close(fpc);
	return 0;
}
