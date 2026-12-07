/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* g3s-worker: Goodix G_OPTICAL_G3S optical sensor through its signed
 * Trustonic Kinibi 500a GP trusted app (UUID 05060000-0000-0000-0000-000000000000),
 * power/reset/IRQ through /dev/tee_fp, factory calibration read-only from
 * /var/lib/phonewave-fingerprint/calibration/cali_data.so.
 *
 * g3s-worker probe|open|list|enroll|verify|serve FIRMWARE, or delete FIRMWARE ID,
 * speaking the Phonewave fingerprint helper's UFW1/UFF1 protocol. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t worker_stopping;
static int control_fd = STDIN_FILENO;
static bool resident_serving;
static void resident_notify(const char *message);

#define GOODIX_NATIVE_GROUP 941003u
#include "../goodix/goodix-authorization.h"
#include "trustonic/mc_user.h"
#include "g3s-packets.h"

#define G3S_CALIBRATION "/var/lib/phonewave-fingerprint/calibration/cali_data.so"
#define G3S_RUNTIME     "/run/phonewave-fingerprint"
#define G3S_SOCKET      G3S_RUNTIME "/worker.sock"
#define G3S_RESET_NEEDED 1112

struct g3s {
	int fp, mc;
	uint32_t sid;
	uint8_t *persist_buf;
	size_t persist_len;
	bool persist_pending;
	bool powered, session, asleep, authenticating, broken;
	bool study_pending;
	uint8_t study_pkt[G3S_AUTH_DONE_SIZE];
	uint32_t ids[G3S_MAX_IDS], count;
	FILE *records;
};

static int64_t milliseconds(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void stop_worker(int sig) { (void)sig; worker_stopping = 1; }

static int worker_control(char *line, size_t size, int timeout_ms)
{
	size_t used = 0;
	int64_t end = milliseconds() + timeout_ms;
	while (!worker_stopping && used + 1 < size) {
		int64_t left = end - milliseconds();
		if (left <= 0) return -ETIMEDOUT;
		struct pollfd p = { .fd = control_fd, .events = POLLIN };
		if (resident_serving) resident_notify("WATCHDOG=1");
		int ready = poll(&p, 1, left > 1000 ? 1000 : (int)left);
		if (ready < 0 && errno == EINTR) continue;
		if (ready < 0 || p.revents & (POLLERR | POLLNVAL)) return -EIO;
		if (!ready) continue;
		char c;
		ssize_t n = read(control_fd, &c, 1);
		if (n < 0 && errno == EINTR) continue;
		if (n != 1) return -ECANCELED;
		if (c == '\n') { line[used] = 0; return 0; }
		if (c < ' ' || c > '~') return -EPROTO;
		line[used++] = c;
	}
	return worker_stopping ? -ECANCELED : -EMSGSIZE;
}

static int expect(const char *command, int timeout_ms)
{
	char line[16];
	int ret = worker_control(line, sizeof(line), timeout_ms);
	return ret ? ret : strcmp(line, command) ? -ECANCELED : 0;
}

static int record(struct g3s *g, const char *line)
{
	return fprintf(g->records, "%s\n", line) < 0 || fflush(g->records) ? -EPIPE : 0;
}

/* One GP invoke to the 0506 Goodix G3s TA. Returns TA result (>=0) or -errno. */
static int call(struct g3s *g, void *packet, size_t size)
{
	struct mc_ioctl_gp_invoke_command inv = { 0 };

	inv.session_id = g->sid;
	inv.command_id = 1;
	inv.operation.param_types = 0x3737; /* MEMREF_INOUT, VAL_INOUT, MEMREF_INOUT, VAL_INOUT */
	inv.operation.params[0].tmpref.buffer = (uint64_t)(uintptr_t)packet;
	inv.operation.params[0].tmpref.size = size;
	inv.operation.params[2].tmpref.buffer = (uint64_t)(uintptr_t)g->persist_buf;
	inv.operation.params[2].tmpref.size = g->persist_pending ? g->persist_len : G3S_PERSIST_BUF;
	inv.operation.params[3].value.b = g->persist_pending ? 1u : 0u;
	g->persist_pending = false;

	if (ioctl(g->mc, MC_IO_GP_INVOKE_COMMAND, &inv) < 0) {
		g->broken = true;
		return -errno;
	}
	if (inv.ret.value != 0) {
		fprintf(stderr, "G3s GP invoke failed: ret=0x%x origin=%u\n",
			inv.ret.value, inv.ret.origin);
		g->broken = true;
		return -EIO;
	}
	return (int)g3s_result(packet);
}

static int simple(struct g3s *g, uint32_t target, uint32_t cmd, size_t size)
{
	uint8_t p[G3S_SIMPLE_MAX] = { 0 };
	if (size > sizeof(p)) return -EMSGSIZE;
	g3s_header(p, target, cmd);
	int ret = call(g, p, size);
	explicit_bzero(p, size);
	return ret;
}

static int sensor_cmd(struct g3s *g, uint32_t cmd, size_t size)
{
	int ret = 0;
	for (unsigned attempt = 0; attempt < 4; attempt++) {
		ret = simple(g, 1002, cmd, size);
		if (ret != G3S_RESET_NEEDED && ret != 1119)
			break;
		if (ioctl(g->fp, TEE_FP_IOC_RESET) < 0)
			return -errno;
		usleep(20000);
	}
	return ret;
}

static int load_calibration(struct g3s *g)
{
	g->persist_buf = calloc(1, G3S_PERSIST_BUF);
	if (!g->persist_buf)
		return -ENOMEM;

	int fd = open(G3S_CALIBRATION, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0) {
		fprintf(stderr, "G3s calibration %s unavailable: %s\n",
			G3S_CALIBRATION, strerror(errno));
		return -errno;
	}
	struct stat st;
	if (fstat(fd, &st) < 0 || !S_ISREG(st.st_mode) || st.st_size <= 0 ||
	    (size_t)st.st_size > G3S_PERSIST_BUF) {
		close(fd);
		return -ENODATA;
	}
	size_t off = 0;
	while (off < (size_t)st.st_size) {
		ssize_t n = read(fd, g->persist_buf + off, (size_t)st.st_size - off);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) { close(fd); return -EIO; }
		off += (size_t)n;
	}
	close(fd);
	g->persist_len = off;
	g->persist_pending = true;
	return 0;
}

static int g3s_wake(struct g3s *g)
{
	if (!g->asleep)
		return 0;
	int ret = sensor_cmd(g, 9, G3S_WAKEUP_SIZE);
	if (!ret)
		g->asleep = false;
	return ret > 0 ? -EIO : ret;
}

static int g3s_open(struct g3s *g)
{
	g->fp = open("/dev/tee_fp", O_RDWR | O_CLOEXEC);
	if (g->fp < 0) return -errno;
	if (ioctl(g->fp, TEE_FP_IOC_ENABLE_POWER) < 0) return -errno;
	g->powered = true;
	/* Give sensor time to settle cleanly after power-up reset. */
	usleep(20000);

	int ret = load_calibration(g);
	if (ret) return ret;

	g->mc = open("/dev/mobicore-user", O_RDWR | O_CLOEXEC);
	if (g->mc < 0) return -errno;

	struct mc_ioctl_gp_initialize_context ctx = { 0 };
	if (ioctl(g->mc, MC_IO_GP_INITIALIZE_CONTEXT, &ctx) < 0 || ctx.ret.value != 0)
		return -EIO;

	struct mc_ioctl_gp_open_session os = { 0 };
	os.uuid.value[0] = 0x05;
	os.uuid.value[1] = 0x06;
	os.identity.login_type = LOGIN_PUBLIC;
	if (ioctl(g->mc, MC_IO_GP_OPEN_SESSION, &os) < 0 || os.ret.value != 0) {
		fprintf(stderr, "G3s GP open session failed: errno=%d ret=0x%x\n",
			errno, os.ret.value);
		return -EIO;
	}
	g->sid = os.session_id;
	g->session = true;

	int64_t start = milliseconds();
	ret = sensor_cmd(g, 9, G3S_WAKEUP_SIZE);
	if (!ret) ret = sensor_cmd(g, 0, G3S_INIT_DET_SIZE);
	if (!ret) ret = sensor_cmd(g, 1, G3S_DETECT_SIZE);
	if (!ret) {
		uint8_t p[G3S_SENSOR_INIT_SZ];
		g3s_sensor_init_packet(p, G3S_SCREEN_SDC);
		ret = call(g, p, sizeof(p));
		explicit_bzero(p, sizeof(p));
	}
	if (!ret) {
		uint8_t p[G3S_ALGO_INIT_SIZE];
		g3s_algo_init_packet(p);
		ret = call(g, p, sizeof(p));
		explicit_bzero(p, sizeof(p));
	}
	if (!ret) {
		uint8_t p[G3S_GROUP_SIZE];
		g3s_group_packet(p, GOODIX_NATIVE_GROUP);
		ret = call(g, p, sizeof(p));
		explicit_bzero(p, sizeof(p));
	}
	fprintf(stderr, "G3s session ready in %lld ms: %d\n",
		(long long)(milliseconds() - start), ret);
	return ret > 0 ? -EIO : ret;
}

static int g3s_list(struct g3s *g)
{
	uint8_t p[G3S_LIST_SIZE] = { 0 };
	g3s_header(p, 1000, 7);
	int ret = call(g, p, sizeof(p));
	if (!ret) ret = g3s_list_ids(p, g->ids, &g->count);
	return ret > 0 ? -EIO : ret;
}

static bool known(const struct g3s *g, uint32_t id)
{
	for (uint32_t i = 0; i < g->count; i++)
		if (g->ids[i] == id)
			return true;
	return false;
}

static void g3s_close(struct g3s *g)
{
	if (g->session && !g->broken) {
		if (g->authenticating)
			simple(g, 1000, 8, G3S_CANCEL_SIZE);
		if (!g->asleep)
			simple(g, 1002, 8, G3S_SLEEP_SIZE);
	}
	if (g->session && g->mc >= 0) {
		struct mc_ioctl_gp_close_session cs = { .session_id = g->sid };
		ioctl(g->mc, MC_IO_GP_CLOSE_SESSION, &cs);
	}
	if (g->mc >= 0) close(g->mc);
	if (g->persist_buf) {
		explicit_bzero(g->persist_buf, G3S_PERSIST_BUF);
		free(g->persist_buf);
	}
	if (g->fp >= 0) {
		if (g->powered) ioctl(g->fp, TEE_FP_IOC_DISABLE_POWER);
		close(g->fp);
	}
}

static int authorization(uint64_t challenge, uint8_t token[69], FILE *records)
{
	if (authorization_available())
		return worker_authorize(NULL, challenge, token);
	if (fprintf(records, "UFW1 challenge %llu\n", (unsigned long long)challenge) < 0 ||
	    fflush(records))
		return -EPIPE;
	char line[16];
	int ret = worker_control(line, sizeof(line), 30000);
	if (ret) return ret;
	if (strcmp(line, "hat")) return -ENOKEY;
	size_t used = 0;
	while (used < 69) {
		ssize_t n = read(control_fd, token + used, 69 - used);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -ENOKEY;
		used += (size_t)n;
	}
	return 0;
}

static int enroll_begin(struct g3s *g)
{
	uint8_t pre[G3S_PREENROLL_SIZE] = { 0 };
	g3s_header(pre, 1000, 2);
	int ret = call(g, pre, sizeof(pre));
	uint64_t challenge = g3s_get64(pre + 0x20);
	explicit_bzero(pre, sizeof(pre));
	if (!ret && !challenge) ret = -EPROTO;

	uint8_t token[69] = { 0 };
	if (!ret) ret = authorization(challenge, token, g->records);
	if (!ret) {
		uint8_t enr[G3S_ENROLL_SIZE];
		g3s_enroll_start_packet(enr, GOODIX_NATIVE_GROUP, token);
		ret = call(g, enr, sizeof(enr));
		explicit_bzero(enr, sizeof(enr));
	}
	explicit_bzero(token, sizeof(token));
	if (ret > 0) fprintf(stderr, "G3s enrollment start refused: %d\n", ret);
	return ret > 0 ? -EACCES : ret;
}

static int capture(struct g3s *g, bool enrolling)
{
	int ret = g3s_wake(g);
	if (ret) return ret;
	uint8_t p[G3S_CAPTURE_SIZE];
	g3s_capture_packet(p, enrolling ? 1u : 2u, 0);
	ret = call(g, p, sizeof(p));
	explicit_bzero(p, sizeof(p));
	return ret;
}

static bool enrollment_fatal(int status)
{
	return status == 1058 || status == 1059 || status == 1142 || status == 1182;
}

static int save_template(struct g3s *g, uint32_t id)
{
	uint8_t p[G3S_SAVE_SIZE];
	g3s_save_packet(p, GOODIX_NATIVE_GROUP, id);
	int ret = call(g, p, sizeof(p));
	explicit_bzero(p, sizeof(p));
	if (!ret) ret = simple(g, 1000, 4, G3S_POSTENROLL_SIZE);
	if (!ret) ret = g3s_list(g);
	if (!ret && !known(g, id)) ret = -EPROTO;
	return ret > 0 ? -EIO : ret;
}

static int enroll(struct g3s *g, uint32_t *result_id)
{
	if (g->count >= G3S_MAX_PRINTS) return -ENOSPC;
	int ret = enroll_begin(g);
	if (!ret) ret = record(g, "UFW1 prepared");
	uint32_t last = 100, total = 0;
	for (uint32_t attempt = 1; !ret && attempt <= 100; attempt++) {
		ret = expect("capture", 120000);
		if (ret) break;
		uint32_t code = 3, remaining = last, id = 0;
		int image = capture(g, true);
		if (image < 0) { ret = image; break; }
		ret = record(g, "UFW1 captured");
		if (!ret && !image) {
			uint8_t p[G3S_ENROLL_IMG_SIZE];
			g3s_enroll_image_packet(p);
			int added = call(g, p, sizeof(p));
			if (added < 0) {
				ret = added;
			} else if (!added) {
				ret = g3s_enrolled_sample(p, &remaining, &id);
				if (!ret && remaining > last) ret = -EPROTO;
				if (!ret) code = 0;
			} else if (enrollment_fatal(added)) {
				fprintf(stderr, "G3s enrollment ended by app: %d\n", added);
				ret = -EACCES;
			} else {
				fprintf(stderr, "G3s enrollment image refused: %d\n", added);
			}
			explicit_bzero(p, sizeof(p));
		} else if (!ret) {
			fprintf(stderr, "G3s capture failed: %d\n", image);
		}
		if (ret) break;
		bool final = !code && !remaining;
		if (!code && !total) total = remaining + 1;
		if (fprintf(g->records, "UFW1 sample %u %u %u %u\n",
			    code, remaining, final ? id : 0, total) < 0 ||
		    fflush(g->records)) {
			ret = -EPIPE;
			break;
		}
		ret = expect("finish", 30000);
		if (ret) break;
		if (final) {
			if (!id || known(g, id)) { ret = -EPROTO; break; }
			ret = save_template(g, id);
			if (!ret) *result_id = id;
			return ret;
		}
		last = remaining;
		ret = record(g, "UFW1 idle");
	}
	if (ret && !g->broken)
		simple(g, 1000, 8, G3S_CANCEL_SIZE);
	return ret ? ret : -ETIMEDOUT;
}

static int verify(struct g3s *g, uint32_t *code, uint32_t *result_id)
{
	if (!g->count) return -ENODATA;
	int ret = record(g, "UFW1 standby");
	if (!ret) ret = expect("activate", 86400000);
	if (!ret) {
		uint8_t p[G3S_AUTH_START_SIZE];
		g3s_auth_start_packet(p, GOODIX_NATIVE_GROUP);
		ret = call(g, p, sizeof(p));
		explicit_bzero(p, sizeof(p));
		if (!ret) g->authenticating = true;
		ret = ret > 0 ? -EIO : ret;
	}
	if (!ret) ret = record(g, "UFW1 prepared");
	if (!ret) ret = expect("capture", 30000);
	if (ret) return ret;

	*code = 3;
	*result_id = 0;
	int image = capture(g, false);
	if (image < 0) return image;
	ret = record(g, "UFW1 captured");
	if (!ret && !image) {
		uint8_t p[G3S_AUTH_IMG_SIZE];
		g3s_auth_image_packet(p, 0);
		int status = call(g, p, sizeof(p));
		uint32_t id = g3s_get32(p + G3S_AUTH_IMG_FID);
		if (status < 0) {
			ret = status;
		} else if (!status && id) {
			if (!known(g, id)) {
				ret = -EPROTO;
			} else {
				*code = 0;
				*result_id = id;
				g3s_auth_done_packet(g->study_pkt, p);
				g->study_pending = true;
			}
		} else {
			*code = status ? g3s_compare_code(status) : 1;
			fprintf(stderr, "G3s comparison: status=%d fid=%u\n", status, id);
		}
		explicit_bzero(p, sizeof(p));
	} else if (!ret) {
		fprintf(stderr, "G3s capture failed: %d\n", image);
	}
	if (!ret && fprintf(g->records, "UFW1 sample %u 0 %u 0\n", *code, *result_id) < 0)
		ret = -EPIPE;
	if (!ret && fflush(g->records))
		ret = -EPIPE;
	if (!ret)
		ret = expect("finish", 30000);
	return ret;
}

static int remove_print(struct g3s *g, uint32_t id)
{
	if (!known(g, id)) return -ENOENT;
	uint32_t before = g->count;
	uint8_t p[G3S_REMOVE_SIZE];
	g3s_remove_packet(p, GOODIX_NATIVE_GROUP, id);
	int ret = call(g, p, sizeof(p));
	explicit_bzero(p, sizeof(p));
	if (!ret) ret = g3s_list(g);
	if (!ret && (g->count + 1 != before || known(g, id))) ret = -EPROTO;
	return ret > 0 ? -EIO : ret;
}

static int passive(void)
{
	struct stat st;
	return !stat("/dev/mobicore-user", &st) && S_ISCHR(st.st_mode) &&
	       !stat("/dev/tee_fp", &st) && S_ISCHR(st.st_mode) ? 0 : -ENODEV;
}

static int g3s_settle(struct g3s *g)
{
	int ret = 0;
	if (g->authenticating) {
		ret = simple(g, 1000, 8, G3S_CANCEL_SIZE);
		g->authenticating = false;
	}
	if (!g->asleep) {
		int r = simple(g, 1002, 8, G3S_SLEEP_SIZE);
		if (!r) g->asleep = true;
		if (!ret) ret = r;
	}
	if (ret) g->broken = true;
	return ret;
}

static int operate(struct g3s *g, bool cold, const char *op, uint32_t identifier, FILE *records)
{
	int status;
	uint32_t code = 0, id = 0;
	bool cleaned = false, interactive = !strcmp(op, "enroll") || !strcmp(op, "verify");

	if (!strcmp(op, "probe") || !strcmp(op, "open")) {
		status = passive();
	} else {
		g->records = records;
		status = cold ? g3s_open(g) : 0;
		if (!status) status = g3s_list(g);
		if (!status) {
			if (!strcmp(op, "enroll")) status = enroll(g, &id);
			else if (!strcmp(op, "verify")) status = verify(g, &code, &id);
			else if (!strcmp(op, "delete")) status = remove_print(g, identifier);
		}
		if (!status && !strcmp(op, "list"))
			for (uint32_t i = 0; i < g->count; i++)
				fprintf(records, "UFF1 item %u\n", g->ids[i]);
		if (cold) { g3s_close(g); cleaned = true; }
		else cleaned = !g3s_settle(g);
		fprintf(stderr, "G3s worker operation=%s status=%d%s\n",
			op, status, cold ? "" : " (resident)");
	}
	if (cleaned && interactive && (fprintf(records, "UFW1 cleaned\n") < 0 || fflush(records)))
		status = -EPIPE;
	if (!cleaned && interactive)
		status = status ? status : -EIO;
	if (!status && (fprintf(records, "UFF1 result %u %u\n", code, id) < 0 || fflush(records)))
		status = -EPIPE;
	return status;
}

static void resident_notify(const char *message)
{
	const char *path = getenv("NOTIFY_SOCKET");
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	if (!path || !*path || strlen(path) >= sizeof(address.sun_path)) return;
	size_t length = strlen(path);
	memcpy(address.sun_path, path, length + 1);
	if (path[0] == '@') address.sun_path[0] = 0;
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		sendto(fd, message, strlen(message), MSG_NOSIGNAL, (struct sockaddr *)&address,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + length + 1));
		close(fd);
	}
}

static int resident_write(int fd, const void *data, size_t size)
{
	const uint8_t *bytes = data;
	while (size && !worker_stopping) {
		ssize_t n = send(fd, bytes, size, MSG_NOSIGNAL);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -1;
		bytes += n;
		size -= (size_t)n;
	}
	return size ? -1 : 0;
}

static int resident_request(char *line, const char **op, uint32_t *identifier)
{
	if (strncmp(line, "UFFC1 ", 6)) return -1;
	*op = line + 6;
	*identifier = 0;
	if (!strncmp(*op, "delete ", 7)) {
		const char *number = *op + 7;
		char *end;
		errno = 0;
		unsigned long v = strtoul(number, &end, 10);
		if (errno || *end || !v || v > UINT32_MAX || number[0] == '0') return -1;
		*op = "delete";
		*identifier = (uint32_t)v;
		return 0;
	}
	static const char *const allowed[] = { "probe", "open", "list", "enroll", "verify" };
	for (size_t i = 0; i < sizeof(allowed) / sizeof(*allowed); i++)
		if (!strcmp(*op, allowed[i])) return 0;
	return -1;
}

static bool runtime_private(void)
{
	struct stat d;
	return !lstat(G3S_RUNTIME, &d) && S_ISDIR(d.st_mode) && !d.st_uid && !(d.st_mode & 077);
}

static int resident_serve(void)
{
	if (!runtime_private()) return 1;
	int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	struct stat owned;
	bool bound = false;
	int ret = 1;
	if (listener < 0) return 1;
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	memcpy(address.sun_path, G3S_SOCKET, sizeof(G3S_SOCKET));
	struct g3s g = { .fp = -1, .mc = -1 };
	int64_t start = milliseconds();
	int opened = g3s_open(&g);
	if (!opened) opened = g3s_settle(&g);
	if (opened) {
		fprintf(stderr, "G3s resident session did not open: %s\n",
			strerror(opened < 0 ? -opened : EIO));
		goto done;
	}
	unlink(G3S_SOCKET);
	if (bind(listener, (struct sockaddr *)&address, sizeof(address)) || lstat(G3S_SOCKET, &owned))
		goto done;
	bound = true;
	if (chmod(G3S_SOCKET, 0600) || listen(listener, 4)) goto done;
	resident_serving = true;
	fprintf(stderr, "G3s resident session ready after %lld ms\n",
		(long long)(milliseconds() - start));
	resident_notify("READY=1\nSTATUS=Holding the G3s session; sensor asleep between requests");
	while (!worker_stopping) {
		resident_notify("WATCHDOG=1");
		if (g.broken) {
			fprintf(stderr, "G3s resident session failed: opening it again\n");
			g3s_close(&g);
			g = (struct g3s){ .fp = -1, .mc = -1 };
			if (g3s_open(&g) || g3s_settle(&g)) {
				fprintf(stderr, "G3s resident session did not open again\n");
				goto done;
			}
		}
		struct pollfd p = { .fd = listener, .events = POLLIN };
		int ready = poll(&p, 1, 1000);
		if (ready < 0 && errno == EINTR) continue;
		if (ready < 0 || p.revents & (POLLERR | POLLHUP | POLLNVAL)) goto done;
		if (!ready) continue;
		int client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
		if (client < 0) { if (errno == EINTR) continue; goto done; }
		struct ucred peer;
		socklen_t size = sizeof(peer);
		if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &size) ||
		    size != sizeof(peer) || peer.uid) {
			close(client);
			continue;
		}
		control_fd = client;
		char line[80];
		const char *op;
		uint32_t identifier;
		if (worker_control(line, sizeof(line), 2000) ||
		    resident_request(line, &op, &identifier)) {
			close(client);
			control_fd = STDIN_FILENO;
			continue;
		}
		FILE *records = fdopen(dup(client), "w");
		if (!records) { close(client); goto done; }
		(void)operate(&g, false, op, identifier, records);
		fclose(records);
		close(client);
		control_fd = STDIN_FILENO;
		if (g.study_pending) {
			g.study_pending = false;
			if (!g.broken)
				(void)call(&g, g.study_pkt, sizeof(g.study_pkt));
			explicit_bzero(g.study_pkt, sizeof(g.study_pkt));
		}
	}
	ret = 0;
done:
	resident_serving = false;
	close(listener);
	if (bound) {
		struct stat current;
		if (!lstat(G3S_SOCKET, &current) && current.st_dev == owned.st_dev &&
		    current.st_ino == owned.st_ino)
			unlink(G3S_SOCKET);
	}
	g3s_close(&g);
	return ret;
}

static int resident_connect(void)
{
	struct stat node, self, server;
	if (!runtime_private() || lstat(G3S_SOCKET, &node) || !S_ISSOCK(node.st_mode) ||
	    node.st_uid || (node.st_mode & 077))
		return -1;
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0) return -1;
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	memcpy(address.sun_path, G3S_SOCKET, sizeof(G3S_SOCKET));
	struct ucred peer;
	socklen_t size = sizeof(peer);
	char executable[80];
	if (connect(fd, (struct sockaddr *)&address, sizeof(address)) ||
	    getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &size) ||
	    size != sizeof(peer) || peer.uid || peer.pid <= 1)
		goto fail;
	snprintf(executable, sizeof(executable), "/proc/%d/exe", peer.pid);
	if (stat("/proc/self/exe", &self) || stat(executable, &server) ||
	    self.st_dev != server.st_dev || self.st_ino != server.st_ino)
		goto fail;
	return fd;
fail:
	close(fd);
	return -1;
}

static int resident_client(int fd, const char *op, const char *identifier, FILE *records)
{
	char request[80];
	int ret = 1, n = snprintf(request, sizeof(request), "UFFC1 %s%s%s\n", op,
				  identifier ? " " : "", identifier ? identifier : "");
	if (n <= 0 || n >= (int)sizeof(request) || resident_write(fd, request, (size_t)n))
		goto done;
	char received[16385] = { 0 };
	size_t total = 0;
	bool cancelled = false, interactive = !strcmp(op, "verify") || !strcmp(op, "enroll");
	int64_t deadline = INT64_MAX;
	for (;;) {
		if (worker_stopping && !cancelled) {
			shutdown(fd, SHUT_WR);
			cancelled = true;
			deadline = milliseconds() + 15000;
		}
		if (milliseconds() >= deadline) break;
		struct pollfd p[2] = {
			{ .fd = fd, .events = POLLIN },
			{ .fd = cancelled || !interactive ? -1 : STDIN_FILENO, .events = POLLIN },
		};
		int ready = poll(p, 2, 100);
		if (ready < 0 && errno == EINTR) continue;
		if (ready < 0 || p[0].revents & (POLLERR | POLLNVAL)) break;
		if (p[0].revents & (POLLIN | POLLHUP)) {
			char buffer[1024];
			ssize_t count = read(fd, buffer, sizeof(buffer));
			if (!count) {
				if (!cancelled && (!strncmp(received, "UFF1 result ", 12) ||
						   strstr(received, "\nUFF1 result ")))
					ret = 0;
				break;
			}
			if (count < 0) { if (errno == EINTR) continue; break; }
			if ((size_t)count > sizeof(received) - 1 - total) break;
			memcpy(received + total, buffer, (size_t)count);
			total += (size_t)count;
			if (fwrite(buffer, 1, (size_t)count, records) != (size_t)count ||
			    fflush(records))
				break;
		}
		if (p[1].revents & (POLLIN | POLLHUP)) {
			uint8_t buffer[256];
			ssize_t count = read(STDIN_FILENO, buffer, sizeof(buffer));
			if (count < 0 && errno == EINTR) continue;
			if (count <= 0) {
				shutdown(fd, SHUT_WR);
				cancelled = true;
				deadline = milliseconds() + 15000;
			} else {
				int failed = resident_write(fd, buffer, (size_t)count);
				explicit_bzero(buffer, sizeof(buffer));
				if (failed) break;
			}
		}
	}
done:
	shutdown(fd, SHUT_RDWR);
	close(fd);
	return ret;
}

static bool firmware_ok(const char *path)
{
	int fw = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	struct stat st;
	if (fw < 0) return false;
	bool bad = fstat(fw, &st) || !S_ISREG(st.st_mode) || st.st_uid ||
		   (st.st_mode & 022) || !st.st_size;
	close(fw);
	return !bad;
}

int main(int argc, char **argv)
{
	bool deleting = argc == 4 && !strcmp(argv[1], "delete");
	bool serving = argc == 3 && !strcmp(argv[1], "serve");
	if (geteuid() != 0 || (argc != 3 && !deleting)) return 2;
	const char *op = argv[1];
	if (strcmp(op, "probe") && strcmp(op, "open") && strcmp(op, "list") &&
	    strcmp(op, "enroll") && strcmp(op, "verify") && !deleting && !serving)
		return 2;
	if (prctl(PR_SET_DUMPABLE, 0) || !firmware_ok(argv[2])) return 2;
	uint32_t identifier = 0;
	if (deleting) {
		char *end;
		errno = 0;
		unsigned long v = strtoul(argv[3], &end, 10);
		if (errno || *end || !v || v > UINT32_MAX || argv[3][0] == '0') return 2;
		identifier = (uint32_t)v;
	}
	signal(SIGPIPE, SIG_IGN);
	struct sigaction stop = { .sa_handler = stop_worker };
	sigemptyset(&stop.sa_mask);
	sigaction(SIGTERM, &stop, NULL);
	sigaction(SIGINT, &stop, NULL);
	sigaction(SIGHUP, &stop, NULL);
	if (serving) return resident_serve();

	int fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 4);
	if (fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
	FILE *records = fdopen(fd, "w");
	if (!records) { close(fd); return 2; }
	int status;
	int resident = strcmp(op, "probe") && strcmp(op, "open") ? resident_connect() : -1;
	if (resident >= 0) {
		status = resident_client(resident, op, deleting ? argv[3] : NULL, records);
	} else {
		struct g3s g = { .fp = -1, .mc = -1 };
		status = operate(&g, true, op, identifier, records);
	}
	if (fclose(records)) status = 1;
	return status ? 1 : 0;
}
