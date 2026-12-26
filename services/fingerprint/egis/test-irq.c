// SPDX-License-Identifier: LGPL-2.1-or-later
#include <assert.h>
#include <errno.h>
#include <linux/tee_fp.h>
#include <poll.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include "irq-wait.h"

static struct tee_fp_state s;
static bool armed,pending;
static int arms;
static enum { NORMAL, STALE, CANCEL, TOGETHER, TIMEOUT, LATE, RESET,
              GAP, ERROR_FD, STOPPED, INTERRUPT, EMPTY } mode;
int __wrap_ioctl(int fd, unsigned long cmd, ...)
{
	assert(fd==7);
	if (cmd==TEE_FP_IOC_DISARM) {
		if (armed && mode==LATE) { pending=true; ++s.irq_sequence; }
		armed=false;
	} else if (cmd==TEE_FP_IOC_ARM_HIGH) {
		assert(s.powered && !pending && !armed);
		armed=true;
		arms++;
	} else {
		assert(cmd==TEE_FP_IOC_GET_STATE);
		va_list args;
		va_start(args,cmd);
		*va_arg(args,struct tee_fp_state *)=s;
		va_end(args);
	}
	return 0;
}
ssize_t __wrap_read(int fd,void *buf,size_t n)
{
	assert(fd==7 && n==sizeof(uint32_t));
	if (!pending) {errno=EAGAIN;return -1;}
	pending=false;
	*(uint32_t *)buf=s.irq_sequence;
	return sizeof(uint32_t);
}
int __wrap_poll(struct pollfd *fds,nfds_t n,int timeout)
{
	if (n==1) {
		assert(!armed && !timeout);
		fds[0].revents=mode==CANCEL ? POLLIN : 0;
		return mode==CANCEL;
	}
	assert(armed && n==2 && timeout==100);
	if (mode==TIMEOUT || mode==LATE) return 0;
	if (mode==INTERRUPT) {errno=EINTR;return -1;}
	fds[0].revents=mode==ERROR_FD ? POLLHUP : POLLIN;
	if (mode==EMPTY || mode==ERROR_FD) return 1;
	if (mode==RESET) ++s.reset_sequence;
	s.irq_sequence+=mode==GAP ? 2u : 1u;
	pending=true;
	armed=false;
	fds[1].revents=mode==TOGETHER ? POLLIN : 0;
	return mode==TOGETHER ? 2 : 1;
}
int main(void)
{
	const int expected[]={0,-ESTALE,-ECANCELED,-ECANCELED,-ETIMEDOUT,
		-ETIMEDOUT,-ESTALE,-ESTALE,-EIO,-EHOSTDOWN,-EINTR,-EIO};
	for (mode=NORMAL;mode<=EMPTY;mode++) {
		arms=0;
		pending=mode==STALE;
		s=(struct tee_fp_state){.version=1,.powered=mode!=STOPPED,
			.irq_sequence=UINT32_MAX};
		uint32_t result=9;
		assert(egis_wait_irq(7,8,100,&result)==expected[mode]);
		assert(result==(mode==NORMAL ? 0u : 9u));
		assert(!armed && !pending);
		assert(arms==(mode!=STALE && mode!=CANCEL && mode!=STOPPED));
	}
	puts("PASS 12 IRQ cases including cancellation, stale delivery, timeout, reset and wrap");
}
