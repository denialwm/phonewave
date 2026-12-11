// SPDX-License-Identifier: LGPL-2.1-or-later
/* The trusted application's file service (QSEECOM listener 0xa): POSIX-shaped
 * open/read/write/close/... on plain files under one directory. The TA sends
 * its request in the listener's shared buffer; this side answers in place.
 * Paths cannot leave the root, and a failed call leaves its errno for the
 * TA's get-errno callback. */
#ifndef FPC_FILES_H
#define FPC_FILES_H

#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>

#define FPC_FS_NAME 256      /* TZ_CM_MAX_NAME_LEN */
#define FPC_FS_DATA 20000    /* TZ_CM_MAX_DATA_LEN */
#define FPC_FS_MAX_FDS 16
#define FPC_FS_LISTENER_ID 0xa

/* The application's second host service: the GlobalPlatform secure-file
 * service (Qualcomm minkipc gpfs_msg.h). It carries FPC's gpFileIO/SFS
 * traffic, including the template database, and uses much larger messages. */
#define FPC_GPFS_LISTENER_ID 0x7000
#define FPC_GPFS_BUF_LEN (504 * 1024)
#define FPC_LISTENER_MAX_BUF FPC_GPFS_BUF_LEN

/* Opcodes from Qualcomm's minkipc listeners/libfsservice/fs/fs_msg.h. */
#define FS_OPEN		0x202
#define FS_CREAT	0x206
#define FS_READ		0x207
#define FS_WRITE	0x208
#define FS_CLOSE	0x209
#define FS_LSEEK	0x20a
#define FS_UNLINK	0x20c
#define FS_MKDIR	0x210
#define FS_TESTDIR	0x211
#define FS_REMOVE	0x213
#define FS_FSYNC	0x216
#define FS_RENAME	0x217
#define FS_GETERRNO	0x21c

struct fpc_files {
	int fd;
	char root[4096];
	int fds[FPC_FS_MAX_FDS];
	int next_fd;
	int last_errno;
	pthread_t thread;
	volatile sig_atomic_t *stop;
};

/* Starts the listener thread; the node is /dev/fpc_qsee_listener. */
int fpc_files_start(struct fpc_files *f, const char *node, const char *root,
		    volatile sig_atomic_t *stop);
void fpc_files_stop(struct fpc_files *f);

/* Serves one request; returns the reply length. Exposed for tests. */
size_t fpc_files_handle(struct fpc_files *f, const uint8_t *req, size_t req_len,
			uint8_t *reply, size_t reply_len);

#endif
