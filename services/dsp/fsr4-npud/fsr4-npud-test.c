/* Standalone test client for fsr4-npud.
 *   fsr4-npud-test WEIGHTS.bin [INPUT.bin EXPECTED.bin] [TW TH] [RUNS]
 */
#define _GNU_SOURCE
#include "fsr4-npu-proto.h"

#include <errno.h>
#include <linux/dma-buf.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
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

static int recv_rsp_fds(int fd, struct fsr4_npu_rsp *rsp, int *fds, int max_fds, int *got_fds)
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

int main(int argc, char **argv)
{
	if (argc < 2) {
		fprintf(stderr, "usage: fsr4-npud-test WEIGHTS.bin [INPUT.bin EXPECTED.bin] [TW TH] [RUNS]\n");
		return 2;
	}
	size_t wsz;
	void *weights = slurp(argv[1], &wsz);
	if (wsz != FSR4_NPU_WEIGHTS_SIZE) {
		fprintf(stderr, "weights must be %u bytes (got %zu)\n", FSR4_NPU_WEIGHTS_SIZE, wsz);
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
	memcpy(addr.sun_path + 1, FSR4_NPU_SOCK_NAME, strlen(FSR4_NPU_SOCK_NAME));
	socklen_t alen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + strlen(FSR4_NPU_SOCK_NAME));
	if (connect(fd, (struct sockaddr *)&addr, alen) < 0) {
		perror("connect @denial-fsr4-npu");
		return 1;
	}

	struct fsr4_npu_req req = {.op = FSR4_NPU_OP_PING};
	struct fsr4_npu_rsp rsp;
	if (write_full(fd, &req, sizeof(req)) < 0 || recv_rsp_fds(fd, &rsp, NULL, 0, NULL) < 0) {
		fprintf(stderr, "PING failed\n");
		return 1;
	}
	printf("PING ok: proto v%u\n", rsp.version);

	req.op = FSR4_NPU_OP_INIT;
	req.flags = FSR4_NPU_WEIGHTS_SIZE;
	req.tw = tw;
	req.th = th;
	if (write_full(fd, &req, sizeof(req)) < 0 ||
	    write_full(fd, weights, FSR4_NPU_WEIGHTS_SIZE) < 0) {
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
		req.op = FSR4_NPU_OP_RUN;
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
