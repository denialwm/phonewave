/* SPDX-License-Identifier: GPL-2.0-only */
/* Confined QTEE Legacy FS (0x0a) file service for Qualcomm fp_qcom_v1.
 *
 * Factory calibration under /mnt/vendor/persist/fingerprint/ or
 * /persist/fingerprint/ is served strictly read-only from the imported copy at
 * /var/lib/phonewave-fingerprint/calibration. All write, unlink, rename and
 * mkdir requests against calibration return EROFS.
 *
 * Linux-side encrypted templates under /var/lib/phonewave-fingerprint/templates
 * are confined to single-component regular files inside that root-only 0700
 * directory, with O_NOFOLLOW, bounded sizes and directory fsyncs.
 *
 * Every other path is denied. Only sanitized path metadata is logged.
 */
#ifndef QFP_FILES_H
#define QFP_FILES_H

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#undef MSGV
#undef MSGD
#include "fs_msg.h"
#include "qfp-protocol.h"

#define QFP_FS_MAX_FILES 16
#define QFP_FS_MAX_DIRS 8
#define QFP_FS_FD_BASE 100
#define QFP_FS_MAX_CAL_FILE_SIZE (4u * 1024u * 1024u)
#define QFP_FS_MAX_TPL_FILE_SIZE (4u * 1024u * 1024u)

struct qfp_fs {
    int cal_dir;
    int tpl_dir;
    int files[QFP_FS_MAX_FILES];
    bool writable[QFP_FS_MAX_FILES];
    DIR *dirs[QFP_FS_MAX_DIRS];
    int last_errno;
};

static inline void qfp_fs_init(struct qfp_fs *fs)
{
    fs->cal_dir = -1;
    fs->tpl_dir = -1;
    fs->last_errno = 0;
    for (int i = 0; i < QFP_FS_MAX_FILES; i++) {
        fs->files[i] = -1;
        fs->writable[i] = false;
    }
    for (int i = 0; i < QFP_FS_MAX_DIRS; i++)
        fs->dirs[i] = NULL;
}

static inline void qfp_fs_close_handles(struct qfp_fs *fs)
{
    for (int i = 0; i < QFP_FS_MAX_FILES; i++) {
        if (fs->files[i] >= 0) {
            close(fs->files[i]);
            fs->files[i] = -1;
            fs->writable[i] = false;
        }
    }
    for (int i = 0; i < QFP_FS_MAX_DIRS; i++) {
        if (fs->dirs[i]) {
            closedir(fs->dirs[i]);
            fs->dirs[i] = NULL;
        }
    }
}

static inline void qfp_fs_destroy(struct qfp_fs *fs)
{
    qfp_fs_close_handles(fs);
    if (fs->cal_dir >= 0) {
        close(fs->cal_dir);
        fs->cal_dir = -1;
    }
    if (fs->tpl_dir >= 0) {
        close(fs->tpl_dir);
        fs->tpl_dir = -1;
    }
}

static inline bool qfp_fs_component_ok(const char *s, size_t len)
{
    if (!len || len > 64 || s[0] == '.') return false;
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)s[i];
        bool ok = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
                  (c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-';
        if (!ok) return false;
    }
    return true;
}

enum qfp_fs_domain {
    QFP_DOM_DENY = 0,
    QFP_DOM_CAL_ROOT,
    QFP_DOM_CAL_REL,
    QFP_DOM_TPL_ROOT,
    QFP_DOM_TPL_FILE,
};

struct qfp_fs_target {
    enum qfp_fs_domain domain;
    char comp1[65];
    char comp2[65];
};

/* Classify and parse a TA path into a confined calibration or template target.
 * Calibration allows root, 1 component (file or dir), or 2 components (meta/<file>).
 * Templates allow root or 1 component regular file only. */
static inline int qfp_fs_classify(const char *path, size_t cap, struct qfp_fs_target *out)
{
    memset(out, 0, sizeof(*out));
    size_t len = 0;
    if (!path || !qfp_cstr_bounded(path, cap, &len) || len == 0)
        return -EINVAL;

    static const char *const cal_roots[] = {
        "/mnt/vendor/persist/fingerprint",
        "/persist/fingerprint",
    };
    for (size_t i = 0; i < sizeof(cal_roots) / sizeof(*cal_roots); i++) {
        size_t rlen = strlen(cal_roots[i]);
        if (len == rlen && !memcmp(path, cal_roots[i], rlen)) {
            out->domain = QFP_DOM_CAL_ROOT;
            return 0;
        }
        if (len > rlen && !memcmp(path, cal_roots[i], rlen) && path[rlen] == '/') {
            const char *rel = path + rlen + 1;
            const char *slash = strchr(rel, '/');
            if (!slash) {
                size_t c1 = strlen(rel);
                if (!qfp_fs_component_ok(rel, c1)) return -EACCES;
                memcpy(out->comp1, rel, c1);
                out->domain = QFP_DOM_CAL_REL;
                return 0;
            }
            const char *rest = slash + 1;
            if (strchr(rest, '/')) return -EACCES;
            size_t c1 = (size_t)(slash - rel), c2 = strlen(rest);
            if (!qfp_fs_component_ok(rel, c1) || !qfp_fs_component_ok(rest, c2))
                return -EACCES;
            memcpy(out->comp1, rel, c1);
            memcpy(out->comp2, rest, c2);
            out->domain = QFP_DOM_CAL_REL;
            return 0;
        }
    }

    size_t tlen = strlen(QFP_TEMPLATE_DIR);
    if (len == tlen && !memcmp(path, QFP_TEMPLATE_DIR, tlen)) {
        out->domain = QFP_DOM_TPL_ROOT;
        return 0;
    }
    if (len > tlen && !memcmp(path, QFP_TEMPLATE_DIR, tlen) && path[tlen] == '/') {
        const char *name = path + tlen + 1;
        if (strchr(name, '/')) return -EACCES;
        size_t nlen = strlen(name);
        if (!qfp_fs_component_ok(name, nlen)) return -EACCES;
        memcpy(out->comp1, name, nlen);
        out->domain = QFP_DOM_TPL_FILE;
        return 0;
    }

    return -ENOENT;
}

static inline int qfp_fs_open_cal_parent(const struct qfp_fs *fs,
                                         const struct qfp_fs_target *t,
                                         int *dirfd_out, const char **leaf_out,
                                         bool *close_dir_out)
{
    *close_dir_out = false;
    if (fs->cal_dir < 0) {
        errno = ENOENT;
        return -1;
    }
    if (!t->comp2[0]) {
        *dirfd_out = fs->cal_dir;
        *leaf_out = t->comp1;
        return 0;
    }
    int sub = openat(fs->cal_dir, t->comp1, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (sub < 0) return -1;
    *dirfd_out = sub;
    *leaf_out = t->comp2;
    *close_dir_out = true;
    return 0;
}

static inline int qfp_fs_get_fd(const struct qfp_fs *fs, int handle, bool *writable_out)
{
    int idx = handle - QFP_FS_FD_BASE;
    if (idx < 0 || idx >= QFP_FS_MAX_FILES || fs->files[idx] < 0) {
        errno = EBADF;
        return -1;
    }
    if (writable_out) *writable_out = fs->writable[idx];
    return fs->files[idx];
}

static inline void qfp_fs_fill_stat(struct tz_stat *dst, const struct stat *src)
{
    memset(dst, 0, sizeof(*dst));
    dst->st_mode = src->st_mode;
    dst->st_nlink = 1;
    dst->st_size = src->st_size;
    dst->st_blksize = src->st_blksize;
    dst->st_blocks = src->st_blocks;
}

static inline int qfp_fs_open_file(struct qfp_fs *fs, const tz_file_open_req_t *r)
{
    struct qfp_fs_target t;
    int cr = qfp_fs_classify(r->pathname, sizeof(r->pathname), &t);
    int writing = ((r->flags & O_ACCMODE) != O_RDONLY) ||
                  ((r->flags & (O_CREAT | O_TRUNC | O_APPEND)) != 0);
    if (cr < 0) {
        errno = writing ? EROFS : -cr;
        return -1;
    }
    if (t.domain == QFP_DOM_CAL_ROOT || t.domain == QFP_DOM_TPL_ROOT) {
        errno = writing ? EROFS : EISDIR;
        return -1;
    }
    if (t.domain == QFP_DOM_CAL_REL) {
        if (writing) {
            errno = EROFS;
            return -1;
        }
        int slot = -1;
        for (int i = 0; i < QFP_FS_MAX_FILES; i++)
            if (fs->files[i] < 0) { slot = i; break; }
        if (slot < 0) { errno = EMFILE; return -1; }
        int parent = -1;
        const char *leaf = NULL;
        bool close_parent = false;
        if (qfp_fs_open_cal_parent(fs, &t, &parent, &leaf, &close_parent) < 0)
            return -1;
        int fd = openat(parent, leaf, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
        int saved = errno;
        if (close_parent) close(parent);
        if (fd < 0) { errno = saved; return -1; }
        struct stat st;
        if (fstat(fd, &st) || !S_ISREG(st.st_mode) ||
            (uint64_t)st.st_size > QFP_FS_MAX_CAL_FILE_SIZE) {
            close(fd);
            errno = EACCES;
            return -1;
        }
        fs->files[slot] = fd;
        fs->writable[slot] = false;
        return slot + QFP_FS_FD_BASE;
    }
    if (t.domain == QFP_DOM_TPL_FILE) {
        if (fs->tpl_dir < 0) { errno = EACCES; return -1; }
        int slot = -1;
        for (int i = 0; i < QFP_FS_MAX_FILES; i++)
            if (fs->files[i] < 0) { slot = i; break; }
        if (slot < 0) { errno = EMFILE; return -1; }
        int safe_flags = (r->flags & (O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | O_EXCL)) |
                         O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK;
        int fd = openat(fs->tpl_dir, t.comp1, safe_flags, 0600);
        if (fd < 0) return -1;
        struct stat st;
        if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_nlink != 1 ||
            st.st_uid != geteuid() || (st.st_mode & 077) ||
            (uint64_t)st.st_size > QFP_FS_MAX_TPL_FILE_SIZE) {
            close(fd);
            errno = EACCES;
            return -1;
        }
        fs->files[slot] = fd;
        fs->writable[slot] = writing != 0;
        return slot + QFP_FS_FD_BASE;
    }
    errno = EACCES;
    return -1;
}

static inline int qfp_fs_dispatch(struct qfp_fs *fs, void *memory, size_t size)
{
    uint8_t req[FILE_SERVICE_BUF_LEN];
    if (!fs || !memory || size < sizeof(req)) return 2;
    memcpy(req, memory, sizeof(req));
    uint32_t cmd = qfp_get_le32(req);
    memset(memory, 0, sizeof(req));
    qfp_put_le32(memory, cmd);

    int ret = -1;
    size_t ret_off = 4;
    bool update_errno = true;
    errno = EROFS;

    switch (cmd) {
    case TZ_FS_MSG_CMD_FILE_OPEN:
        ret = qfp_fs_open_file(fs, (const void *)req);
        break;

    case TZ_FS_MSG_CMD_FILE_READ: {
        const tz_file_read_req_t *r = (const void *)req;
        tz_file_read_rsp_t *out = memory;
        ret_off = offsetof(tz_file_read_rsp_t, ret);
        int fd = qfp_fs_get_fd(fs, r->fd, NULL);
        if (fd < 0) break;
        if (r->count > sizeof(out->buf)) { errno = EINVAL; break; }
        ssize_t n;
        do { n = read(fd, out->buf, r->count); } while (n < 0 && errno == EINTR);
        if (n >= 0) ret = (int)n;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_WRITE: {
        const tz_file_write_req_t *r = (const void *)req;
        bool writable = false;
        int fd = qfp_fs_get_fd(fs, r->fd, &writable);
        if (fd < 0) break;
        if (!writable) { errno = EROFS; break; }
        if (r->count > sizeof(r->buf)) { errno = EINVAL; break; }
        off_t pos = lseek(fd, 0, SEEK_CUR);
        if (pos < 0 || (uint64_t)pos > QFP_FS_MAX_TPL_FILE_SIZE ||
            (uint64_t)r->count > QFP_FS_MAX_TPL_FILE_SIZE - (uint64_t)pos) {
            errno = EFBIG;
            break;
        }
        size_t done = 0;
        while (done < r->count) {
            ssize_t n = write(fd, r->buf + done, r->count - done);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) { if (n == 0) errno = EIO; done = 0; ret = -1; goto write_done; }
            done += (size_t)n;
        }
        ret = (int)done;
    write_done:
        break;
    }

    case TZ_FS_MSG_CMD_FILE_CLOSE: {
        const tz_file_close_req_t *r = (const void *)req;
        bool writable = false;
        int fd = qfp_fs_get_fd(fs, r->fd, &writable);
        if (fd < 0) break;
        int sync_err = (writable && fsync(fd)) ? errno : 0;
        int close_rc = close(fd);
        int close_err = close_rc ? errno : 0;
        fs->files[r->fd - QFP_FS_FD_BASE] = -1;
        fs->writable[r->fd - QFP_FS_FD_BASE] = false;
        if (sync_err) { errno = sync_err; ret = -1; }
        else if (close_rc) { errno = close_err; ret = -1; }
        else ret = 0;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_LSEEK: {
        const tz_file_lseek_req_t *r = (const void *)req;
        int fd = qfp_fs_get_fd(fs, r->fildes, NULL);
        if (fd < 0) break;
        if (r->whence != SEEK_SET && r->whence != SEEK_CUR && r->whence != SEEK_END) {
            errno = EINVAL;
            break;
        }
        off_t pos = lseek(fd, r->offset, r->whence);
        if (pos >= 0 && pos <= INT32_MAX) ret = (int)pos;
        else if (pos >= 0) errno = EOVERFLOW;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_UNLINK:
    case TZ_FS_MSG_CMD_FILE_REMOVE: {
        const tz_file_unlink_req_t *r = (const void *)req;
        struct qfp_fs_target t;
        if (qfp_fs_classify(r->pathname, sizeof(r->pathname), &t) < 0 ||
            t.domain != QFP_DOM_TPL_FILE || fs->tpl_dir < 0) {
            errno = EROFS;
            break;
        }
        ret = unlinkat(fs->tpl_dir, t.comp1, 0);
        if (!ret && fsync(fs->tpl_dir)) ret = -1;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_RENAME: {
        const tz_file_rename_req_t *r = (const void *)req;
        struct qfp_fs_target from, to;
        if (qfp_fs_classify(r->oldfilename, sizeof(r->oldfilename), &from) < 0 ||
            qfp_fs_classify(r->newfilename, sizeof(r->newfilename), &to) < 0 ||
            from.domain != QFP_DOM_TPL_FILE || to.domain != QFP_DOM_TPL_FILE ||
            fs->tpl_dir < 0) {
            errno = EROFS;
            break;
        }
        ret = renameat(fs->tpl_dir, from.comp1, fs->tpl_dir, to.comp1);
        if (!ret && fsync(fs->tpl_dir)) ret = -1;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_SYNC:
        if (fs->tpl_dir >= 0) ret = fsync(fs->tpl_dir);
        else ret = 0;
        break;

    case TZ_FS_MSG_CMD_FILE_LSTAT: {
        const tz_file_lstat_req_t *r = (const void *)req;
        tz_file_lstat_rsp_t *out = memory;
        ret_off = offsetof(tz_file_lstat_rsp_t, ret);
        struct qfp_fs_target t;
        int cr = qfp_fs_classify(r->path, sizeof(r->path), &t);
        if (cr < 0) { errno = -cr; break; }
        struct stat st;
        if (t.domain == QFP_DOM_CAL_ROOT) {
            if (fs->cal_dir < 0) { errno = ENOENT; break; }
            ret = fstat(fs->cal_dir, &st);
        } else if (t.domain == QFP_DOM_TPL_ROOT) {
            if (fs->tpl_dir < 0) { errno = ENOENT; break; }
            ret = fstat(fs->tpl_dir, &st);
        } else if (t.domain == QFP_DOM_CAL_REL) {
            int parent = -1;
            const char *leaf = NULL;
            bool close_parent = false;
            if (qfp_fs_open_cal_parent(fs, &t, &parent, &leaf, &close_parent) < 0) break;
            ret = fstatat(parent, leaf, &st, AT_SYMLINK_NOFOLLOW);
            int saved = errno;
            if (close_parent) close(parent);
            errno = saved;
            if (!ret && S_ISLNK(st.st_mode)) { errno = ELOOP; ret = -1; }
        } else if (t.domain == QFP_DOM_TPL_FILE) {
            if (fs->tpl_dir < 0) { errno = ENOENT; break; }
            ret = fstatat(fs->tpl_dir, t.comp1, &st, AT_SYMLINK_NOFOLLOW);
            if (!ret && S_ISLNK(st.st_mode)) { errno = ELOOP; ret = -1; }
        }
        if (!ret) qfp_fs_fill_stat(&out->buf, &st);
        break;
    }

    case TZ_FS_MSG_CMD_FILE_FSTAT: {
        const tz_file_fstat_req_t *r = (const void *)req;
        tz_file_fstat_rsp_t *out = memory;
        ret_off = offsetof(tz_file_fstat_rsp_t, ret);
        int fd = qfp_fs_get_fd(fs, r->filedes, NULL);
        if (fd < 0) break;
        struct stat st;
        ret = fstat(fd, &st);
        if (!ret) qfp_fs_fill_stat(&out->buf, &st);
        break;
    }

    case TZ_FS_MSG_CMD_FILE_TESTDIR: {
        const tz_file_testdir_req_t *r = (const void *)req;
        struct qfp_fs_target t;
        struct stat st;
        ret = 0;
        if (qfp_fs_classify(r->pathname, sizeof(r->pathname), &t) < 0) break;
        if (t.domain == QFP_DOM_CAL_ROOT && fs->cal_dir >= 0)
            ret = (fstat(fs->cal_dir, &st) == 0 && S_ISDIR(st.st_mode)) ? 1 : 0;
        else if (t.domain == QFP_DOM_TPL_ROOT && fs->tpl_dir >= 0)
            ret = (fstat(fs->tpl_dir, &st) == 0 && S_ISDIR(st.st_mode)) ? 1 : 0;
        else if (t.domain == QFP_DOM_CAL_REL && !t.comp2[0] && fs->cal_dir >= 0)
            ret = (fstatat(fs->cal_dir, t.comp1, &st, AT_SYMLINK_NOFOLLOW) == 0 &&
                   S_ISDIR(st.st_mode)) ? 1 : 0;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_MKDIR: {
        const tz_file_mkdir_req_t *r = (const void *)req;
        struct qfp_fs_target t;
        if (qfp_fs_classify(r->pathname, sizeof(r->pathname), &t) == 0 &&
            t.domain == QFP_DOM_TPL_ROOT && fs->tpl_dir >= 0) {
            ret = 0;
        } else {
            errno = EROFS;
            ret = -1;
        }
        break;
    }

    case TZ_FS_MSG_CMD_DIR_OPEN: {
        const tz_dir_open_req_t *r = (const void *)req;
        tz_dir_open_rsp_t *out = memory;
        ret_off = offsetof(tz_dir_open_rsp_t, ret);
        out->pdir = 0;
        struct qfp_fs_target t;
        int cr = qfp_fs_classify(r->pathname, sizeof(r->pathname), &t);
        if (cr < 0) { errno = -cr; break; }
        int slot = -1;
        for (int i = 0; i < QFP_FS_MAX_DIRS; i++)
            if (!fs->dirs[i]) { slot = i; break; }
        if (slot < 0) { errno = EMFILE; break; }
        int dfd = -1;
        if (t.domain == QFP_DOM_CAL_ROOT && fs->cal_dir >= 0)
            dfd = openat(fs->cal_dir, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        else if (t.domain == QFP_DOM_TPL_ROOT && fs->tpl_dir >= 0)
            dfd = openat(fs->tpl_dir, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        else if (t.domain == QFP_DOM_CAL_REL && !t.comp2[0] && fs->cal_dir >= 0)
            dfd = openat(fs->cal_dir, t.comp1, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        else
            errno = ENOENT;
        if (dfd < 0) break;
        DIR *d = fdopendir(dfd);
        if (!d) { int saved = errno; close(dfd); errno = saved; break; }
        fs->dirs[slot] = d;
        out->pdir = (uint64_t)(slot + 1);
        ret = 0;
        break;
    }

    case TZ_FS_MSG_CMD_DIR_READ: {
        const tz_dir_read_req_t *r = (const void *)req;
        tz_dir_read_rsp_t *out = memory;
        ret_off = offsetof(tz_dir_read_rsp_t, ret);
        if (r->pdir == 0 || r->pdir > QFP_FS_MAX_DIRS || !fs->dirs[r->pdir - 1]) {
            errno = EBADF;
            break;
        }
        errno = 0;
        struct dirent *de = readdir(fs->dirs[r->pdir - 1]);
        if (de) {
            out->pdirent.d_ino = de->d_ino;
            out->pdirent.d_off = de->d_off;
            out->pdirent.d_reclen = de->d_reclen;
            out->pdirent.d_type = de->d_type;
            snprintf(out->pdirent.d_name, sizeof(out->pdirent.d_name), "%s", de->d_name);
            ret = 0;
        } else {
            ret = -1;
            if (errno == 0) {
                fs->last_errno = 0;
                update_errno = false;
            }
        }
        break;
    }

    case TZ_FS_MSG_CMD_DIR_CLOSE: {
        const tz_dir_close_req_t *r = (const void *)req;
        if (r->pdir == 0 || r->pdir > QFP_FS_MAX_DIRS || !fs->dirs[r->pdir - 1]) {
            errno = EBADF;
            break;
        }
        ret = closedir(fs->dirs[r->pdir - 1]);
        fs->dirs[r->pdir - 1] = NULL;
        break;
    }

    case TZ_FS_MSG_CMD_FILE_GET_ERRNO:
        ret = fs->last_errno;
        update_errno = false;
        break;

    default:
        fprintf(stderr, "QFP FS unsupported command %#x\n", cmd);
        return 2;
    }

    if (ret < 0 && update_errno) fs->last_errno = errno;
    int32_t r32 = ret;
    memcpy((uint8_t *)memory + ret_off, &r32, 4);
    return 0;
}

#endif
