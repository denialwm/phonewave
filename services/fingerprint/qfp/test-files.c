/* SPDX-License-Identifier: GPL-2.0-only */
/* Host unit tests for QFP confined Legacy FS (0x0a) listener. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "qfp-files.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>

static int dispatch_req(struct qfp_fs *fs, void *buf, const void *req, size_t req_len)
{
    memset(buf, 0, FILE_SERVICE_BUF_LEN);
    memcpy(buf, req, req_len);
    return qfp_fs_dispatch(fs, buf, FILE_SERVICE_BUF_LEN);
}

int main(void)
{
    char root[] = "/tmp/qfp-files-test-XXXXXX";
    assert(mkdtemp(root) != NULL);

    int root_fd = open(root, O_RDONLY | O_DIRECTORY);
    assert(root_fd >= 0);
    assert(mkdirat(root_fd, "cal", 0700) == 0);
    assert(mkdirat(root_fd, "tpl", 0700) == 0);

    struct qfp_fs fs;
    qfp_fs_init(&fs);
    fs.cal_dir = openat(root_fd, "cal", O_RDONLY | O_DIRECTORY);
    fs.tpl_dir = openat(root_fd, "tpl", O_RDONLY | O_DIRECTORY);
    assert(fs.cal_dir >= 0 && fs.tpl_dir >= 0);

    /* Populate calibration fixtures, including meta/ subdir and a hostile symlink. */
    assert(mkdirat(fs.cal_dir, "meta", 0700) == 0);
    int fd = openat(fs.cal_dir, "bge_counters.bin", O_WRONLY | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, "CAL1", 4) == 4 && close(fd) == 0);
    int meta_fd = openat(fs.cal_dir, "meta", O_RDONLY | O_DIRECTORY);
    assert(meta_fd >= 0);
    fd = openat(meta_fd, "bge_00000000.dat", O_WRONLY | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, "BGE0", 4) == 4 && close(fd) == 0);
    assert(symlinkat("/etc/passwd", fs.cal_dir, "evil.bin") == 0);
    assert(symlinkat("/etc", fs.cal_dir, "evil_dir") == 0);

    union { uint64_t align; uint8_t bytes[FILE_SERVICE_BUF_LEN]; } buf;

    /* 1. Read-only calibration reads succeed, including meta/ subdir. */
    tz_file_open_req_t oreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_OPEN, .flags = O_RDONLY};
    strcpy(oreq.pathname, "/mnt/vendor/persist/fingerprint/bge_counters.bin");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0);
    int h_cal = qfp_get_le32s(buf.bytes + 4);
    assert(h_cal == QFP_FS_FD_BASE);

    tz_file_read_req_t rreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_READ, .fd = h_cal, .count = 4};
    assert(dispatch_req(&fs, buf.bytes, &rreq, sizeof(rreq)) == 0);
    tz_file_read_rsp_t *rrsp = (void *)buf.bytes;
    assert(rrsp->ret == 4 && memcmp(rrsp->buf, "CAL1", 4) == 0);

    /* Writing to a read-only calibration handle is rejected with EROFS. */
    tz_file_write_req_t wreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_WRITE, .fd = h_cal, .count = 2};
    memcpy(wreq.buf, "NO", 2);
    assert(dispatch_req(&fs, buf.bytes, &wreq, sizeof(wreq)) == 0);
    assert(qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    tz_file_close_req_t creq = {.cmd_id = TZ_FS_MSG_CMD_FILE_CLOSE, .fd = h_cal};
    assert(dispatch_req(&fs, buf.bytes, &creq, sizeof(creq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    /* Subdirectory read works under /persist/fingerprint/ alias too. */
    strcpy(oreq.pathname, "/persist/fingerprint/meta/bge_00000000.dat");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0);
    int h_bge = qfp_get_le32s(buf.bytes + 4);
    assert(h_bge == QFP_FS_FD_BASE);
    rreq.fd = h_bge;
    assert(dispatch_req(&fs, buf.bytes, &rreq, sizeof(rreq)) == 0 &&
           rrsp->ret == 4 && memcmp(rrsp->buf, "BGE0", 4) == 0);
    creq.fd = h_bge;
    assert(dispatch_req(&fs, buf.bytes, &creq, sizeof(creq)) == 0);

    /* 2. All writes/unlinks/renames/mkdirs/traversals/symlinks against calibration fail. */
    oreq.flags = O_WRONLY | O_CREAT | O_TRUNC;
    strcpy(oreq.pathname, "/mnt/vendor/persist/fingerprint/persist_storage.bin");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    oreq.flags = O_RDONLY;
    strcpy(oreq.pathname, "/mnt/vendor/persist/fingerprint/../../etc/shadow");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EACCES);

    strcpy(oreq.pathname, "/mnt/vendor/persist/fingerprint/evil.bin");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == ELOOP);

    strcpy(oreq.pathname, "/mnt/vendor/persist/fingerprint/evil_dir/passwd");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 &&
           (fs.last_errno == ELOOP || fs.last_errno == ENOTDIR));

    tz_file_unlink_req_t ureq = {.cmd_id = TZ_FS_MSG_CMD_FILE_UNLINK};
    strcpy(ureq.pathname, "/mnt/vendor/persist/fingerprint/bge_counters.bin");
    assert(dispatch_req(&fs, buf.bytes, &ureq, sizeof(ureq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    tz_file_mkdir_req_t mreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_MKDIR, .mode = 0700};
    strcpy(mreq.pathname, "/data/vendor/fpdump");
    assert(dispatch_req(&fs, buf.bytes, &mreq, sizeof(mreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    /* 3. Template read/write/seek/lstat/fstat/rename/unlink/dir_open inside tpl_dir. */
    strcpy(mreq.pathname, QFP_TEMPLATE_DIR);
    assert(dispatch_req(&fs, buf.bytes, &mreq, sizeof(mreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    tz_file_testdir_req_t tdreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_TESTDIR};
    strcpy(tdreq.pathname, QFP_TEMPLATE_DIR);
    assert(dispatch_req(&fs, buf.bytes, &tdreq, sizeof(tdreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 1);
    strcpy(tdreq.pathname, "/mnt/vendor/persist/fingerprint/meta");
    assert(dispatch_req(&fs, buf.bytes, &tdreq, sizeof(tdreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 1);
    strcpy(tdreq.pathname, "/data/vendor/fpdump");
    assert(dispatch_req(&fs, buf.bytes, &tdreq, sizeof(tdreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    oreq.flags = O_RDWR | O_CREAT | O_TRUNC;
    strcpy(oreq.pathname, QFP_TEMPLATE_DIR "/contents.dat.tmp");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0);
    int h_tpl = qfp_get_le32s(buf.bytes + 4);
    assert(h_tpl == QFP_FS_FD_BASE);

    wreq.fd = h_tpl;
    wreq.count = 8;
    memcpy(wreq.buf, "TPLDATA!", 8);
    assert(dispatch_req(&fs, buf.bytes, &wreq, sizeof(wreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 8);

    tz_file_lseek_req_t sreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_LSEEK, .fildes = h_tpl, .offset = 3, .whence = SEEK_SET};
    assert(dispatch_req(&fs, buf.bytes, &sreq, sizeof(sreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 3);

    rreq.fd = h_tpl;
    rreq.count = 5;
    assert(dispatch_req(&fs, buf.bytes, &rreq, sizeof(rreq)) == 0 &&
           rrsp->ret == 5 && memcmp(rrsp->buf, "DATA!", 5) == 0);

    tz_file_fstat_req_t freq = {.cmd_id = TZ_FS_MSG_CMD_FILE_FSTAT, .filedes = h_tpl};
    assert(dispatch_req(&fs, buf.bytes, &freq, sizeof(freq)) == 0);
    tz_file_fstat_rsp_t *frsp = (void *)buf.bytes;
    assert(frsp->ret == 0 && frsp->buf.st_size == 8);

    creq.fd = h_tpl;
    assert(dispatch_req(&fs, buf.bytes, &creq, sizeof(creq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    tz_file_rename_req_t rnreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_RENAME};
    strcpy(rnreq.oldfilename, QFP_TEMPLATE_DIR "/contents.dat.tmp");
    strcpy(rnreq.newfilename, QFP_TEMPLATE_DIR "/contents.dat");
    assert(dispatch_req(&fs, buf.bytes, &rnreq, sizeof(rnreq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    /* Cross-domain rename rejected. */
    strcpy(rnreq.oldfilename, QFP_TEMPLATE_DIR "/contents.dat");
    strcpy(rnreq.newfilename, "/mnt/vendor/persist/fingerprint/contents.dat");
    assert(dispatch_req(&fs, buf.bytes, &rnreq, sizeof(rnreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    /* Dotfile and nested path in templates rejected. */
    strcpy(oreq.pathname, QFP_TEMPLATE_DIR "/.hidden");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);
    strcpy(oreq.pathname, QFP_TEMPLATE_DIR "/sub/file");
    assert(dispatch_req(&fs, buf.bytes, &oreq, sizeof(oreq)) == 0 &&
           qfp_get_le32s(buf.bytes + 4) == -1 && fs.last_errno == EROFS);

    /* LSTAT on template succeeds. */
    tz_file_lstat_req_t lreq = {.cmd_id = TZ_FS_MSG_CMD_FILE_LSTAT};
    strcpy(lreq.path, QFP_TEMPLATE_DIR "/contents.dat");
    assert(dispatch_req(&fs, buf.bytes, &lreq, sizeof(lreq)) == 0);
    tz_file_lstat_rsp_t *lrsp = (void *)buf.bytes;
    assert(lrsp->ret == 0 && lrsp->buf.st_size == 8);

    /* DIR_OPEN / DIR_READ / DIR_CLOSE on calibration meta/. */
    tz_dir_open_req_t dopen = {.cmd_id = TZ_FS_MSG_CMD_DIR_OPEN};
    strcpy(dopen.pathname, "/mnt/vendor/persist/fingerprint/meta");
    assert(dispatch_req(&fs, buf.bytes, &dopen, sizeof(dopen)) == 0);
    tz_dir_open_rsp_t *dorsp = (void *)buf.bytes;
    assert(dorsp->ret == 0 && dorsp->pdir == 1);
    uint64_t pdir = dorsp->pdir;

    bool saw_bge = false;
    for (;;) {
        tz_dir_read_req_t dread = {.cmd_id = TZ_FS_MSG_CMD_DIR_READ, .pdir = pdir};
        assert(dispatch_req(&fs, buf.bytes, &dread, sizeof(dread)) == 0);
        tz_dir_read_rsp_t *drrsp = (void *)buf.bytes;
        if (drrsp->ret != 0) break;
        if (!strcmp(drrsp->pdirent.d_name, "bge_00000000.dat")) saw_bge = true;
    }
    assert(saw_bge);
    tz_dir_close_req_t dclose = {.cmd_id = TZ_FS_MSG_CMD_DIR_CLOSE, .pdir = pdir};
    assert(dispatch_req(&fs, buf.bytes, &dclose, sizeof(dclose)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    /* Unlink template succeeds. */
    strcpy(ureq.pathname, QFP_TEMPLATE_DIR "/contents.dat");
    assert(dispatch_req(&fs, buf.bytes, &ureq, sizeof(ureq)) == 0 && qfp_get_le32s(buf.bytes + 4) == 0);

    /* Clean up fixture directory. */
    unlinkat(meta_fd, "bge_00000000.dat", 0);
    close(meta_fd);
    unlinkat(fs.cal_dir, "meta", AT_REMOVEDIR);
    unlinkat(fs.cal_dir, "bge_counters.bin", 0);
    unlinkat(fs.cal_dir, "evil.bin", 0);
    unlinkat(fs.cal_dir, "evil_dir", 0);
    qfp_fs_destroy(&fs);
    unlinkat(root_fd, "cal", AT_REMOVEDIR);
    unlinkat(root_fd, "tpl", AT_REMOVEDIR);
    close(root_fd);
    assert(rmdir(root) == 0);
    puts("QFP file listener boundary tests passed.");
    return 0;
}
