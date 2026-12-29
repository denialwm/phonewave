/* Standalone test client for npud.
 *   npud-test WEIGHTS.bin [INPUT.bin EXPECTED.bin] [TW TH] [RUNS]
 *   npud-test --denoise [TW TH] [RUNS]
 */
#define _GNU_SOURCE
#include "npud-proto.h"

#include <errno.h>
#include <linux/dma-buf.h>
#include <linux/futex.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static int read_full(int fd, void *buf, size_t len)
{
	uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = recv(fd, p, len, 0);
		if (n <= 0)
			return n < 0 ? -errno : -EPIPE;
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static int write_full(int fd, const void *buf, size_t len)
{
	const uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = send(fd, p, len, MSG_NOSIGNAL);
		if (n < 0)
			return -errno;
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static int recv_rsp_fds(int fd, struct npud_rsp *rsp, int *fds, int max_fds, int *got_fds)
{
	struct iovec iov = {.iov_base = rsp, .iov_len = sizeof(*rsp)};
	union {
		char buf[CMSG_SPACE(sizeof(int) * 4)];
		struct cmsghdr align;
	} cbuf;
	struct msghdr msg;
	memset(&msg, 0, sizeof(msg));
	msg.msg_iov = &iov;
	msg.msg_iovlen = 1;
	msg.msg_control = cbuf.buf;
	msg.msg_controllen = sizeof(cbuf.buf);
	ssize_t n = recvmsg(fd, &msg, 0);
	if (n <= 0)
		return n < 0 ? -errno : -EPIPE;
	if ((size_t)n < sizeof(*rsp)) {
		int rc = read_full(fd, (uint8_t *)rsp + n, sizeof(*rsp) - (size_t)n);
		if (rc < 0)
			return rc;
	}
	int nf = 0;
	for (struct cmsghdr *cm = CMSG_FIRSTHDR(&msg); cm; cm = CMSG_NXTHDR(&msg, cm)) {
		if (cm->cmsg_level == SOL_SOCKET && cm->cmsg_type == SCM_RIGHTS) {
			int count = (int)((cm->cmsg_len - CMSG_LEN(0)) / sizeof(int));
			if (count > max_fds)
				count = max_fds;
			memcpy(fds, CMSG_DATA(cm), (size_t)count * sizeof(int));
			nf = count;
		}
	}
	if (got_fds)
		*got_fds = nf;
	return 0;
}

static void *slurp(const char *path, size_t *sz)
{
	FILE *f = fopen(path, "rb");
	if (!f) {
		perror(path);
		exit(1);
	}
	fseek(f, 0, SEEK_END);
	*sz = (size_t)ftell(f);
	fseek(f, 0, SEEK_SET);
	void *p = malloc(*sz ? *sz : 1);
	if (!p || fread(p, 1, *sz, f) != *sz) {
		perror(path);
		exit(1);
	}
	fclose(f);
	return p;
}

static void cpu_sync(int fd, int end, int write)
{
	struct dma_buf_sync s = {
		.flags = (end ? DMA_BUF_SYNC_END : DMA_BUF_SYNC_START) |
			 (write ? DMA_BUF_SYNC_WRITE : DMA_BUF_SYNC_READ),
	};
	ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
}

static uint16_t f32_to_f16(float x)
{
	uint32_t u;
	memcpy(&u, &x, sizeof(u));
	uint32_t sign = (u >> 16) & 0x8000u;
	int32_t exp = (int32_t)((u >> 23) & 0xffu) - 127 + 15;
	uint32_t mant = u & 0x7fffffu;
	if (exp <= 0)
		return (uint16_t)sign;
	if (exp >= 31)
		return (uint16_t)(sign | 0x7c00u);
	return (uint16_t)(sign | ((uint32_t)exp << 10) | ((mant + 0x1000u) >> 13));
}

static float f16_to_f32(uint16_t h)
{
	uint32_t sign = ((uint32_t)(h & 0x8000u)) << 16;
	uint32_t exp = (h >> 10) & 0x1fu;
	uint32_t mant = h & 0x3ffu;
	uint32_t u;
	if (exp == 0) {
		if (mant == 0) {
			u = sign;
		} else {
			float v = ldexpf((float)mant, -24);
			return sign ? -v : v;
		}
	} else if (exp == 31) {
		u = sign | 0x7f800000u | (mant << 13);
	} else {
		u = sign | ((exp + 112u) << 23) | (mant << 13);
	}
	float f;
	memcpy(&f, &u, sizeof(f));
	return f;
}

static int run_denoise_test(int argc, char **argv)
{
	uint32_t tw = (argc >= 4) ? (uint32_t)atoi(argv[2]) : 512u;
	uint32_t th = (argc >= 4) ? (uint32_t)atoi(argv[3]) : 512u;
	int runs = (argc >= 5) ? atoi(argv[4]) : 5;

	int fd = socket(AF_UNIX, SOCK_STREAM, 0);
	struct sockaddr_un addr;
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	addr.sun_path[0] = '\0';
	memcpy(addr.sun_path + 1, NPUD_SOCK_NAME, strlen(NPUD_SOCK_NAME));
	socklen_t alen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + strlen(NPUD_SOCK_NAME));
	if (connect(fd, (struct sockaddr *)&addr, alen) < 0) {
		perror("connect @denial-npud");
		return 1;
	}

	struct npud_req req = {.op = NPUD_OP_INIT_DENOISE, .flags = 0, .tw = tw, .th = th};
	struct npud_rsp rsp;
	int fds[3] = {-1, -1, -1}, nfds = 0;
	if (write_full(fd, &req, sizeof(req)) < 0 ||
	    recv_rsp_fds(fd, &rsp, fds, 3, &nfds) < 0 || rsp.status != 0 || nfds != 3) {
		fprintf(stderr, "INIT_DENOISE %ux%u failed: status=%d nfds=%d\n",
			tw, th, rsp.status, nfds);
		return 1;
	}
	printf("INIT_DENOISE %ux%u ok in %.1f ms: in=%llu out=%llu\n",
	       tw, th, rsp.time_ns / 1e6,
	       (unsigned long long)rsp.tensor_bytes, (unsigned long long)rsp.head_bytes);

	uint16_t *inmap = mmap(NULL, rsp.alloc_tensor, PROT_READ | PROT_WRITE, MAP_SHARED, fds[0], 0);
	uint16_t *outmap = mmap(NULL, rsp.alloc_head, PROT_READ | PROT_WRITE, MAP_SHARED, fds[1], 0);
	struct npud_doorbell *db = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fds[2], 0);
	if (inmap == MAP_FAILED || outmap == MAP_FAILED || db == MAP_FAILED) {
		perror("mmap");
		return 1;
	}

	/* Fill with a deterministic smooth gradient + synthetic noise */
	size_t npix = (size_t)tw * th;
	uint32_t rng = 0x12345678u;
	cpu_sync(fds[0], 0, 1);
	for (uint32_t y = 0; y < th; y++) {
		for (uint32_t x = 0; x < tw; x++) {
			size_t idx = ((size_t)y * tw + x) * 3u;
			float base[3] = {
				0.2f + 0.5f * ((float)x / (float)tw),
				0.25f + 0.45f * ((float)y / (float)th),
				0.3f + 0.3f * (1.0f - (float)x / (float)tw),
			};
			for (int c = 0; c < 3; c++) {
				rng = rng * 1664525u + 1013904223u;
				float n = ((float)((int32_t)(rng >> 16) - 32768) / 32768.0f) * 0.08f;
				float v = base[c] + n;
				if (v < 0.0f) v = 0.0f;
				if (v > 1.0f) v = 1.0f;
				inmap[idx + c] = f32_to_f16(v);
			}
		}
	}
	cpu_sync(fds[0], 1, 1);

	double sum_ms = 0.0, best_ms = 1e9;
	uint32_t seq = 0;
	for (int r = 0; r < runs; r++) {
		seq++;
		__atomic_store_n(&db->slot, 0u, __ATOMIC_RELAXED);
		__atomic_store_n(&db->req_seq, seq, __ATOMIC_SEQ_CST);
		if (__atomic_load_n(&db->daemon_sleeping, __ATOMIC_SEQ_CST))
			syscall(SYS_futex, &db->req_seq, FUTEX_WAKE, 1, NULL, NULL, 0);

		while (__atomic_load_n(&db->rsp_seq, __ATOMIC_ACQUIRE) != seq) {
			__atomic_store_n(&db->client_sleeping, 1u, __ATOMIC_SEQ_CST);
			if (__atomic_load_n(&db->rsp_seq, __ATOMIC_SEQ_CST) != seq)
				syscall(SYS_futex, &db->rsp_seq, FUTEX_WAIT, seq - 1u, NULL, NULL, 0);
			__atomic_store_n(&db->client_sleeping, 0u, __ATOMIC_RELEASE);
		}
		if (db->status != 0) {
			fprintf(stderr, "DENOISE run %d failed: status=%d\n", r, db->status);
			return 1;
		}
		double ms = db->time_ns / 1e6;
		if (r > 0 || runs == 1) {
			sum_ms += ms;
			if (ms < best_ms)
				best_ms = ms;
		}
	}
	int counted = runs > 1 ? runs - 1 : 1;

	cpu_sync(fds[1], 0, 0);
	double in_sq = 0.0, out_sq = 0.0;
	size_t non_finite = 0;
	for (uint32_t y = 0; y < th; y++) {
		for (uint32_t x = 0; x < tw; x++) {
			size_t idx = ((size_t)y * tw + x) * 3u;
			float base[3] = {
				0.2f + 0.5f * ((float)x / (float)tw),
				0.25f + 0.45f * ((float)y / (float)th),
				0.3f + 0.3f * (1.0f - (float)x / (float)tw),
			};
			for (int c = 0; c < 3; c++) {
				float iv = f16_to_f32(inmap[idx + c]);
				float ov = f16_to_f32(outmap[idx + c]);
				if (!isfinite(ov)) {
					non_finite++;
				} else {
					double di = iv - base[c];
					double do_ = ov - base[c];
					in_sq += di * di;
					out_sq += do_ * do_;
				}
			}
		}
	}
	cpu_sync(fds[1], 1, 0);
	double in_rmse = sqrt(in_sq / (double)(npix * 3u)) * 255.0;
	double out_rmse = sqrt(out_sq / (double)(npix * 3u)) * 255.0;
	printf("DENOISE %ux%u (%d timed): mean %.2f ms, best %.2f ms; RMSE %.2f -> %.2f (non_finite=%zu)\n",
	       tw, th, counted, sum_ms / counted, best_ms, in_rmse, out_rmse, non_finite);

	__atomic_store_n(&db->stop, 1u, __ATOMIC_RELEASE);
	__atomic_fetch_add(&db->req_seq, 1u, __ATOMIC_RELEASE);
	syscall(SYS_futex, &db->req_seq, FUTEX_WAKE, 1, NULL, NULL, 0);
	munmap(db, 4096);
	munmap(inmap, rsp.alloc_tensor);
	munmap(outmap, rsp.alloc_head);
	close(fds[0]);
	close(fds[1]);
	close(fds[2]);
	close(fd);
	return non_finite ? 1 : 0;
}

int main(int argc, char **argv)
{
	if (argc >= 2 && strcmp(argv[1], "--denoise") == 0)
		return run_denoise_test(argc, argv);
	if (argc < 2) {
		fprintf(stderr, "usage: npud-test WEIGHTS.bin [INPUT.bin EXPECTED.bin] [TW TH] [RUNS]\n"
				"       npud-test --denoise [TW TH] [RUNS]\n");
		return 2;
	}
	size_t wsz;
	void *weights = slurp(argv[1], &wsz);
	if (wsz != NPUD_FSR4_WEIGHTS_SIZE) {
		fprintf(stderr, "weights must be %u bytes (got %zu)\n", NPUD_FSR4_WEIGHTS_SIZE, wsz);
		return 1;
	}
	const char *in_path = (argc >= 4 && argv[2][0] && strcmp(argv[2], "-") != 0) ? argv[2] : NULL;
	const char *exp_path = (argc >= 4 && argv[3][0] && strcmp(argv[3], "-") != 0) ? argv[3] : NULL;
	uint32_t tw = (argc >= 6) ? (uint32_t)atoi(argv[4]) : 960;
	uint32_t th = (argc >= 6) ? (uint32_t)atoi(argv[5]) : 540;
	int runs = (argc >= 7) ? atoi(argv[6]) : 10;

	int fd = socket(AF_UNIX, SOCK_STREAM, 0);
	struct sockaddr_un addr;
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	addr.sun_path[0] = '\0';
	memcpy(addr.sun_path + 1, NPUD_SOCK_NAME, strlen(NPUD_SOCK_NAME));
	socklen_t alen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + strlen(NPUD_SOCK_NAME));
	if (connect(fd, (struct sockaddr *)&addr, alen) < 0) {
		perror("connect @denial-fsr4-npu");
		return 1;
	}

	struct npud_req req = {.op = NPUD_OP_PING};
	struct npud_rsp rsp;
	if (write_full(fd, &req, sizeof(req)) < 0 || recv_rsp_fds(fd, &rsp, NULL, 0, NULL) < 0) {
		fprintf(stderr, "PING failed\n");
		return 1;
	}
	printf("PING ok: proto v%u\n", rsp.version);

	req.op = NPUD_OP_INIT_FSR4;
	req.flags = NPUD_FSR4_WEIGHTS_SIZE;
	req.tw = tw;
	req.th = th;
	if (write_full(fd, &req, sizeof(req)) < 0 ||
	    write_full(fd, weights, NPUD_FSR4_WEIGHTS_SIZE) < 0) {
		fprintf(stderr, "INIT send failed\n");
		return 1;
	}
	int fds[2] = {-1, -1}, nfds = 0;
	if (recv_rsp_fds(fd, &rsp, fds, 2, &nfds) < 0 || rsp.status != 0 || nfds != 2) {
		fprintf(stderr, "INIT failed: status=%d nfds=%d\n", rsp.status, nfds);
		return 1;
	}
	printf("INIT %ux%u ok in %.1f ms: tensor=%llu (alloc %llu, fd %d) head=%llu (alloc %llu, fd %d)\n",
	       tw, th, rsp.time_ns / 1e6,
	       (unsigned long long)rsp.tensor_bytes, (unsigned long long)rsp.alloc_tensor, fds[0],
	       (unsigned long long)rsp.head_bytes, (unsigned long long)rsp.alloc_head, fds[1]);

	uint64_t tensor_bytes = rsp.tensor_bytes, head_bytes = rsp.head_bytes;
	uint64_t alloc_tensor = rsp.alloc_tensor, alloc_head = rsp.alloc_head;
	void *inmap = mmap(NULL, alloc_tensor, PROT_READ | PROT_WRITE, MAP_SHARED, fds[0], 0);
	void *outmap = mmap(NULL, alloc_head, PROT_READ | PROT_WRITE, MAP_SHARED, fds[1], 0);
	if (inmap == MAP_FAILED || outmap == MAP_FAILED) {
		perror("mmap");
		return 1;
	}

	void *expv = NULL;
	if (in_path) {
		size_t insz, expsz;
		void *inv = slurp(in_path, &insz);
		expv = slurp(exp_path, &expsz);
		if (insz != tensor_bytes || expsz != head_bytes) {
			fprintf(stderr, "size mismatch: in=%zu/%llu exp=%zu/%llu\n",
				insz, (unsigned long long)tensor_bytes,
				expsz, (unsigned long long)head_bytes);
			return 1;
		}
		cpu_sync(fds[0], 0, 1);
		memcpy(inmap, inv, insz);
		cpu_sync(fds[0], 1, 1);
		free(inv);
	} else {
		cpu_sync(fds[0], 0, 1);
		memset(inmap, 0, tensor_bytes);
		cpu_sync(fds[0], 1, 1);
	}

	double sum_ms = 0.0, best_ms = 1e9;
	for (int r = 0; r < runs; r++) {
		req.op = NPUD_OP_RUN;
		req.flags = req.tw = req.th = 0;
		if (write_full(fd, &req, sizeof(req)) < 0 ||
		    recv_rsp_fds(fd, &rsp, NULL, 0, NULL) < 0 || rsp.status != 0) {
			fprintf(stderr, "RUN %d failed: status=%d\n", r, rsp.status);
			return 1;
		}
		double ms = rsp.time_ns / 1e6;
		if (r > 0 || runs == 1) {
			sum_ms += ms;
			if (ms < best_ms)
				best_ms = ms;
		}
	}
	int counted = runs > 1 ? runs - 1 : 1;
	printf("RUN (%d timed): mean %.2f ms, best %.2f ms\n", counted, sum_ms / counted, best_ms);

	if (expv) {
		size_t nout = head_bytes / 2;
		cpu_sync(fds[1], 0, 0);
		const int16_t *got = outmap;
		const int16_t *exp = expv;
		size_t same = 0, within16 = 0;
		int maxd = 0;
		double sumd = 0.0;
		for (size_t i = 0; i < nout; i++) {
			int d = abs((int)got[i] - (int)exp[i]);
			same += (d == 0);
			within16 += (d <= 16);
			if (d > maxd)
				maxd = d;
			sumd += d;
		}
		cpu_sync(fds[1], 1, 0);
		printf("verify vs expected.bin: %.4f%% exact, %.4f%% within 16, max diff %d, mean diff %.3f\n",
		       100.0 * same / nout, 100.0 * within16 / nout, maxd, sumd / nout);
		free(expv);
	}

	munmap(inmap, alloc_tensor);
	munmap(outmap, alloc_head);
	close(fds[0]);
	close(fds[1]);
	close(fd);
	free(weights);
	return 0;
}
