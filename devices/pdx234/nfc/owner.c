// SPDX-License-Identifier: LGPL-2.1-or-later
/* Xperia XQ-DQ72. Only query the same read-only ownership flag as
 * vendor_dlkm/nxp-nci.ko nfc_hw_secure_check. No ownership transitions. */
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <linux/tee.h>
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
#include "owner-result.h"

static const char *qtee_device(void)
{
	const char *nodes[] = {"/dev/tee0", "/dev/tee1", "/dev/tee2"};
	for (unsigned i = 0; i < 3; i++) {
		struct tee_ioctl_version_data v = {0};
		int fd = open(nodes[i], O_RDWR | O_NOFOLLOW | O_CLOEXEC);
		if (fd < 0) continue;
		int ok = ioctl(fd,TEE_IOC_VERSION,&v) == 0 &&
			v.impl_id == TEE_IMPL_ID_QTEE && (v.gen_caps & TEE_GEN_CAP_OBJREF);
		close(fd);
		if (ok) return nodes[i];
	}
	return NULL;
}

static int query(struct qcomtee_object *o, const char *name, int op, struct qcomtee_param *args)
{
	qcomtee_result_t status = -1;
	int rc = qcomtee_object_invoke(o, op, args, 2, &status);
	printf("owner %s transport=%d result=%d\n",name,rc,(int32_t)status);
	return rc || status;
}

int main(void)
{
	struct qcomtee_object *root = NULL, *env = NULL, *svc = NULL;
	uint32_t uid = geteuid(), sid = 0x108, peripheral = 0x506;
	uint8_t flag = 0xff;
	uint8_t cred[] = {0xa2,1,0x1a,uid>>24,uid>>16,uid>>8,uid,3,0x6a,
			  'p','d','x','2','3','4','-','n','f','c'};
	struct qcomtee_param reg[] = {
		{.attr=QCOMTEE_UBUF_INPUT,.ubuf={cred,sizeof(cred)}},
		{.attr=QCOMTEE_OBJREF_OUTPUT}
	};
	struct qcomtee_param open[] = {
		{.attr=QCOMTEE_UBUF_INPUT,.ubuf={&sid,sizeof(sid)}},
		{.attr=QCOMTEE_OBJREF_OUTPUT}
	};
	struct qcomtee_param read_flag[] = {
		{.attr=QCOMTEE_UBUF_INPUT,.ubuf={&peripheral,sizeof(peripheral)}},
		{.attr=QCOMTEE_UBUF_OUTPUT,.ubuf={&flag,sizeof(flag)}}
	};
	int rc = 1;
	const char *dev = qtee_device();
	if (!dev || uid) return 2;
	root = qcomtee_object_root_init(dev,ioctl,NULL,NULL);
	if (!root) return 3;
	if (query(root,"client",1,reg) || !(env=reg[1].object)) goto out;
	if (query(env,"service",0,open) || !(svc=open[1].object)) goto out;
	qcomtee_result_t status = -1;
	int transport = qcomtee_object_invoke(svc,1,read_flag,2,&status);
	printf("owner query transport=%d result=%d\n",transport,(int32_t)status);
	if (!transport && !status)
		printf("owner bytes=%zu secure=%u\n",(size_t)read_flag[1].ubuf.size,flag);
	if (sony_nfc_available(transport,(int32_t)status,read_flag[1].ubuf.size,flag)) {
		puts(status ? "owner Sony query case 10" : "owner non-secure");
		rc = 0;
	}
out:
	if (svc) qcomtee_object_refs_dec(svc);
	if (env) qcomtee_object_refs_dec(env);
	qcomtee_object_refs_dec(root);
	return rc;
}
