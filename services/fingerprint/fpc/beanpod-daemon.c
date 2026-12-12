/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* Microtrust Beanpod iSEE TEE daemon: serves the VFS and UFS BSG RPMB relay
 * over /dev/beanpod_vfs, boots Soter via /dev/beanpod_ctl, preloads the
 * secure SPI driver TA (93feffccd8ca11e796c7c7a21acb4932) over /dev/tee0,
 * and signals systemd readiness.
 *
 * RPMB key programming is permanently refused (-EPERM). */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/bsg.h>
#include <linux/tee.h>
#include <pthread.h>
#include <scsi/sg.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#define BEANPOD_VFS_SIZE	0x80000u
#define BEANPOD_IOC_MAGIC	'T'
#define BEANPOD_IOC_INIT	_IO(BEANPOD_IOC_MAGIC, 0x10)

#define TZ_VFS_OPEN		0x11
#define TZ_VFS_READ		0x12
#define TZ_VFS_WRITE		0x13
#define TZ_VFS_IOCTL		0x14
#define TZ_VFS_CLOSE		0x15
#define TZ_VFS_TRUNC		0x16
#define TZ_VFS_UNLINK		0x17
#define TZ_VFS_LSEEK		0x18
#define TZ_VFS_RENAME		0x19
#define TZ_VFS_COPY		0x1a
#define TZ_VFS_MKDIR		0x21
#define TZ_VFS_RMDIR		0x22
#define TZ_VFS_OPENDIR		0x23
#define TZ_VFS_READDIR		0x24
#define TZ_VFS_CLOSEDIR		0x25
#define TZ_VFS_SETPROP		0x31
#define TZ_VFS_GETPROP		0x32
#define TZ_VFS_RPMB_OPEN	0x300
#define TZ_VFS_RPMB_GET_CNT	0x301
#define TZ_VFS_RPMB_PROG_KEY	0x302
#define TZ_VFS_RPMB_READ_OLD	0x303
#define TZ_VFS_RPMB_READ	0x304
#define TZ_VFS_RPMB_WRITE	0x305
#define TZ_VFS_RPMB_CLOSE	0x306
#define TZ_VFS_RPMB_CMD		0x310

#define RPMB_BSG_PATH		"/dev/bsg/0:0:0:49476"
#define RPMB_MSG_WRITE_KEY	0x0001u
#define RPMB_MSG_GET_CNT	0x0002u
#define RPMB_MSG_WRITE_DATA	0x0003u
#define RPMB_MSG_READ_DATA	0x0004u
#define RPMB_MSG_RESULT_READ	0x0005u

#define VFS_MAX_FDS		64
#define VFS_MAX_DIRS		32

struct vfs_fd_slot {
	int fd;
	bool used;
	bool is_rpmb;
};

static struct vfs_fd_slot g_fds[VFS_MAX_FDS];
static DIR *g_dirs[VFS_MAX_DIRS];

struct teei_vfs_cmd {
	int32_t func;
	int32_t cmd_size;
	union {
		struct { int32_t flags; int32_t mode; } open;
		struct { int32_t fd; int32_t count; } rw;
		struct { int32_t fd; int32_t cmd; int32_t arg; } ioctl;
		struct { int32_t fd; } close;
		struct { int32_t fd; int32_t length; } trunc;
		struct { int32_t fd; int32_t offset; int32_t origin; } lseek;
		struct { int32_t mode; } mkdir;
		struct { uint64_t p_dir; uint32_t read_count; } readdir;
		struct { uint64_t p_dir; } closedir;
		struct { int32_t fd; uint32_t req_len; uint32_t resp_len; } rpmb_cmd;
	} args;
};

static const char *g_vendor_thh = "/run/stock-firmware/vendor/thh";
static const char *g_data_thh = "/var/lib/beanpod-tee";
static volatile sig_atomic_t g_stop;

struct vendor_prop {
	char key[64];
	char val[128];
};

#define MAX_VENDOR_PROPS 32
static struct vendor_prop g_props[MAX_VENDOR_PROPS];
static size_t g_nprops;

static void set_vendor_prop(const char *key, const char *val)
{
	size_t klen = strlen(key);
	size_t vlen = strlen(val);

	if (klen >= sizeof(g_props[0].key))
		return;
	if (vlen >= sizeof(g_props[0].val))
		vlen = sizeof(g_props[0].val) - 1;
	for (size_t i = 0; i < g_nprops; i++) {
		if (!strcmp(g_props[i].key, key)) {
			memcpy(g_props[i].val, val, vlen);
			g_props[i].val[vlen] = '\0';
			return;
		}
	}
	if (g_nprops < MAX_VENDOR_PROPS) {
		memcpy(g_props[g_nprops].key, key, klen + 1);
		memcpy(g_props[g_nprops].val, val, vlen);
		g_props[g_nprops].val[vlen] = '\0';
		g_nprops++;
	}
}

static const char *find_vendor_prop(const char *key)
{
	for (size_t i = 0; i < g_nprops; i++) {
		if (!strcmp(g_props[i].key, key))
			return g_props[i].val;
	}
	return NULL;
}

/* Soter 5.10 model control queries Android build properties over VFS to
 * validate isee_model.json. Load the relevant ro.* properties from the
 * stock vendor build.prop sitting beside vendor/thh (last occurrence wins). */
static void load_vendor_props(void)
{
	static const char *const interesting[] = {
		"ro.board.platform",
		"ro.hardware",
		"ro.product.vendor.device",
		"ro.product.vendor.model",
		"ro.product.vendor.brand",
		"ro.product.vendor.name",
		"ro.product.device",
		"ro.product.model",
		"ro.product.brand",
		"ro.product.name",
		"ro.vendor.build.version.release",
		"ro.vendor.build.version.sdk",
		"ro.build.version.release",
		"ro.build.version.sdk",
	};
	char path[PATH_MAX];
	const char *slash = strrchr(g_vendor_thh, '/');
	if (!slash || slash == g_vendor_thh)
		return;
	size_t dir_len = (size_t)(slash - g_vendor_thh);
	if (dir_len + sizeof("/build.prop") > sizeof(path))
		return;
	memcpy(path, g_vendor_thh, dir_len);
	memcpy(path + dir_len, "/build.prop", sizeof("/build.prop"));

	FILE *f = fopen(path, "re");
	if (!f)
		return;

	char line[256];
	while (fgets(line, sizeof(line), f)) {
		if (line[0] == '#' || line[0] == '\n' || line[0] == '\r')
			continue;
		char *eq = strchr(line, '=');
		if (!eq)
			continue;
		*eq = '\0';
		char *val = eq + 1;
		size_t vlen = strlen(val);
		while (vlen > 0 && (val[vlen - 1] == '\n' || val[vlen - 1] == '\r'))
			val[--vlen] = '\0';
		for (size_t i = 0; i < sizeof(interesting) / sizeof(interesting[0]); i++) {
			if (!strcmp(line, interesting[i])) {
				set_vendor_prop(line, val);
				break;
			}
		}
	}
	fclose(f);
}

static const char *lookup_prop(const char *key)
{
	if (!key || !*key)
		return "";
	const char *v = find_vendor_prop(key);
	if (v)
		return v;
	if (!strcmp(key, "ro.hardware")) {
		v = find_vendor_prop("ro.board.platform");
		return v ? v : "mt6877";
	}
	if (!strcmp(key, "ro.product.device"))
		v = find_vendor_prop("ro.product.vendor.device");
	else if (!strcmp(key, "ro.product.model"))
		v = find_vendor_prop("ro.product.vendor.model");
	else if (!strcmp(key, "ro.product.brand"))
		v = find_vendor_prop("ro.product.vendor.brand");
	else if (!strcmp(key, "ro.product.name"))
		v = find_vendor_prop("ro.product.vendor.name");
	else if (!strcmp(key, "ro.build.version.release"))
		v = find_vendor_prop("ro.vendor.build.version.release");
	else if (!strcmp(key, "ro.build.version.sdk"))
		v = find_vendor_prop("ro.vendor.build.version.sdk");
	return v ? v : "";
}

static void on_signal(int sig)
{
	(void)sig;
	g_stop = 1;
}

static void sd_notify_str(const char *msg)
{
	const char *path = getenv("NOTIFY_SOCKET");
	struct sockaddr_un addr = { .sun_family = AF_UNIX };

	if (!path || !*path || strlen(path) >= sizeof(addr.sun_path))
		return;
	size_t len = strlen(path);
	memcpy(addr.sun_path, path, len + 1);
	if (path[0] == '@')
		addr.sun_path[0] = '\0';
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		sendto(fd, msg, strlen(msg), MSG_NOSIGNAL,
		       (const struct sockaddr *)&addr,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len + 1));
		close(fd);
	}
}

static bool path_safe(const char *rel)
{
	if (!rel || strstr(rel, ".."))
		return false;
	return true;
}

static int map_path(const char *in, char *out, size_t out_sz)
{
	const char *rel = NULL;
	const char *base = NULL;

	if (!in || !in[0])
		return -EINVAL;
	if (in[0] != '/') {
		base = g_vendor_thh;
		rel = in;
	} else if (!strncmp(in, "/vendor/thh/", 12)) {
		base = g_vendor_thh;
		rel = in + 12;
	} else if (!strcmp(in, "/vendor/thh")) {
		base = g_vendor_thh;
		rel = "";
	} else if (!strncmp(in, "/data/vendor/thh/", 17)) {
		base = g_data_thh;
		rel = in + 17;
	} else if (!strcmp(in, "/data/vendor/thh")) {
		base = g_data_thh;
		rel = "";
	} else if (!strncmp(in, "/mnt/vendor/persist/", 20)) {
		base = g_data_thh;
		rel = in + 12; /* maps to <g_data_thh>/persist/... */
	} else {
		return -EACCES;
	}

	if (!path_safe(rel))
		return -EACCES;
	int n = rel[0] ? snprintf(out, out_sz, "%s/%s", base, rel)
		       : snprintf(out, out_sz, "%s", base);
	if (n < 0 || (size_t)n >= out_sz)
		return -ENAMETOOLONG;
	return 0;
}

static void ensure_dirs(void)
{
	char path[512];
	const char *subs[] = {
		"", "system", "ta", "tee", "tee/tas", "tee_log",
		"persist", "persist/rpmb",
		"tee_00", "tee_01", "tee_02", "tee_03",
		"tee_04", "tee_05", "tee_06", "tee_07",
		"tee_08", "tee_09", "tee_0A", "tee_0B",
		"tee_0C", "tee_0D", "tee_0E", "tee_0F",
	};

	for (size_t i = 0; i < sizeof(subs) / sizeof(subs[0]); i++) {
		if (subs[i][0])
			snprintf(path, sizeof(path), "%s/%s", g_data_thh, subs[i]);
		else
			snprintf(path, sizeof(path), "%s", g_data_thh);
		mkdir(path, 0750);
	}
}

static int bsg_rpmb_cmd(int fd, uint8_t opcode, void *buf, uint32_t len)
{
	uint8_t cdb[12] = {
		opcode, 0xec, 0x00, 0x01, 0x00, 0x00,
		(uint8_t)(len >> 24), (uint8_t)(len >> 16),
		(uint8_t)(len >> 8), (uint8_t)len, 0x00, 0x00,
	};
	uint8_t sense[96] = { 0 };
	struct sg_io_v4 io = {
		.guard = 'Q',
		.protocol = BSG_PROTOCOL_SCSI,
		.subprotocol = BSG_SUB_PROTOCOL_SCSI_CMD,
		.request_len = sizeof(cdb),
		.request = (uintptr_t)cdb,
		.max_response_len = sizeof(sense),
		.response = (uintptr_t)sense,
		.timeout = 5000,
	};

	if (opcode == 0xb5) {
		io.dout_xfer_len = len;
		io.dout_xferp = (uintptr_t)buf;
	} else {
		io.din_xfer_len = len;
		io.din_xferp = (uintptr_t)buf;
	}
	if (ioctl(fd, SG_IO, &io) < 0)
		return -errno;
	if (io.device_status || io.transport_status || io.driver_status)
		return -EIO;
	return 0;
}

static int rpmb_get_counter(int fd, uint32_t *cnt_out)
{
	uint8_t req[512] = { 0 };
	uint8_t resp[512] = { 0 };
	int ret;

	req[510] = (uint8_t)(RPMB_MSG_GET_CNT >> 8);
	req[511] = (uint8_t)RPMB_MSG_GET_CNT;
	ret = bsg_rpmb_cmd(fd, 0xb5, req, sizeof(req));
	if (ret)
		return ret;
	ret = bsg_rpmb_cmd(fd, 0xa2, resp, sizeof(resp));
	if (ret)
		return ret;
	uint16_t res = ((uint16_t)resp[508] << 8) | resp[509];
	if (res)
		return -(int)res;
	uint32_t be_cnt;
	memcpy(&be_cnt, resp + 500, 4);
	*cnt_out = ntohl(be_cnt);
	return 0;
}

static int vfs_fd_alloc(int host_fd, bool is_rpmb)
{
	for (int i = 0; i < VFS_MAX_FDS; i++) {
		if (!g_fds[i].used) {
			g_fds[i].fd = host_fd;
			g_fds[i].used = true;
			g_fds[i].is_rpmb = is_rpmb;
			return i + 1;
		}
	}
	return -EMFILE;
}

static int vfs_fd_lookup(int32_t handle, bool is_rpmb)
{
	if (handle < 1 || handle > VFS_MAX_FDS)
		return -EBADF;
	struct vfs_fd_slot *s = &g_fds[handle - 1];
	if (!s->used || s->is_rpmb != is_rpmb)
		return -EBADF;
	return s->fd;
}

static int vfs_fd_close(int32_t handle, bool is_rpmb)
{
	if (handle < 1 || handle > VFS_MAX_FDS)
		return -EBADF;
	struct vfs_fd_slot *s = &g_fds[handle - 1];
	if (!s->used || s->is_rpmb != is_rpmb)
		return -EBADF;
	int fd = s->fd;
	s->used = false;
	s->fd = -1;
	s->is_rpmb = false;
	return close(fd) < 0 ? -errno : 0;
}

static uint64_t vfs_dir_alloc(DIR *d)
{
	for (int i = 0; i < VFS_MAX_DIRS; i++) {
		if (!g_dirs[i]) {
			g_dirs[i] = d;
			return (uint64_t)(i + 1);
		}
	}
	return 0;
}

static DIR *vfs_dir_lookup(uint64_t handle)
{
	if (handle < 1 || handle > VFS_MAX_DIRS)
		return NULL;
	return g_dirs[handle - 1];
}

static int vfs_dir_close(uint64_t handle)
{
	if (handle < 1 || handle > VFS_MAX_DIRS)
		return -EBADF;
	DIR *d = g_dirs[handle - 1];
	if (!d)
		return -EBADF;
	g_dirs[handle - 1] = NULL;
	return closedir(d) < 0 ? -errno : 0;
}

static void vfs_close_all(void)
{
	for (int i = 0; i < VFS_MAX_FDS; i++) {
		if (g_fds[i].used) {
			close(g_fds[i].fd);
			g_fds[i].used = false;
			g_fds[i].fd = -1;
		}
	}
	for (int i = 0; i < VFS_MAX_DIRS; i++) {
		if (g_dirs[i]) {
			closedir(g_dirs[i]);
			g_dirs[i] = NULL;
		}
	}
}

static const char *param_cstr(const uint8_t *buf, size_t max_len)
{
	if (!memchr(buf, '\0', max_len))
		return NULL;
	return (const char *)buf;
}

static int rpmb_read_blocks(int fd, uint8_t *param)
{
	uint32_t byte_len, blk_cnt;
	uint8_t req[512];
	uint16_t msg_type;
	int ret;

	memcpy(&byte_len, param, 4);
	if ((byte_len & 511u) != 0)
		return -EINVAL;
	blk_cnt = byte_len >> 9;
	if (blk_cnt == 0 || blk_cnt > 64)
		return -EINVAL;
	memcpy(req, param + 4, sizeof(req));
	msg_type = ((uint16_t)req[510] << 8) | req[511];
	if (msg_type != RPMB_MSG_READ_DATA)
		return -EPERM;
	req[506] = (uint8_t)(blk_cnt >> 8);
	req[507] = (uint8_t)blk_cnt;
	ret = bsg_rpmb_cmd(fd, 0xb5, req, sizeof(req));
	if (ret)
		return ret;
	ret = bsg_rpmb_cmd(fd, 0xa2, param + 4, blk_cnt * 512u);
	if (ret)
		return ret;
	uint8_t *last = param + 4 + (blk_cnt - 1) * 512u;
	uint16_t res = ((uint16_t)last[508] << 8) | last[509];
	return res ? (int)res : 0;
}

static int rpmb_write_blocks(int fd, uint8_t *param)
{
	uint8_t *frames = param + 4;
	uint16_t blk_cnt = ((uint16_t)frames[506] << 8) | frames[507];
	uint8_t result_req[512] = { 0 };
	uint8_t resp[512] = { 0 };
	int ret;

	if (blk_cnt == 0 || blk_cnt > 64)
		return -EINVAL;
	for (uint16_t i = 0; i < blk_cnt; i++) {
		const uint8_t *f = frames + (size_t)i * 512u;
		uint16_t msg_type = ((uint16_t)f[510] << 8) | f[511];
		if (msg_type != RPMB_MSG_WRITE_DATA)
			return -EPERM;
	}

	ret = bsg_rpmb_cmd(fd, 0xb5, frames, (uint32_t)blk_cnt * 512u);
	if (ret)
		return ret;
	result_req[510] = (uint8_t)(RPMB_MSG_RESULT_READ >> 8);
	result_req[511] = (uint8_t)RPMB_MSG_RESULT_READ;
	ret = bsg_rpmb_cmd(fd, 0xb5, result_req, sizeof(result_req));
	if (ret)
		return ret;
	ret = bsg_rpmb_cmd(fd, 0xa2, resp, sizeof(resp));
	if (ret)
		return ret;
	memcpy(frames, resp, sizeof(resp));
	uint16_t res = ((uint16_t)resp[508] << 8) | resp[509];
	return res ? (int)res : 0;
}

static int handle_vfs_request(uint8_t *buf)
{
	struct teei_vfs_cmd cmd;
	uint8_t *param = buf + 0x1000;
	const size_t param_cap = BEANPOD_VFS_SIZE - 0x1000;
	char p1[512], p2[512];
	int32_t ret = 0;
	int resp_len = 0x1000;

	memcpy(&cmd, buf, sizeof(cmd));

	switch (cmd.func) {
	case TZ_VFS_OPEN: {
		const char *s = param_cstr(param, 512);
		ret = s ? map_path(s, p1, sizeof(p1)) : -EINVAL;
		if (!ret) {
			int flags = (cmd.args.open.flags &
				     (O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC |
				      O_APPEND | O_NONBLOCK | O_SYNC)) |
				    O_CLOEXEC | O_NOFOLLOW;
			int fd = open(p1, flags, cmd.args.open.mode & 0777);
			if (fd < 0) {
				ret = -errno;
			} else {
				ret = vfs_fd_alloc(fd, false);
				if (ret < 0)
					close(fd);
			}
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_READ: {
		int fd = vfs_fd_lookup(cmd.args.rw.fd, false);
		if (fd < 0) {
			ret = fd;
		} else if (cmd.args.rw.count < 0) {
			ret = -EINVAL;
		} else {
			size_t cnt = (size_t)cmd.args.rw.count;
			if (cnt > param_cap)
				cnt = param_cap;
			ssize_t n = read(fd, param, cnt);
			ret = (n < 0) ? -errno : (int32_t)n;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = (ret > 0) ? (0x1000 + ret) : 0x1000;
		break;
	}
	case TZ_VFS_WRITE: {
		int fd = vfs_fd_lookup(cmd.args.rw.fd, false);
		if (fd < 0) {
			ret = fd;
		} else if (cmd.args.rw.count < 0) {
			ret = -EINVAL;
		} else {
			size_t cnt = (size_t)cmd.args.rw.count;
			if (cnt > param_cap)
				cnt = param_cap;
			ssize_t n = write(fd, param, cnt);
			ret = (n < 0) ? -errno : (int32_t)n;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_CLOSE:
		ret = vfs_fd_close(cmd.args.close.fd, false);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	case TZ_VFS_TRUNC: {
		int fd = vfs_fd_lookup(cmd.args.trunc.fd, false);
		if (fd < 0) {
			ret = fd;
		} else if (cmd.args.trunc.length < 0) {
			ret = -EINVAL;
		} else {
			ret = ftruncate(fd, cmd.args.trunc.length);
			if (ret < 0)
				ret = -errno;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_UNLINK: {
		const char *s = param_cstr(param, 512);
		ret = s ? map_path(s, p1, sizeof(p1)) : -EINVAL;
		if (!ret) {
			ret = unlink(p1);
			if (ret < 0)
				ret = -errno;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_LSEEK: {
		int fd = vfs_fd_lookup(cmd.args.lseek.fd, false);
		if (fd < 0) {
			ret = fd;
		} else {
			off_t off = lseek(fd, cmd.args.lseek.offset,
					  cmd.args.lseek.origin);
			ret = (off < 0) ? -errno : (int32_t)off;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_RENAME: {
		const char *s1 = param_cstr(param, 512);
		const char *s2 = NULL;
		if (s1) {
			size_t len1 = strlen(s1) + 1;
			s2 = param_cstr(param + len1, 512);
		}
		ret = (s1 && s2) ? map_path(s1, p1, sizeof(p1)) : -EINVAL;
		if (!ret)
			ret = map_path(s2, p2, sizeof(p2));
		if (!ret) {
			ret = rename(p1, p2);
			if (ret < 0)
				ret = -errno;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_MKDIR: {
		const char *s = param_cstr(param, 512);
		ret = s ? map_path(s, p1, sizeof(p1)) : -EINVAL;
		if (!ret) {
			ret = mkdir(p1, cmd.args.mkdir.mode & 0777);
			if (ret < 0)
				ret = -errno;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_RMDIR: {
		const char *s = param_cstr(param, 512);
		ret = s ? map_path(s, p1, sizeof(p1)) : -EINVAL;
		if (!ret) {
			ret = rmdir(p1);
			if (ret < 0)
				ret = -errno;
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_OPENDIR: {
		const char *s = param_cstr(param, 512);
		uint64_t pd = 0;
		if (s && !map_path(s, p1, sizeof(p1))) {
			DIR *d = opendir(p1);
			if (d) {
				pd = vfs_dir_alloc(d);
				if (!pd)
					closedir(d);
			}
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &pd, 8);
		break;
	}
	case TZ_VFS_READDIR: {
		DIR *d = vfs_dir_lookup(cmd.args.readdir.p_dir);
		uint32_t max_c = cmd.args.readdir.read_count;
		uint32_t cnt = 0;
		while (d && cnt < max_c &&
		       (cnt + 1) * sizeof(struct dirent) <= param_cap) {
			struct dirent *de = readdir(d);
			if (!de)
				break;
			memcpy(param + cnt * sizeof(struct dirent), de,
			       sizeof(struct dirent));
			cnt++;
		}
		ret = d ? (int32_t)cnt : -EBADF;
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = 0x1000 + (int)(cnt * sizeof(struct dirent));
		break;
	}
	case TZ_VFS_CLOSEDIR:
		ret = vfs_dir_close(cmd.args.closedir.p_dir);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	case TZ_VFS_GETPROP: {
		const char *key = param_cstr(param, 256);
		const char *val = lookup_prop(key);
		size_t vlen = strlen(val);
		memcpy(param, val, vlen + 1);
		ret = (int32_t)vlen;
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = 0x1000 + (int)vlen + 1;
		break;
	}
	case TZ_VFS_SETPROP:
		ret = 0;
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	case TZ_VFS_RPMB_OPEN: {
		int fd = open(RPMB_BSG_PATH, O_RDWR | O_CLOEXEC);
		if (fd < 0) {
			ret = -errno;
		} else {
			ret = vfs_fd_alloc(fd, true);
			if (ret < 0)
				close(fd);
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}
	case TZ_VFS_RPMB_GET_CNT: {
		int fd = vfs_fd_lookup(cmd.args.close.fd, true);
		uint32_t cnt = 0;
		ret = (fd < 0) ? fd : rpmb_get_counter(fd, &cnt);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		memcpy(param, &cnt, 4);
		resp_len = 0xa000;
		break;
	}
	case TZ_VFS_RPMB_READ_OLD:
	case TZ_VFS_RPMB_READ: {
		int fd = vfs_fd_lookup(cmd.args.close.fd, true);
		ret = (fd < 0) ? fd : rpmb_read_blocks(fd, param);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = 0xa000;
		break;
	}
	case TZ_VFS_RPMB_WRITE: {
		int fd = vfs_fd_lookup(cmd.args.close.fd, true);
		ret = (fd < 0) ? fd : rpmb_write_blocks(fd, param);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = 0xa000;
		break;
	}
	case TZ_VFS_RPMB_PROG_KEY:
		fprintf(stderr, "beanpod-daemon: refused RPMB_PROG_KEY\n");
		ret = -EPERM;
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	case TZ_VFS_RPMB_CLOSE:
		ret = vfs_fd_close(cmd.args.close.fd, true);
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	case TZ_VFS_RPMB_CMD: {
		int fd = vfs_fd_lookup(cmd.args.rpmb_cmd.fd, true);
		uint32_t req_len = cmd.args.rpmb_cmd.req_len;
		uint32_t out_len = cmd.args.rpmb_cmd.resp_len;
		if (fd < 0) {
			ret = fd;
		} else if (req_len < 2 || req_len > param_cap || out_len > param_cap) {
			ret = -EINVAL;
		} else {
			uint16_t subcmd;
			memcpy(&subcmd, param, 2);
			if (subcmd == 1) {
				/* Device info query (tee_rpmb_get_max_block). */
				if (out_len < 19) {
					ret = -EINVAL;
				} else {
					uint8_t info[19] = { 0 };
					info[16] = 0x1e;
					info[17] = 0x01;
					info[18] = 0x00;
					memcpy(param, info, sizeof(info));
					ret = 0;
				}
			} else if (subcmd == 0) {
				uint16_t nblocks = 1;
				if (req_len < 6 + 512) {
					ret = -EINVAL;
				} else {
					uint16_t hdr_blk;
					memcpy(&hdr_blk, param + 4, 2);
					if (hdr_blk)
						nblocks = hdr_blk;
					uint8_t frame[512];
					memcpy(frame, param + 6, sizeof(frame));
					uint16_t msg_type = ((uint16_t)frame[510] << 8) | frame[511];
					if (msg_type == RPMB_MSG_WRITE_KEY) {
						fprintf(stderr, "beanpod-daemon: refused RPMB_CMD WRITE_KEY\n");
						ret = -EPERM;
					} else if (msg_type == RPMB_MSG_GET_CNT) {
						ret = bsg_rpmb_cmd(fd, 0xb5, frame, 512);
						if (!ret)
							ret = bsg_rpmb_cmd(fd, 0xa2, param, 512);
					} else if (msg_type == RPMB_MSG_READ_DATA) {
						if ((size_t)nblocks * 512 > param_cap) {
							ret = -EINVAL;
						} else {
							ret = bsg_rpmb_cmd(fd, 0xb5, frame, 512);
							if (!ret)
								ret = bsg_rpmb_cmd(fd, 0xa2, param,
										   (uint32_t)nblocks * 512);
						}
					} else if (msg_type == RPMB_MSG_WRITE_DATA) {
						uint8_t res_req[512] = { 0 };
						res_req[510] = (uint8_t)(RPMB_MSG_RESULT_READ >> 8);
						res_req[511] = (uint8_t)RPMB_MSG_RESULT_READ;
						ret = bsg_rpmb_cmd(fd, 0xb5, frame, 512);
						if (!ret)
							ret = bsg_rpmb_cmd(fd, 0xb5, res_req, 512);
						if (!ret)
							ret = bsg_rpmb_cmd(fd, 0xa2, param, 512);
					} else {
						ret = -EINVAL;
					}
				}
			} else {
				ret = -EINVAL;
			}
		}
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		resp_len = 0xa000;
		break;
	}
	default:
		ret = -ENOSYS;
		memset(buf, 0, 0x1000);
		memcpy(buf, &ret, 4);
		break;
	}

	return resp_len;
}

static void *vfs_thread(void *arg)
{
	int vfs_fd = *(int *)arg;
	uint8_t *buf = calloc(1, BEANPOD_VFS_SIZE);

	if (!buf)
		return NULL;

	sigset_t unblk;
	sigemptyset(&unblk);
	sigaddset(&unblk, SIGUSR1);
	pthread_sigmask(SIG_UNBLOCK, &unblk, NULL);

	while (!g_stop) {
		ssize_t n = read(vfs_fd, buf, BEANPOD_VFS_SIZE);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			fprintf(stderr, "beanpod-daemon: vfs read: %s\n", strerror(errno));
			break;
		}
		if (n < (ssize_t)sizeof(struct teei_vfs_cmd))
			continue;
		int resp_len = handle_vfs_request(buf);
		ssize_t w = write(vfs_fd, buf, (size_t)resp_len);
		if (w < 0) {
			fprintf(stderr, "beanpod-daemon: vfs write: %s\n", strerror(errno));
			break;
		}
	}

	vfs_close_all();
	free(buf);
	return NULL;
}

static int preload_ta(int tee_fd, const uint8_t uuid[16], const char *name)
{
	struct {
		struct tee_ioctl_open_session_arg arg;
		struct tee_ioctl_param params[4];
	} ob = { 0 };
	struct tee_ioctl_buf_data bd = {
		.buf_ptr = (uintptr_t)&ob,
		.buf_len = sizeof(ob),
	};

	memcpy(ob.arg.uuid, uuid, 16);
	ob.arg.clnt_login = TEE_IOCTL_LOGIN_PUBLIC;
	ob.arg.num_params = 4;
	if (ioctl(tee_fd, TEE_IOC_OPEN_SESSION, &bd) < 0) {
		fprintf(stderr, "beanpod-daemon: open %s ioctl: %s\n",
			name, strerror(errno));
		return -errno;
	}
	if (ob.arg.ret != 0) {
		fprintf(stderr, "beanpod-daemon: open %s failed: ret=0x%x orig=%u\n",
			name, ob.arg.ret, ob.arg.ret_origin);
		return -EIO;
	}
	fprintf(stderr, "beanpod-daemon: loaded %s (session=0x%x)\n",
		name, ob.arg.session);
	return 0;
}

int main(int argc, char **argv)
{
	if (argc > 1 && argv[1][0])
		g_vendor_thh = argv[1];
	if (argc > 2 && argv[2][0])
		g_data_thh = argv[2];

	struct sigaction sa = { 0 };
	sa.sa_handler = on_signal;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGUSR1, &sa, NULL);
	signal(SIGPIPE, SIG_IGN);

	sigset_t stop_mask, wait_mask;
	sigemptyset(&stop_mask);
	sigaddset(&stop_mask, SIGTERM);
	sigaddset(&stop_mask, SIGINT);
	sigaddset(&stop_mask, SIGUSR1);
	pthread_sigmask(SIG_BLOCK, &stop_mask, &wait_mask);
	sigdelset(&wait_mask, SIGTERM);
	sigdelset(&wait_mask, SIGINT);

	ensure_dirs();
	load_vendor_props();

	int vfs_fd = open("/dev/beanpod_vfs", O_RDWR | O_CLOEXEC);
	if (vfs_fd < 0) {
		fprintf(stderr, "beanpod-daemon: open /dev/beanpod_vfs: %s\n",
			strerror(errno));
		return 1;
	}

	pthread_t thr;
	if (pthread_create(&thr, NULL, vfs_thread, &vfs_fd) != 0) {
		fprintf(stderr, "beanpod-daemon: pthread_create failed\n");
		close(vfs_fd);
		return 1;
	}

	int ret = 1;
	int tee_fd = -1;
	int ctl_fd = open("/dev/beanpod_ctl", O_RDWR | O_CLOEXEC);
	if (ctl_fd < 0) {
		fprintf(stderr, "beanpod-daemon: open /dev/beanpod_ctl: %s\n",
			strerror(errno));
		goto stop_vfs;
	}
	if (ioctl(ctl_fd, BEANPOD_IOC_INIT) < 0) {
		fprintf(stderr, "beanpod-daemon: BEANPOD_IOC_INIT: %s\n",
			strerror(errno));
		close(ctl_fd);
		goto stop_vfs;
	}
	close(ctl_fd);

	tee_fd = open("/dev/tee0", O_RDWR | O_CLOEXEC);
	if (tee_fd < 0) {
		fprintf(stderr, "beanpod-daemon: open /dev/tee0: %s\n",
			strerror(errno));
		goto stop_vfs;
	}

	/* Preload Soter secure SPI driver TA and keep its session open. */
	static const uint8_t spi_uuid[16] = {
		0x93, 0xfe, 0xff, 0xcc, 0xd8, 0xca, 0x11, 0xe7,
		0x96, 0xc7, 0xc7, 0xa2, 0x1a, 0xcb, 0x49, 0x32,
	};
	if (preload_ta(tee_fd, spi_uuid, "spi-drv") < 0)
		goto stop_vfs;

	sd_notify_str("READY=1");
	while (!g_stop)
		sigsuspend(&wait_mask);
	ret = 0;

stop_vfs:
	g_stop = 1;
	if (tee_fd >= 0)
		close(tee_fd);
	pthread_kill(thr, SIGUSR1);
	pthread_join(thr, NULL);
	close(vfs_fd);
	return ret;
}
