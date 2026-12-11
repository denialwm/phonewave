/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
#ifndef _UAPI_LINUX_QSEE_APP_H
#define _UAPI_LINUX_QSEE_APP_H

#include <linux/ioctl.h>
#include <linux/types.h>

/*
 * /dev/qsee_app: a root-only command channel to a running TrustedZone
 * application. write() carries {u32 app id + request bytes} and sends it
 * with QSEECOM; read() returns the reply buffer. The application id comes
 * from QSEE_APP_GET_ID. Nothing here starts, stops or unloads an
 * application.
 */
#define QSEE_APP_BUF_SIZE 40960
#define QSEE_APP_NAME_MAX 64

#define QSEE_APP_IOCTL_BASE 'q'
#define QSEE_APP_GET_ID _IOWR(QSEE_APP_IOCTL_BASE, 1, struct qsee_app_id)

struct qsee_app_id {
	char name[QSEE_APP_NAME_MAX];
	__u32 id;
};

#endif /* _UAPI_LINUX_QSEE_APP_H */
