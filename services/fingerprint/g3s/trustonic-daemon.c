/* SPDX-License-Identifier: GPL-2.0-only */
/* trustonic-daemon: minimal Trustonic Kinibi 500a admin, FSD2/STH2 secure
 * storage, and secure-driver preloader for MediaTek devices.
 *
 * Usage: trustonic-daemon REGISTRY_DIR STORE_DIR [SEED_STORE1]
 *
 * Serves MC_DRV_GET_TRUSTLET requests from REGISTRY_DIR, runs the FSD2
 * partition service (STH2 UUID 07050501000000000000000000000020) backed by
 * STORE_DIR/Store_<pid>.tf (seeding Store_1.tf once from SEED_STORE1 if
 * missing, leaving /persist untouched), preloads secure drivers (*.drbin)
 * in REGISTRY_DIR, and signals systemd READY=1. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include "trustonic/mc_user.h"
#include "trustonic/mc_admin.h"

#define FSD2_DCI_LEN        0x000ca2f4U
#define FSD2_WORKSPACE_LEN  0x000c92c0U
#define FSD2_INSTR_MAX      0x00000fa0U
#define FSD2_MAX_PARTITIONS 16U

struct __attribute__((packed)) fsd2_dci {
	uint32_t cmd;                           /* 0x0000 */
	uint32_t sector_size;                   /* 0x0004 */
	uint32_t workspace_size;                /* 0x0008 */
	uint32_t sync_count;                    /* 0x000c */
	uint32_t status[FSD2_MAX_PARTITIONS];   /* 0x0010 */
	uint32_t sectors[FSD2_MAX_PARTITIONS];  /* 0x0050 */
	uint32_t instr_size;                    /* 0x0090 */
	uint8_t  instr[FSD2_INSTR_MAX];         /* 0x0094 */
	uint8_t  workspace[FSD2_WORKSPACE_LEN]; /* 0x1034 */
};

_Static_assert(sizeof(struct fsd2_dci) == FSD2_DCI_LEN, "fsd2_dci size mismatch");

static volatile sig_atomic_t stopping;
static const char *reg_dir;
static const char *store_dir;
static int admin_fd = -1;
static volatile int fsd2_ready;

static void handle_signal(int sig)
{
	(void)sig;
	stopping = 1;
}

static void sd_notify_msg(const char *msg)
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
		       (struct sockaddr *)&addr,
		       (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len + 1));
		close(fd);
	}
}

static uint32_t errno_to_tee(int err)
{
	switch (err) {
	case 0:      return 0;
	case ENOENT: return 0xffff0008U;
	case ENOMEM: return 0xffff000cU;
	case ENOSPC: return 0xffff3041U;
	case EACCES: return 0xf0100003U;
	default:     return 0xffff0006U;
	}
}

static uint8_t *read_file_all(const char *path, size_t *out_len)
{
	int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	struct stat st;

	if (fd < 0)
		return NULL;
	if (fstat(fd, &st) < 0 || !S_ISREG(st.st_mode) || st.st_size <= 0 ||
	    st.st_size > 32 * 1024 * 1024) {
		close(fd);
		return NULL;
	}
	uint8_t *buf = malloc((size_t)st.st_size);
	if (!buf) {
		close(fd);
		return NULL;
	}
	size_t off = 0;
	while (off < (size_t)st.st_size) {
		ssize_t n = read(fd, buf + off, (size_t)st.st_size - off);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			free(buf);
			close(fd);
			return NULL;
		}
		off += (size_t)n;
	}
	close(fd);
	*out_len = (size_t)st.st_size;
	return buf;
}

static int seed_store1(const char *seed_path)
{
	char dst[512], tmp[528];
	struct stat st;

	if (!seed_path || !*seed_path)
		return 0;
	snprintf(dst, sizeof(dst), "%s/Store_1.tf", store_dir);
	if (stat(dst, &st) == 0 && st.st_size > 0)
		return 0;

	size_t len = 0;
	uint8_t *buf = read_file_all(seed_path, &len);
	if (!buf) {
		fprintf(stderr, "trustonic-daemon: seed %s unavailable: %s\n",
			seed_path, strerror(errno));
		return -errno;
	}
	snprintf(tmp, sizeof(tmp), "%s/.Store_1.tf.tmp", store_dir);
	int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
	if (fd < 0) {
		int e = errno;
		free(buf);
		return -e;
	}
	size_t off = 0;
	while (off < len) {
		ssize_t n = write(fd, buf + off, len - off);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			int e = n < 0 ? errno : EIO;
			close(fd);
			unlink(tmp);
			free(buf);
			return -e;
		}
		off += (size_t)n;
	}
	int err = fsync(fd) < 0 ? errno : 0;
	close(fd);
	free(buf);
	if (err || rename(tmp, dst) < 0) {
		int e = err ? err : errno;
		unlink(tmp);
		return -e;
	}
	fprintf(stderr, "trustonic-daemon: seeded %s (%zu bytes)\n", dst, len);
	return 0;
}

static void *admin_thread(void *arg)
{
	(void)arg;
	while (!stopping) {
		struct mc_admin_request req = { 0 };
		struct mc_admin_response resp = { 0 };
		char hex[33], path[512];
		uint8_t *blob = NULL;
		size_t blen = 0;

		if (ioctl(admin_fd, MC_ADMIN_IO_GET_DRIVER_REQUEST, &req) < 0) {
			if (errno == EINTR)
				continue;
			if (!stopping)
				fprintf(stderr, "trustonic-daemon: GET_DRIVER_REQUEST: %s\n",
					strerror(errno));
			break;
		}
		for (int i = 0; i < 16; i++)
			sprintf(hex + i * 2, "%02x", req.uuid.value[i]);
		hex[32] = '\0';

		resp.request_id = req.request_id;
		if (req.command == MC_DRV_GET_TRUSTLET) {
			snprintf(path, sizeof(path), "%s/%s.tabin", reg_dir, hex);
			blob = read_file_all(path, &blen);
			if (!blob) {
				snprintf(path, sizeof(path), "%s/%s.tlbin", reg_dir, hex);
				blob = read_file_all(path, &blen);
			}
			if (!blob) {
				resp.error_no = ENOENT;
			} else {
				resp.error_no = 0;
				resp.service_type = 3;
				resp.length = (uint32_t)blen;
			}
		} else {
			resp.error_no = EINVAL;
		}

		if (write(admin_fd, &resp, sizeof(resp)) != (ssize_t)sizeof(resp)) {
			free(blob);
			continue;
		}
		if (blob && blen) {
			ssize_t w = write(admin_fd, blob, blen);
			if (w != (ssize_t)blen)
				fprintf(stderr, "trustonic-daemon: short blob write for %s\n", hex);
			free(blob);
		}
	}
	return NULL;
}

static void fsd2_exec(struct fsd2_dci *dci, FILE *fps[FSD2_MAX_PARTITIONS],
		      uint32_t sector_size)
{
	uint32_t len = dci->instr_size;
	uint32_t idx = 0;

	dci->sync_count = 0;
	memset(dci->status, 0, sizeof(dci->status));
	memset(dci->sectors, 0, sizeof(dci->sectors));

	while (idx + 4 <= len && idx + 4 <= FSD2_INSTR_MAX) {
		uint32_t w0;
		memcpy(&w0, dci->instr + idx, 4);
		uint32_t op = w0 & 0xfU;
		uint32_t pid = (w0 >> 4) & 0xfU;
		uint32_t next_idx = idx + 4;
		if (op == 3 || op == 4)
			next_idx = idx + 12;
		else if (op == 5)
			next_idx = idx + 8;

		if (next_idx > len || next_idx > FSD2_INSTR_MAX)
			break;

		if (dci->status[pid] != 0) {
			idx = next_idx;
			continue;
		}

		char path[512];
		snprintf(path, sizeof(path), "%s/Store_%u.tf", store_dir, pid);
		uint32_t err = 0;

		switch (op) {
		case 1: { /* CREATE */
			if (fps[pid]) {
				fclose(fps[pid]);
				fps[pid] = NULL;
			}
			int fd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
			if (fd < 0) {
				err = errno_to_tee(errno);
			} else {
				fsync(fd);
				fps[pid] = fdopen(fd, "r+b");
				if (!fps[pid]) {
					err = errno_to_tee(errno);
					close(fd);
				}
			}
			break;
		}
		case 2: { /* OPEN */
			if (!fps[pid]) {
				int fd = open(path, O_RDWR | O_CLOEXEC);
				if (fd < 0) {
					err = errno_to_tee(errno);
					break;
				}
				fps[pid] = fdopen(fd, "r+b");
				if (!fps[pid]) {
					err = errno_to_tee(errno);
					close(fd);
					break;
				}
			}
			struct stat st;
			if (fstat(fileno(fps[pid]), &st) == 0 && sector_size > 0)
				dci->sectors[pid] = (uint32_t)(st.st_size / sector_size);
			else
				err = errno_to_tee(errno);
			break;
		}
		case 3: { /* READ */
			uint32_t sid, woff;
			memcpy(&sid, dci->instr + idx + 4, 4);
			memcpy(&woff, dci->instr + idx + 8, 4);
			if (!fps[pid] || !sector_size || woff > FSD2_WORKSPACE_LEN ||
			    sector_size > FSD2_WORKSPACE_LEN - woff) {
				err = 0xffff0006U;
			} else if (fseeko(fps[pid], (off_t)sid * sector_size, SEEK_SET) != 0) {
				err = 0xffff0007U;
			} else if (fread(dci->workspace + woff, 1, sector_size, fps[pid]) != sector_size) {
				err = feof(fps[pid]) ? 0xffff0008U : errno_to_tee(errno);
			}
			break;
		}
		case 4: { /* WRITE */
			uint32_t sid, woff;
			memcpy(&sid, dci->instr + idx + 4, 4);
			memcpy(&woff, dci->instr + idx + 8, 4);
			if (!fps[pid] || !sector_size || woff > FSD2_WORKSPACE_LEN ||
			    sector_size > FSD2_WORKSPACE_LEN - woff) {
				err = 0xffff0006U;
			} else if (fseeko(fps[pid], (off_t)sid * sector_size, SEEK_SET) != 0) {
				err = 0xffff0007U;
			} else if (fwrite(dci->workspace + woff, 1, sector_size, fps[pid]) != sector_size) {
				err = errno_to_tee(errno);
			}
			break;
		}
		case 5: { /* RESIZE */
			uint32_t new_sectors;
			memcpy(&new_sectors, dci->instr + idx + 4, 4);
			if (!fps[pid] || !sector_size) {
				err = 0xffff0006U;
			} else {
				fflush(fps[pid]);
				if (ftruncate(fileno(fps[pid]), (off_t)new_sectors * sector_size) != 0)
					err = errno_to_tee(errno);
			}
			break;
		}
		case 6: { /* SYNC */
			if (!fps[pid])
				err = 0xffff0006U;
			else if (fflush(fps[pid]) != 0 || fsync(fileno(fps[pid])) != 0)
				err = errno_to_tee(errno);
			else
				dci->sync_count++;
			break;
		}
		case 7: { /* CLOSE */
			if (fps[pid]) {
				fclose(fps[pid]);
				fps[pid] = NULL;
			}
			break;
		}
		case 8: { /* DESTROY */
			if (fps[pid]) {
				fclose(fps[pid]);
				fps[pid] = NULL;
			}
			if (unlink(path) != 0)
				err = errno_to_tee(errno);
			break;
		}
		default:
			err = 0xffff0006U;
			break;
		}

		dci->status[pid] = err;
		idx = next_idx;
	}
}

static void *fsd2_thread(void *arg)
{
	(void)arg;
	int fd = open("/dev/mobicore-user", O_RDWR | O_CLOEXEC);
	if (fd < 0) {
		fprintf(stderr, "trustonic-daemon: open /dev/mobicore-user: %s\n",
			strerror(errno));
		fsd2_ready = -1;
		return NULL;
	}

	void *raw = NULL;
	if (posix_memalign(&raw, 4096, FSD2_DCI_LEN) != 0 || !raw) {
		close(fd);
		fsd2_ready = -1;
		return NULL;
	}
	memset(raw, 0, FSD2_DCI_LEN);
	struct fsd2_dci *dci = (struct fsd2_dci *)raw;
	dci->workspace_size = FSD2_WORKSPACE_LEN;

	static const uint8_t sth2_uuid[16] = {
		0x07, 0x05, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00,
		0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20
	};
	struct mc_ioctl_open_session os = { 0 };
	memcpy(os.uuid.value, sth2_uuid, 16);
	os.is_gp_uuid = 0;
	os.tci = (uint64_t)(uintptr_t)dci;
	os.tcilen = FSD2_DCI_LEN;

	if (ioctl(fd, MC_IO_OPEN_SESSION, &os) < 0) {
		fprintf(stderr, "trustonic-daemon: STH2 open failed: %s\n",
			strerror(errno));
		free(raw);
		close(fd);
		fsd2_ready = -1;
		return NULL;
	}
	fsd2_ready = 1;

	FILE *fps[FSD2_MAX_PARTITIONS] = { 0 };
	uint32_t sector_size = 0;

	while (!stopping) {
		struct mc_ioctl_wait w = { .sid = os.sid, .timeout = -2 };
		if (ioctl(fd, MC_IO_WAIT, &w) < 0) {
			if (errno == EINTR)
				continue;
			if (!stopping)
				fprintf(stderr, "trustonic-daemon: STH2 wait: %s\n",
					strerror(errno));
			break;
		}
		if (sector_size == 0)
			sector_size = dci->sector_size;
		fsd2_exec(dci, fps, sector_size);
		dci->cmd = 0;
		if (ioctl(fd, MC_IO_NOTIFY, (unsigned long)os.sid) < 0) {
			if (!stopping)
				fprintf(stderr, "trustonic-daemon: STH2 notify: %s\n",
					strerror(errno));
			break;
		}
	}

	for (unsigned i = 0; i < FSD2_MAX_PARTITIONS; i++)
		if (fps[i])
			fclose(fps[i]);
	ioctl(fd, MC_IO_CLOSE_SESSION, (unsigned long)os.sid);
	free(raw);
	close(fd);
	return NULL;
}

static int load_driver_file(const char *name)
{
	char path[512];
	size_t len = 0;

	snprintf(path, sizeof(path), "%s/%s", reg_dir, name);
	uint8_t *buf = read_file_all(path, &len);
	if (!buf)
		return 0;

	struct mc_admin_load_info info = { 0 };
	info.address = (uint64_t)(uintptr_t)buf;
	info.length = (uint32_t)len;
	if (len >= 0x28)
		memcpy(info.uuid.value, buf + 0x18, 16);

	int r = ioctl(admin_fd, MC_ADMIN_IO_LOAD_DRIVER, &info);
	if (r < 0)
		fprintf(stderr, "trustonic-daemon: load %s failed: %s\n",
			name, strerror(errno));
	else
		fprintf(stderr, "trustonic-daemon: loaded %s (%zu bytes)\n",
			name, len);
	free(buf);
	return r;
}

static int cmp_strp(const void *a, const void *b)
{
	return strcmp(*(const char *const *)a, *(const char *const *)b);
}

static void preload_drivers(void)
{
	/* Dependency order: utils (020f), sec (0512*), then any remaining .drbin. */
	static const char *const priority[] = {
		"020f0000000000000000000000000000.drbin",
		"05120000000000000000000000000000.drbin",
		"05120000000000000000000000000001.drbin",
	};
	for (size_t i = 0; i < sizeof(priority) / sizeof(*priority); i++)
		load_driver_file(priority[i]);

	DIR *d = opendir(reg_dir);
	if (!d)
		return;
	char *names[64];
	size_t count = 0;
	struct dirent *de;
	while ((de = readdir(d)) != NULL && count < 64) {
		size_t n = strlen(de->d_name);
		if (n < 7 || strcmp(de->d_name + n - 6, ".drbin") != 0)
			continue;
		bool seen = false;
		for (size_t i = 0; i < sizeof(priority) / sizeof(*priority); i++)
			if (strcmp(de->d_name, priority[i]) == 0)
				seen = true;
		if (!seen)
			names[count++] = strdup(de->d_name);
	}
	closedir(d);
	qsort(names, count, sizeof(*names), cmp_strp);
	for (size_t i = 0; i < count; i++) {
		if (names[i]) {
			load_driver_file(names[i]);
			free(names[i]);
		}
	}
}

int main(int argc, char **argv)
{
	if (argc < 3 || argc > 4) {
		fprintf(stderr, "Usage: %s REGISTRY_DIR STORE_DIR [SEED_STORE1]\n", argv[0]);
		return 2;
	}
	reg_dir = argv[1];
	store_dir = argv[2];
	const char *seed_path = argc == 4 ? argv[3] : NULL;

	signal(SIGPIPE, SIG_IGN);
	struct sigaction sa = { .sa_handler = handle_signal };
	sigemptyset(&sa.sa_mask);
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	(void)seed_store1(seed_path);

	admin_fd = open("/dev/mobicore", O_RDWR | O_CLOEXEC);
	if (admin_fd < 0) {
		fprintf(stderr, "trustonic-daemon: open /dev/mobicore: %s\n",
			strerror(errno));
		return 1;
	}
	struct mc_admin_driver_info dinfo = { 0 };
	if (ioctl(admin_fd, MC_ADMIN_IO_GET_INFO, &dinfo) < 0)
		fprintf(stderr, "trustonic-daemon: GET_INFO: %s\n", strerror(errno));

	pthread_t th_admin, th_fsd2;
	if (pthread_create(&th_admin, NULL, admin_thread, NULL) != 0)
		return 1;
	usleep(50000);

	if (pthread_create(&th_fsd2, NULL, fsd2_thread, NULL) != 0)
		return 1;
	for (int i = 0; i < 100 && fsd2_ready == 0; i++)
		usleep(20000);
	if (fsd2_ready <= 0) {
		fprintf(stderr, "trustonic-daemon: FSD2 did not start\n");
		return 1;
	}
	usleep(100000);

	preload_drivers();
	sd_notify_msg("READY=1\nSTATUS=Serving Trustonic TEE registry and STH2 storage");

	while (!stopping)
		pause();

	close(admin_fd);
	return 0;
}
