/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* The G3s app in Trustonic Kinibi 500a: one GP session through
 * /dev/mobicore-user. The factory calibration goes with the first command. */
#ifndef G3S_TRUSTONIC_H
#define G3S_TRUSTONIC_H
#include "trustonic/mc_user.h"

#define G3S_TEE_NODE    "/dev/mobicore-user"
#define G3S_GROUP       GOODIX_NATIVE_GROUP
#define G3S_CALIBRATION "/var/lib/phonewave-fingerprint/calibration/cali_data.so"

struct g3s_tee {
	int mc;
	uint32_t sid;
	uint8_t *persist_buf;
	size_t persist_len;
	bool persist_pending, session;
};
#define G3S_TEE_INIT { .mc = -1 }

/* One GP invoke to the 0506 Goodix G3s TA. Returns TA result (>=0) or -errno. */
static int g3s_tee_call(struct g3s_tee *t, void *packet, size_t size)
{
	struct mc_ioctl_gp_invoke_command inv = { 0 };

	inv.session_id = t->sid;
	inv.command_id = 1;
	inv.operation.param_types = 0x3737; /* MEMREF_INOUT, VAL_INOUT, MEMREF_INOUT, VAL_INOUT */
	inv.operation.params[0].tmpref.buffer = (uint64_t)(uintptr_t)packet;
	inv.operation.params[0].tmpref.size = size;
	inv.operation.params[2].tmpref.buffer = (uint64_t)(uintptr_t)t->persist_buf;
	inv.operation.params[2].tmpref.size = t->persist_pending ? t->persist_len : G3S_PERSIST_BUF;
	inv.operation.params[3].value.b = t->persist_pending ? 1u : 0u;
	t->persist_pending = false;

	if (ioctl(t->mc, MC_IO_GP_INVOKE_COMMAND, &inv) < 0)
		return -errno;
	if (inv.ret.value != 0) {
		fprintf(stderr, "G3s GP invoke failed: ret=0x%x origin=%u\n",
			inv.ret.value, inv.ret.origin);
		return -EIO;
	}
	return (int)g3s_result(packet);
}

static int load_calibration(struct g3s_tee *t)
{
	t->persist_buf = calloc(1, G3S_PERSIST_BUF);
	if (!t->persist_buf)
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
		ssize_t n = read(fd, t->persist_buf + off, (size_t)st.st_size - off);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) { close(fd); return -EIO; }
		off += (size_t)n;
	}
	close(fd);
	t->persist_len = off;
	t->persist_pending = true;
	return 0;
}

/* trustonic-daemon loaded the app from the same file at boot. */
static int g3s_tee_open(struct g3s_tee *t, const char *firmware)
{
	(void)firmware;
	int ret = load_calibration(t);
	if (ret) return ret;

	t->mc = open(G3S_TEE_NODE, O_RDWR | O_CLOEXEC);
	if (t->mc < 0) return -errno;

	struct mc_ioctl_gp_initialize_context ctx = { 0 };
	if (ioctl(t->mc, MC_IO_GP_INITIALIZE_CONTEXT, &ctx) < 0 || ctx.ret.value != 0)
		return -EIO;

	struct mc_ioctl_gp_open_session os = { 0 };
	os.uuid.value[0] = 0x05;
	os.uuid.value[1] = 0x06;
	os.identity.login_type = LOGIN_PUBLIC;
	if (ioctl(t->mc, MC_IO_GP_OPEN_SESSION, &os) < 0 || os.ret.value != 0) {
		fprintf(stderr, "G3s GP open session failed: errno=%d ret=0x%x\n",
			errno, os.ret.value);
		return -EIO;
	}
	t->sid = os.session_id;
	t->session = true;
	return 0;
}

static bool g3s_tee_ready(const struct g3s_tee *t) { return t->session; }

/* The app's files travel in its commands here. */
static int g3s_tee_files(struct g3s_tee *t, bool serve)
{
	(void)t; (void)serve;
	return 0;
}

static void g3s_tee_close(struct g3s_tee *t)
{
	if (t->session && t->mc >= 0) {
		struct mc_ioctl_gp_close_session cs = { .session_id = t->sid };
		ioctl(t->mc, MC_IO_GP_CLOSE_SESSION, &cs);
	}
	if (t->mc >= 0) close(t->mc);
	if (t->persist_buf) {
		explicit_bzero(t->persist_buf, G3S_PERSIST_BUF);
		free(t->persist_buf);
	}
	*t = (struct g3s_tee)G3S_TEE_INIT;
}
#endif
