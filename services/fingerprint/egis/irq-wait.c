// SPDX-License-Identifier: LGPL-2.1-or-later
#include <errno.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include "irq-wait.h"

static int consume(int fd, uint32_t *seq)
{
	ssize_t n;
	do n=read(fd,seq,sizeof(*seq)); while (n<0 && errno==EINTR);
	return n<0 ? -errno : n==sizeof(*seq) ? 0 : -EIO;
}

int egis_wait_irq(int fd, int cancel_fd, int timeout_ms, uint32_t *sequence)
{
	struct tee_fp_state start, end;
	struct pollfd fds[]={{.fd=fd,.events=POLLIN},{.fd=cancel_fd,.events=POLLIN}};
	uint32_t irq;
	int ret;

	if (fd<0 || fd==cancel_fd || !sequence || timeout_ms<=0) return -EINVAL;
	if (ioctl(fd,TEE_FP_IOC_DISARM) || ioctl(fd,TEE_FP_IOC_GET_STATE,&start))
		return -errno;
	if (start.version!=1 || !start.powered) return -EHOSTDOWN;
	/* DISARM synchronizes with an in-flight handler. Its completion can
	 * still be readable. Retire it without starting a new operation. */
	ret=consume(fd,&irq);
	if (!ret) return -ESTALE;
	if (ret!=-EAGAIN) return ret;
	if (poll(fds+1,1,0)<0) return -errno;
	if (fds[1].revents) return -ECANCELED;
	if (ioctl(fd,TEE_FP_IOC_ARM_HIGH)) return -errno;
	ret=poll(fds,2,timeout_ms);
	int reason=ret<0 ? -errno : ret==0 ? -ETIMEDOUT :
		fds[1].revents ? -ECANCELED : fds[0].revents==POLLIN ? 0 : -EIO;

	/* Cancellation wins even if the IRQ and cancel fd became readable
	 * together. Drain any IRQ delivered at the timeout boundary. */
	if (ioctl(fd,TEE_FP_IOC_DISARM)) return -errno;
	ret=consume(fd,&irq);
	if (ret && ret!=-EAGAIN) return ret;
	if (reason) return reason;
	if (ret) return -EIO;
	if (ioctl(fd,TEE_FP_IOC_GET_STATE,&end)) return -errno;
	if (!end.powered || end.version!=start.version ||
	    start.reset_sequence!=end.reset_sequence ||
	    irq!=start.irq_sequence+1u || end.irq_sequence!=irq)
		return -ESTALE;
	*sequence=irq;
	return 0;
}
