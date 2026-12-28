/* SPDX-License-Identifier: LGPL-2.1-or-later */
/* One private request per root child; PINs and tokens never use argv or logs.
 * The phone has one PIN: root remembers its secure ID and handle, refuses a
 * second first enrollment, and takes only that handle. A PIN enrolled before
 * root kept it is adopted when it first verifies. Root may also verify against
 * its stored enrollment directly (h = 0, sid = 0), and an account password
 * checked through PAM (op = 4) resets the PIN under a fresh enrollment. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "gatekeeper-backend.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#ifdef GATEKEEPER_PAM
#include <dlfcn.h>
#include <pwd.h>
#endif

#define HEADER_SIZE 48u
#define REPLY_SIZE 40u
#define BODY_MAX (GATEKEEPER_HANDLE_MAX + 2 * GATEKEEPER_PASSWORD_MAX)
/* Where root keeps the enrollment; each worker's build names its own. */
#ifndef GATEKEEPER_STATE_DIRECTORY
#error "GATEKEEPER_STATE_DIRECTORY must name the worker's state directory"
#endif
#define STATE_DIRECTORY GATEKEEPER_STATE_DIRECTORY
#define STATE_MAGIC "NXGS1\0\0\0"
#define STATE_HEADER 20u

static uint32_t get32(const uint8_t *p)
{ return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t get64(const uint8_t *p)
{ return get32(p) | (uint64_t)get32(p + 4) << 32; }
static void put32(uint8_t *p, uint32_t v)
{ for (unsigned i = 0; i < 4; i++) p[i] = v >> (8 * i); }
static void put64(uint8_t *p, uint64_t v)
{ for (unsigned i = 0; i < 8; i++) p[i] = v >> (8 * i); }

static int64_t now_ms(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) return -1;
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int read_private(void *data, size_t size, int64_t deadline)
{
    uint8_t *p = data;
    while (size) {
        int64_t now = now_ms();
        if (now < 0) return -EIO;
        int64_t remaining = deadline - now;
        if (remaining <= 0) return -ETIMEDOUT;
        struct pollfd fd = {.fd = STDIN_FILENO, .events = POLLIN};
        int n = poll(&fd, 1, remaining > 1000 ? 1000 : (int)remaining);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 || fd.revents & (POLLERR | POLLNVAL)) return -EIO;
        if (!n) continue;
        ssize_t count = read(STDIN_FILENO, p, size);
        if (count < 0 && (errno == EINTR || errno == EAGAIN)) continue;
        if (count <= 0) return -ECANCELED;
        p += count; size -= count;
    }
    return 0;
}

static int write_private(int fd, const void *data, size_t size)
{
    const uint8_t *p = data;
    int64_t start = now_ms();
    if (start < 0) return -EIO;
    while (size) {
        int64_t now = now_ms();
        if (now < 0) return -EIO;
        int64_t remaining = start + 30000 - now;
        if (remaining <= 0) return -ETIMEDOUT;
        struct pollfd f = {.fd = fd, .events = POLLOUT};
        int n = poll(&f, 1, remaining > 1000 ? 1000 : (int)remaining);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 || f.revents & (POLLERR | POLLHUP | POLLNVAL)) return -EPIPE;
        if (!n) continue;
        ssize_t count = write(fd, p, size);
        if (count < 0 && (errno == EINTR || errno == EAGAIN)) continue;
        if (count <= 0) return -EPIPE;
        p += count; size -= count;
    }
    return 0;
}

static int validate_request_for(const uint8_t header[HEADER_SIZE], uid_t peer_uid)
{
    uint32_t op = get32(header + 8), h = get32(header + 32), p = get32(header + 36), n = get32(header + 40);
    uint64_t challenge = get64(header + 16), sid = get64(header + 24);
    if (memcmp(header, "NXGK1\0\0\0", 8) || get32(header + 12) || get32(header + 44) ||
        op < 1 || op > 4 || h > GATEKEEPER_HANDLE_MAX || p > GATEKEEPER_PASSWORD_MAX || n > GATEKEEPER_PASSWORD_MAX)
        return -EINVAL;
    if (op == 1 && (h || p || !n || challenge || sid)) return -EINVAL;
    if (op == 2 && (!h || !p || !n || challenge || !sid)) return -EINVAL;
    if (op == 3) {
        int stored = (!h && !sid);
        if (!p || n) return -EINVAL;
        if (stored && peer_uid != 0) return -EINVAL;
        if (!stored && (!h || !sid)) return -EINVAL;
    }
    if (op == 4 && (h || !p || !n || challenge || sid)) return -EINVAL;
    return 0;
}

/* The enrolled PIN as root keeps it: magic, secure ID, handle size, handle. */
struct enrollment { uint64_t sid; uint32_t handle_size; uint8_t handle[GATEKEEPER_HANDLE_MAX]; };

/* Held for the whole request; the socket accepts several at once. */
static int state_lock(int directory)
{
    int fd = openat(directory, "lock", O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) return -errno;
    if (flock(fd, LOCK_EX)) { int error = -errno; close(fd); return error; }
    return fd;
}

/* 1 with the enrollment, 0 when root keeps none, else -errno. */
static int state_load(int directory, struct enrollment *e)
{
    uint8_t bytes[STATE_HEADER + GATEKEEPER_HANDLE_MAX + 1];
    int fd = openat(directory, "enrollment", O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0) return errno == ENOENT ? 0 : -errno;
    size_t size = 0;
    for (;;) {
        ssize_t n = read(fd, bytes + size, sizeof(bytes) - size);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) { int error = -errno; close(fd); return error; }
        if (!n || (size += n) == sizeof(bytes)) break;
    }
    close(fd);
    if (size < STATE_HEADER || memcmp(bytes, STATE_MAGIC, 8)) return -EBADMSG;
    e->sid = get64(bytes + 8); e->handle_size = get32(bytes + 16);
    if (!e->sid || !e->handle_size || e->handle_size > GATEKEEPER_HANDLE_MAX ||
        size != STATE_HEADER + e->handle_size) return -EBADMSG;
    memcpy(e->handle, bytes + STATE_HEADER, e->handle_size);
    return 1;
}

/* Writes a sibling and renames it over the enrollment, so a crash keeps the old one. */
static int state_save(int directory, uint64_t sid, const uint8_t *handle, size_t handle_size)
{
    if (!sid || !handle_size || handle_size > GATEKEEPER_HANDLE_MAX) return -EINVAL;
    uint8_t bytes[STATE_HEADER + GATEKEEPER_HANDLE_MAX];
    memcpy(bytes, STATE_MAGIC, 8); put64(bytes + 8, sid); put32(bytes + 16, (uint32_t)handle_size);
    memcpy(bytes + STATE_HEADER, handle, handle_size);
    unlinkat(directory, ".enrollment.new", 0);
    int fd = openat(directory, ".enrollment.new", O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) return -errno;
    int ret = write_private(fd, bytes, STATE_HEADER + handle_size);
    if (!ret && fsync(fd)) ret = -errno;
    close(fd);
    if (!ret && renameat(directory, ".enrollment.new", directory, "enrollment")) ret = -errno;
    if (!ret && fsync(directory)) ret = -errno;
    if (ret) unlinkat(directory, ".enrollment.new", 0);
    return ret;
}

/* Whether a request may reach the TEE, given what root keeps. */
static int state_admits(uint32_t op, int kept, const struct enrollment *e,
    uint64_t sid, const uint8_t *handle, size_t handle_size)
{
    if (kept < 0) return kept;
    if (op == 1) return kept ? -EEXIST : 0;
    if (op == 4) return 0;
    if (op == 3 && !handle_size && !sid) return kept ? 0 : -ENOENT;
    if (kept && (sid != e->sid || handle_size != e->handle_size ||
        memcmp(handle, e->handle, handle_size))) return -ESTALE;
    return 0;
}

#ifdef GATEKEEPER_PAM
struct gw_pam_message { int msg_style; const char *msg; };
struct gw_pam_response { char *resp; int resp_retcode; };
struct gw_pam_conv {
    int (*conv)(int, const struct gw_pam_message **, struct gw_pam_response **, void *);
    void *appdata_ptr;
};

#define GW_PAM_SUCCESS 0
#define GW_PAM_BUF_ERR 5
#define GW_PAM_AUTH_ERR 7
#define GW_PAM_CRED_INSUFFICIENT 8
#define GW_PAM_AUTHINFO_UNAVAIL 9
#define GW_PAM_USER_UNKNOWN 10
#define GW_PAM_MAXTRIES 11
#define GW_PAM_CONV_ERR 19
#define GW_PAM_PROMPT_ECHO_OFF 1
#define GW_PAM_PROMPT_ECHO_ON 2
#define GW_PAM_TTY 3
#define GW_PAM_SILENT 0x8000
#define GW_PAM_DISALLOW_NULL_AUTHTOK 0x0001

static int gw_pam_converse(int num_msg, const struct gw_pam_message **msg,
    struct gw_pam_response **resp, void *appdata)
{
    if (num_msg < 1 || num_msg > 32 || !msg || !resp || !appdata) return GW_PAM_CONV_ERR;
    struct gw_pam_response *replies = calloc((size_t)num_msg, sizeof(*replies));
    if (!replies) return GW_PAM_BUF_ERR;
    for (int i = 0; i < num_msg; i++) {
        if (!msg[i]) continue;
        if (msg[i]->msg_style == GW_PAM_PROMPT_ECHO_OFF) {
            replies[i].resp = strdup((const char *)appdata);
            if (!replies[i].resp) {
                for (int j = 0; j < i; j++) free(replies[j].resp);
                free(replies);
                return GW_PAM_BUF_ERR;
            }
        } else if (msg[i]->msg_style == GW_PAM_PROMPT_ECHO_ON) {
            for (int j = 0; j < i; j++) free(replies[j].resp);
            free(replies);
            return GW_PAM_CONV_ERR;
        }
    }
    *resp = replies;
    return GW_PAM_SUCCESS;
}

static int pam_check_peer(uid_t peer_uid, const uint8_t *password, size_t password_size,
    struct gatekeeper_result *result)
{
    result->stage = "pam";
    if (!password || !password_size || password_size > GATEKEEPER_PASSWORD_MAX ||
        memchr(password, 0, password_size)) {
        result->service_status = -1;
        return -EACCES;
    }

    struct passwd pwd;
    struct passwd *pwd_res = NULL;
    char pwbuf[4096];
    if (getpwuid_r(peer_uid, &pwd, pwbuf, sizeof(pwbuf), &pwd_res) != 0 ||
        !pwd_res || !pwd.pw_name || !pwd.pw_name[0]) {
        result->service_status = -1;
        return -EACCES;
    }

    void *lib = dlopen("libpam.so.0", RTLD_NOW);
    if (!lib) return -EIO;
    typedef int (*start_fn)(const char *, const char *, const struct gw_pam_conv *, void **);
    typedef int (*step_fn)(void *, int);
    typedef int (*set_item_fn)(void *, int, const void *);
    start_fn p_start = (start_fn)dlsym(lib, "pam_start");
    step_fn p_end = (step_fn)dlsym(lib, "pam_end");
    step_fn p_auth = (step_fn)dlsym(lib, "pam_authenticate");
    step_fn p_acct = (step_fn)dlsym(lib, "pam_acct_mgmt");
    set_item_fn p_set = (set_item_fn)dlsym(lib, "pam_set_item");
    if (!p_start || !p_end || !p_auth || !p_acct || !p_set) return -EIO;

    char pw_cstr[GATEKEEPER_PASSWORD_MAX + 1];
    memcpy(pw_cstr, password, password_size);
    pw_cstr[password_size] = '\0';

    struct gw_pam_conv conv = { .conv = gw_pam_converse, .appdata_ptr = pw_cstr };
    void *handle = NULL;
    int r = p_start("login", pwd.pw_name, &conv, &handle);
    int ret = -EIO;
    if (r == GW_PAM_SUCCESS && handle) {
        (void)p_set(handle, GW_PAM_TTY, "phonewave-gatekeeper");
        r = p_auth(handle, GW_PAM_DISALLOW_NULL_AUTHTOK);
        if (r == GW_PAM_SUCCESS)
            r = p_acct(handle, GW_PAM_SILENT);
        (void)p_end(handle, r);
        if (r == GW_PAM_SUCCESS) {
            ret = 0;
        } else if (r == GW_PAM_AUTH_ERR || r == GW_PAM_USER_UNKNOWN ||
                   r == GW_PAM_MAXTRIES || r == GW_PAM_CRED_INSUFFICIENT ||
                   r == GW_PAM_AUTHINFO_UNAVAIL) {
            result->service_status = -1;
            ret = -EACCES;
        } else {
            ret = -EIO;
        }
    }
    gatekeeper_clear(pw_cstr, sizeof(pw_cstr));
    return ret;
}
#else
static int pam_check_peer(uid_t peer_uid, const uint8_t *password, size_t password_size,
    struct gatekeeper_result *result)
{
    (void)peer_uid; (void)password; (void)password_size;
    result->stage = "pam";
    return -ENOSYS;
}
#endif

/* A wrong PIN or password, and the wait after too many, are answers the
 * request asked for: the unit ends cleanly once the reply is out. A reply
 * that could not be sent, or a request the TEE could not serve, fails it. */
static int exit_status(int ret, int sent)
{
    return !sent && (!ret || ret == -EACCES || ret == -EAGAIN) ? 0 : 1;
}

int main(int argc, char **argv)
{
    const char *layout = NULL;
    if (argc == 3 && !strcmp(argv[1], "--layout"))
        layout = argv[2];
    else if (argc != 1)
        return 2;
    struct stat in_stat, out_stat;
    if (geteuid() || prctl(PR_SET_DUMPABLE, 0) ||
        fstat(STDIN_FILENO, &in_stat) || fstat(STDOUT_FILENO, &out_stat) ||
        !(S_ISFIFO(in_stat.st_mode) || S_ISSOCK(in_stat.st_mode)) ||
        !(S_ISFIFO(out_stat.st_mode) || S_ISSOCK(out_stat.st_mode))) return 2;
    uid_t peer_uid = (uid_t)-1;
    if (S_ISSOCK(in_stat.st_mode)) {
        struct ucred peer = {.pid = 0, .uid = (uid_t)-1, .gid = (gid_t)-1};
        socklen_t peer_len = sizeof(peer);
        if (getsockopt(STDIN_FILENO, SOL_SOCKET, SO_PEERCRED, &peer, &peer_len) < 0) return 2;
        peer_uid = peer.uid;
    } else {
        peer_uid = getuid();
    }
    signal(SIGPIPE, SIG_IGN);
    int records = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 3);
    if (records < 0) return 2;
    int flags = fcntl(records, F_GETFL);
    if (flags < 0 || fcntl(records, F_SETFL, flags | O_NONBLOCK) < 0 ||
        dup2(STDERR_FILENO, STDOUT_FILENO) < 0) { close(records); return 2; }
    uint8_t header[HEADER_SIZE] = {0}, reply[REPLY_SIZE] = {0};
    struct {
        uint8_t body[BODY_MAX], token[GATEKEEPER_HAT_SIZE];
        struct gatekeeper_credential current, next;
        struct enrollment kept;
    } *secrets = calloc(1, sizeof(*secrets));
    if (!secrets) { close(records); return 1; }
    struct gatekeeper_backend *backend = NULL; struct gatekeeper_result result = {0};
    size_t payload_size = 0; const void *payload = NULL; uint64_t sid = 0;
    int ret = mlock(secrets, sizeof(*secrets)) ? -errno : 0;
    int64_t now = now_ms(), deadline = now + 30000;
    if (!ret && now < 0) ret = -EIO;
    if (!ret) ret = read_private(header, sizeof(header), deadline);
    uint32_t op = get32(header + 8), h = get32(header + 32), p = get32(header + 36), n = get32(header + 40);
    uint64_t challenge = get64(header + 16);
    if (!ret) ret = validate_request_for(header, peer_uid);
    if (!ret) ret = read_private(secrets->body, (size_t)h + p + n, deadline);
    if (!ret && op == 4) {
        if (!S_ISSOCK(in_stat.st_mode))
            ret = -EPERM;
        else
            ret = pam_check_peer(peer_uid, secrets->body, p, &result);
    }
    int directory = -1, lock = -1, kept = 0;
    if (!ret) {
        directory = open(STATE_DIRECTORY, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        ret = directory < 0 ? -errno : 0;
    }
    if (!ret && (lock = state_lock(directory)) < 0) ret = lock;
    if (!ret) {
        kept = state_load(directory, &secrets->kept);
        ret = state_admits(op, kept, &secrets->kept, get64(header + 24), secrets->body, h);
    }
    if (!ret) ret = gatekeeper_backend_open(&backend, layout);
    if (!ret) {
        secrets->current.uid = GATEKEEPER_NATIVE_UID;
        if (op == 3 && !h && !get64(header + 24)) {
            secrets->current.secure_user_id = secrets->kept.sid;
            secrets->current.handle_size = secrets->kept.handle_size;
            memcpy(secrets->current.handle, secrets->kept.handle, secrets->kept.handle_size);
        } else {
            secrets->current.secure_user_id = get64(header + 24);
            secrets->current.handle_size = h;
            memcpy(secrets->current.handle, secrets->body, h);
        }
        if (op == 3) {
            ret = gatekeeper_backend_verify(backend, &secrets->current, challenge,
                secrets->body + h, p, secrets->token, &result);
            if (!ret && !kept)
                ret = state_save(directory, secrets->current.secure_user_id, secrets->current.handle, h);
            if (!ret) { payload = secrets->token; payload_size = GATEKEEPER_HAT_SIZE; sid = secrets->current.secure_user_id; }
        } else {
            ret = gatekeeper_backend_enroll(backend, GATEKEEPER_NATIVE_UID,
                op == 2 ? &secrets->current : NULL,
                op == 2 ? secrets->body + h : NULL, op == 2 ? p : 0,
                secrets->body + h + p, n, &secrets->next, &result);
            /* A fresh enrollment is usable only if the returned credential
             * verifies with the PIN that produced it. Keep both in locked memory. */
            if (!ret && (op == 1 || op == 4)) {
                ret = gatekeeper_backend_verify(backend, &secrets->next, 0,
                    secrets->body + h + p, n, secrets->token, &result);
                fprintf(stderr, "Gatekeeper enrollment verification result=%d service=%d stage=%s\n",
                    ret, result.service_status, result.stage ? result.stage : "unknown");
                gatekeeper_clear(secrets->token, sizeof(secrets->token));
            }
            if (!ret)
                ret = state_save(directory, secrets->next.secure_user_id, secrets->next.handle, secrets->next.handle_size);
            if (!ret) { payload = secrets->next.handle; payload_size = secrets->next.handle_size; sid = secrets->next.secure_user_id; }
        }
    }
    fprintf(stderr,"Gatekeeper operation=%u result=%d exchange=%d service=%d stage=%s reply=%zu offset=%zu major=%u\n",
        op,ret,result.exchange_status,result.service_status,result.stage?result.stage:"startup",
        result.reply_size,result.parse_offset,result.parse_major);
    gatekeeper_backend_close(backend);
    if (lock >= 0) close(lock);
    if (directory >= 0) close(directory);
    memcpy(reply, "NXGR1\0\0\0", 8);
    put32(reply + 8, (uint32_t)ret); put32(reply + 12, (uint32_t)result.service_status);
    put32(reply + 16, result.retry_ms); put32(reply + 20, GATEKEEPER_NATIVE_UID);
    put64(reply + 24, sid); put32(reply + 32, payload_size);
    int sent = write_private(records, reply, sizeof(reply));
    if (!sent && payload_size) sent = write_private(records, payload, payload_size);
    gatekeeper_clear(secrets, sizeof(*secrets)); munlock(secrets, sizeof(*secrets)); free(secrets);
    gatekeeper_clear(header, sizeof(header)); gatekeeper_clear(reply, sizeof(reply));
    close(records);
    return exit_status(ret, sent);
}
