/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
#ifndef _UAPI_LINUX_QCOM_QSEECOM_H
#define _UAPI_LINUX_QCOM_QSEECOM_H

#include <linux/ioctl.h>
#include <linux/types.h>

/*
 * /dev/qseecom_app: root-only userspace bridge to preloaded Qualcomm QSEECOM
 * trusted applications and QSEECOM listener callbacks (e.g. RPMB / GPFS).
 */
#define QCOM_QSEECOM_IOC_MAGIC		0x97
#define QCOM_QSEECOM_APP_NAME_MAX	64
#define QCOM_QSEECOM_MAX_SEND_BUF	(1024 * 1024)
#define QCOM_QSEECOM_MAX_LISTENER_BUF	(1024 * 1024)

struct qcom_qseecom_lookup {
	char name[QCOM_QSEECOM_APP_NAME_MAX];
	__u32 app_id;
	__u32 reserved;
};

struct qcom_qseecom_send {
	__u32 app_id;
	__u32 req_len;
	__u32 rsp_len;
	__u32 reserved;
	__u64 req_ptr;
	__u64 rsp_ptr;
};

struct qcom_qseecom_listener_reg {
	__u32 listener_id;
	__u32 buf_size;
};

struct qcom_qseecom_listener_buf {
	__u64 buf_ptr;
	__u32 buf_size;
	__s32 status;
};

#define QCOM_QSEECOM_IOC_LOOKUP \
	_IOWR(QCOM_QSEECOM_IOC_MAGIC, 1, struct qcom_qseecom_lookup)
#define QCOM_QSEECOM_IOC_SEND \
	_IOWR(QCOM_QSEECOM_IOC_MAGIC, 2, struct qcom_qseecom_send)
#define QCOM_QSEECOM_IOC_REGISTER_LISTENER \
	_IOW(QCOM_QSEECOM_IOC_MAGIC, 3, struct qcom_qseecom_listener_reg)
#define QCOM_QSEECOM_IOC_LISTENER_WAIT \
	_IOWR(QCOM_QSEECOM_IOC_MAGIC, 4, struct qcom_qseecom_listener_buf)
#define QCOM_QSEECOM_IOC_LISTENER_REPLY \
	_IOW(QCOM_QSEECOM_IOC_MAGIC, 5, struct qcom_qseecom_listener_buf)

/**
 * struct qcom_qseecom_load - load a trusted application image
 * @img_ptr:	user pointer to the image: an ELF, or an .mdt followed by its
 *		.bNN segment files
 * @img_len:	length of the image in bytes
 * @mdt_len:	length of the .mdt part, or 0 for a plain ELF
 * @app_id:	out: the application's id
 * @reserved:	must be 0
 *
 * The application stays loaded until the file that loaded it is closed.
 */
struct qcom_qseecom_load {
	__u64 img_ptr;
	__u32 img_len;
	__u32 mdt_len;
	__u32 app_id;
	__u32 reserved;
};

/**
 * struct qcom_qseecom_send_data - send with a side buffer
 * @send:	as for %QCOM_QSEECOM_IOC_SEND
 * @data_ptr:	user pointer to the side buffer; it is copied in before the
 *		call and back out after it
 * @data_len:	length of the side buffer, at most %QCOM_QSEECOM_MAX_SEND_BUF
 * @data_offset: offset in the request where the side buffer's 32-bit
 *		physical address is written (the legacy QSEECom
 *		"modified command" convention)
 */
struct qcom_qseecom_send_data {
	struct qcom_qseecom_send send;
	__u64 data_ptr;
	__u32 data_len;
	__u32 data_offset;
};

#define QCOM_QSEECOM_IOC_LOAD \
	_IOWR(QCOM_QSEECOM_IOC_MAGIC, 6, struct qcom_qseecom_load)
#define QCOM_QSEECOM_IOC_SEND_DATA \
	_IOWR(QCOM_QSEECOM_IOC_MAGIC, 7, struct qcom_qseecom_send_data)

#endif /* _UAPI_LINUX_QCOM_QSEECOM_H */
