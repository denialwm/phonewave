// SPDX-License-Identifier: LGPL-2.1-or-later
/* Serve /dev/qsee_rpmb, the kernel's bridge to the QSEE RPMB listener
 * (0x2000) that keymaster64 sends its storage requests through. The
 * listener hands us framed RPMB requests in a shared buffer; this daemon
 * routes the frames to the UFS RPMB well-known LUN over SG_IO and writes
 * the answers back into the same buffer.
 *
 *   read():  the pending request buffer (24-byte header, frames at +foff)
 *   write(): the answered buffer: result at +4, transferred byte count at
 *            +8, response frame offset (20) at +0xc, frames at +0x14
 *
 * The response frames are written exactly once, at +0x14. A second copy at
 * the request's +foff overwrites the +0x14 area from +24 on; every frame
 * the secure world reads back then comes out shifted, and the storage read
 * silently fails inside TrustZone.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/bsg.h>
#include <linux/fs.h>
#include <scsi/sg.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <syslog.h>
#include <unistd.h>

#define BUF_SIZE 0xa000
#define SG_TIMEOUT_MS 8000
#define READ_ATTEMPTS 4

#define CMD_READ 0x102
#define CMD_WRITE 0x103

static volatile sig_atomic_t stopping;
static void stop(int sig) { (void)sig; stopping = 1; }

static uint32_t get32(const uint8_t *p)
{ return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }
static void put32(uint8_t *p, uint32_t v)
{ for (unsigned i = 0; i < 4; i++) p[i] = v >> (8 * i); }
static uint16_t get16be(const uint8_t *p)
{ return (uint16_t)(p[0] << 8 | p[1]); }
static void put16be(uint8_t *p, uint16_t v)
{ p[0] = v >> 8; p[1] = v; }
static void put32be(uint8_t *p, uint32_t v)
{ put16be(p, v >> 16); put16be(p + 2, v); }
static uint32_t get32be(const uint8_t *p)
{ return (uint32_t)p[0] << 24 | (uint32_t)p[1] << 16 | (uint32_t)p[2] << 8 | p[3]; }

static int sg_io(int fd, const uint8_t *cdb, uint8_t cdb_len, const uint8_t *dout,
		 size_t dout_len, uint8_t *din, size_t din_len, int *resid)
{
	struct sg_io_v4 io = {0};
	io.guard = 'Q';
	io.protocol = BSG_PROTOCOL_SCSI;
	io.subprotocol = BSG_SUB_PROTOCOL_SCSI_CMD;
	io.request_len = cdb_len;
	io.request = (uintptr_t)cdb;
	/* No sense buffer: the proven proxy leaves the capacity at zero, and
	 * the command's verdict lives in the status fields. */
	io.dout_iovec_count = 0;
	io.dout_xfer_len = dout ? dout_len : 0;
	io.din_iovec_count = 0;
	io.din_xfer_len = din ? din_len : 0;
	io.dout_xferp = (uintptr_t)dout;
	io.din_xferp = (uintptr_t)din;
	io.timeout = SG_TIMEOUT_MS;

	if (ioctl(fd, SG_IO, &io) < 0)
		return -errno;
	if (resid)
		*resid = io.din_resid;
	/* driver_status 8 is DRIVER_SENSE: sense data rides along with a
	 * normal completion, so only the device and transport verdicts
	 * decide. */
	if (io.device_status || io.transport_status) {
		fprintf(stderr, "qsee-rpmbd: sg_io device=%u transport=%u driver=%u\n",
			io.device_status, io.transport_status, io.driver_status);
		return -EIO;
	}
	return 0;
}

/* One SECURITY PROTOCOL OUT/IN with protocol 0xec, spsp 0x0001. */
static int secproto(int fd, bool sp_out, uint8_t *data, size_t length, int *resid)
{
	uint8_t cdb[12] = {0};
	cdb[0] = sp_out ? 0xb5 : 0xa2;
	cdb[1] = 0xec;
	put16be(cdb + 2, 0x0001);
	/* The transfer length in the CDB is big-endian. */
	put32be(cdb + 6, length);
	return sg_io(fd, cdb, sizeof(cdb), sp_out ? data : NULL, sp_out ? length : 0,
		     sp_out ? NULL : data, sp_out ? 0 : length, resid);
}

/* ufs_rpmb_route_frames(): OUT the request, then the result-read and the
 * response reads for the ops that need them. */
static int route_frames(int fd, const uint8_t *req, size_t req_len, uint8_t *resp, size_t resp_len)
{
	uint16_t req_type = get16be(req + 510);
	int ret = secproto(fd, true, (uint8_t *)req, req_len, NULL);
	if (ret)
		return ret;

	if (req_type == 0x0003 || req_type == 0x0001) {
		uint8_t result[512] = {0};
		put16be(result + 510, 0x0005);
		ret = secproto(fd, true, result, sizeof(result), NULL);
		if (ret)
			return ret;
	}

	int resid = 0;
	ret = secproto(fd, false, resp, resp_len, &resid);
	if (ret)
		return ret;
	if (resid > 0 && (size_t)resid > resp_len)
		return -EIO;
	return 0;
}

static int serve_request(int dev, int bsg, uint8_t *buf)
{
	uint32_t cmd = get32(buf), blocks = get32(buf + 4), foff = get32(buf + 12);
	uint16_t opcode = foff + 512 <= BUF_SIZE ? get16be(buf + foff + 510) : 0;
	uint32_t result = 0xFFFF;
	int ret = 0;

	if (opcode == 0) {
		/* The prepare round: the header alone, no frames yet. */
		fprintf(stderr, "qsee-rpmbd: prepare round for cmd %#x\n", cmd);
		result = 0;
		goto out;
	}

	if (cmd == CMD_READ) {
		if (!blocks || foff + 512 > BUF_SIZE || blocks * 512 > BUF_SIZE - foff) {
			ret = -EINVAL;
			goto out;
		}
		uint8_t *frame = buf + foff;
		size_t n = blocks * 512;
		uint8_t *din = malloc(n);
		if (!din) {
			ret = -ENOMEM;
			goto out;
		}

		for (unsigned attempt = 0;; attempt++) {
			ret = route_frames(bsg, frame, 512, din, n);
			if (!ret)
				result = get16be(din + 508);
			/* The first exchange after a cold boot can fail at
			 * either level: the device answers an RPMB failure,
			 * or the security protocol itself dies with a check
			 * condition. Both clear on a retry. */
			if ((!ret && !result) || attempt + 1 == READ_ATTEMPTS)
				break;
			fprintf(stderr, "qsee-rpmbd: read attempt %u -> %s, retrying\n",
				attempt, ret ? strerror(-ret) : "rpmb failure");
		}
		if (!ret) {
			uint16_t raddr = get16be(din + 504);
			fprintf(stderr, "qsee-rpmbd: read addr=%u blocks=%u result=%u wc=%u\n",
				raddr, blocks, result, get32be(din + 500));
			{
				char dump[64];
				snprintf(dump, sizeof(dump), "/tmp/rpmbd-read-%u.bin", raddr);
				int df = open(dump, O_WRONLY | O_CREAT | O_TRUNC, 0644);
				if (df >= 0) { write(df, din, n); close(df); }
			}
			/* The answer: frames at +0x14, once; the count and
			 * the in-band result in the header. */
			memcpy(buf + 20, din, n);
			put32(buf + 8, n);
		}
		free(din);
	} else if (cmd == CMD_WRITE) {
		if (!blocks || foff + blocks * 512 > BUF_SIZE) {
			ret = -EINVAL;
			goto out;
		}
		uint8_t din[512];
		ret = route_frames(bsg, buf + foff, blocks * 512, din, sizeof(din));
		if (ret)
			goto out;
		result = get16be(din + 508);
		fprintf(stderr, "qsee-rpmbd: write addr=%u cnt=%u result=%u wc=%u\n",
			get16be(din + 504), get16be(din + 506), result, get32be(din + 500));
		memcpy(buf + 20, din, sizeof(din));
		put32(buf + 8, sizeof(din));
	} else {
		fprintf(stderr, "qsee-rpmbd: unhandled cmd %#x\n", cmd);
	}

out:
	/* Always answer: the listener's handler waits for this write, and a
	 * request left hanging makes TrustZone give up and take the phone
	 * down with it. */
	if (ret)
		fprintf(stderr, "qsee-rpmbd: cmd %#x failed: %s\n", cmd, strerror(-ret));
	put32(buf + 4, result);
	put32(buf + 12, 20);
	if (write(dev, buf, BUF_SIZE) < 0)
		return -errno;
	return 0;
}

int main(int argc, char **argv)
{
	const char *bsg_path = argc > 1 ? argv[1] : "/dev/bsg/0:0:0:49476";
	const char *dev_path = argc > 2 ? argv[2] : "/dev/qsee_rpmb";

	struct sigaction sa = {.sa_handler = stop};
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	int bsg = open(bsg_path, O_RDWR);
	if (bsg < 0) {
		fprintf(stderr, "qsee-rpmbd: open %s: %s\n", bsg_path, strerror(errno));
		return 1;
	}

	int dev = -1;
	for (unsigned waited = 0; (dev = open(dev_path, O_RDWR)) < 0; waited += 200) {
		if (errno != ENOENT || waited >= 5000) {
			fprintf(stderr, "qsee-rpmbd: open %s: %s\n", dev_path, strerror(errno));
			return 1;
		}
		usleep(200000);
	}
	fprintf(stderr, "qsee-rpmbd: serving %s via %s\n", dev_path, bsg_path);

	static uint8_t buf[BUF_SIZE];
	while (!stopping) {
		ssize_t n = read(dev, buf, sizeof(buf));
		if (n < 0) {
			if (errno == EINTR)
				continue;
			fprintf(stderr, "qsee-rpmbd: read: %s\n", strerror(errno));
			break;
		}
		int ret = serve_request(dev, bsg, buf);
		if (ret == -EINVAL)
			fprintf(stderr, "qsee-rpmbd: malformed request, dropped\n");
	}
	close(dev);
	close(bsg);
	return 0;
}
