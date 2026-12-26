// SPDX-License-Identifier: MIT
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/qrtr.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>
#include <time.h>
#include "qms_registry.h"
#include "qms_ready.h"
#include <grp.h>
#include <sys/prctl.h>
#include <sys/resource.h>

static int wait_service(void)
{
    int fd = socket(AF_QIPCRTR, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct sockaddr_qrtr ns = {.sq_family = AF_QIPCRTR};
    socklen_t len = sizeof(ns);
    if (fd < 0 || getsockname(fd, (void *)&ns, &len))
        return -1;
    ns.sq_port = QRTR_PORT_CTRL;
    struct qrtr_ctrl_pkt pkt = {.cmd = QRTR_TYPE_NEW_LOOKUP};
    pkt.server.service = 90;
    if (sendto(fd, &pkt, sizeof pkt, 0, (void *)&ns, len) != sizeof pkt)
        return -1;
    struct pollfd p = {.fd = fd, .events = POLLIN};
    struct timespec start, now;
    clock_gettime(CLOCK_BOOTTIME, &start);
    while (poll(&p, 1, 1000) >= 0) {
        clock_gettime(CLOCK_BOOTTIME, &now);
        if (now.tv_sec - start.tv_sec >= 90)
            break;
        if (!p.revents)
            continue;
        struct sockaddr_qrtr from;
        len = sizeof from;
        if (recvfrom(fd, &pkt, sizeof pkt, 0, (void *)&from, &len) != sizeof pkt)
            break;
        if (from.sq_port == QRTR_PORT_CTRL && from.sq_node == ns.sq_node &&
            pkt.cmd == QRTR_TYPE_NEW_SERVER && pkt.server.service == 90 && !pkt.server.node &&
            pkt.server.port) {
            close(fd);
            return 0;
        }
    }
    return -1;
}

static int sandbox(const char *root)
{
    if (chdir(root) ||
        mount("proc", "proc", "proc", MS_RDONLY | MS_NOSUID | MS_NOEXEC | MS_NODEV, NULL))
        return 1;
    unsigned long flags = MS_NOSUID | MS_NOEXEC;
    if (mount("tmpfs", "dev", "tmpfs", flags, "size=1m,mode=755") ||
        mount("tmpfs", "run", "tmpfs", flags | MS_NODEV, "size=1m,mode=700") ||
        mount("tmpfs", "data", "tmpfs", flags | MS_NODEV, "size=4m,mode=755") || chroot(".") ||
        chdir("/"))
        return 2;
    umask(0);
    if (mknod("/dev/null", S_IFCHR | 0666, makedev(1, 3)) ||
        mknod("/dev/zero", S_IFCHR | 0666, makedev(1, 5)) ||
        mknod("/dev/urandom", S_IFCHR | 0444, makedev(1, 9)))
        return 3;
    umask(022);
    return 0;
}

static int ready_file(const char *name)
{
    char buf[3];
    int fd = open(name, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return 0;
    int ok = read(fd, buf, 3) == 3 && !memcmp(buf, "ok ", 3);
    close(fd);
    return ok;
}

static pid_t qpid, qmgr[2];
static int qstart(void)
{
    mkdir("/dev/binderfs", 0755);
    if (mount("binder", "/dev/binderfs", "binder", MS_NOSUID | MS_NOEXEC, NULL))
        return 1;
    int ctrl = open("/dev/binderfs/binder-control", O_RDWR | O_CLOEXEC);
    if (ctrl < 0)
        return 2;
    for (int i = 0; i < 2; i++) {
        const char *name = i ? "vndbinder" : "binder";
        struct binderfs_device req = {0};
        strcpy(req.name, name);
        if (ioctl(ctrl, BINDER_CTL_ADD, &req) && errno != EEXIST)
            return 3;
        char node[64], path[64];
        snprintf(node, sizeof node, "/dev/%s", name);
        snprintf(path, sizeof path, "/dev/binderfs/%s", name);
        if (chown(path, 1000, 1001) || chmod(path, 0660) || symlink(path, node))
            return 4;
        qmgr[i] = fork();
        if (qmgr[i] < 0)
            return 5;
        if (!qmgr[i]) {
            close(ctrl);
            int log = open(i ? "/run/qv" : "/run/qb", O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
            if (log < 0 || setgroups(0, NULL) || setgid(1000) || setuid(1000))
                _exit(10);
            _exit(qmanager(node, log));
        }
    }
    close(ctrl);
    mkdir("/data", 0755);
    mkdir("/data/vendor", 0755);
    mkdir("/data/vendor/qms", 0700);
    if (chown("/data/vendor/qms", 1001, 1001))
        return 6;
    int tries = 100;
    while (!ready_file("/run/qv") || !ready_file("/run/qb")) {
        if (!--tries)
            return 7;
        usleep(50000);
    }
    if (qready())
        return 9;
    int checker = fork();
    if (!checker) {
        if (setgroups(0, NULL) || setgid(1001) || setuid(1001) ||
            setenv("LD_LIBRARY_PATH", "/qms", 1))
            _exit(120);
        execl("/qms/linker64", "/qms/linker64", "/qprop", NULL);
        _exit(121);
    }
    if (checker < 0)
        return 10;
    int code;
    if (waitpid(checker, &code, 0) != checker || !WIFEXITED(code) || WEXITSTATUS(code))
        return 11;
    qpid = fork();
    if (!qpid) {
        struct rlimit cap = {0, 0};
        gid_t gids[] = {1001, 3010, 1010, 3003, 3005};
        int f = open("/dev/null", O_WRONLY | O_CLOEXEC);
        if (f < 0 || dup2(f, 1) < 0 || dup2(f, 2) < 0 || setrlimit(RLIMIT_CORE, &cap) ||
            setgroups(5, gids) || setgid(1001) || setuid(1001) ||
            prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || setenv("LD_LIBRARY_PATH", "/qms", 1))
            _exit(120);
        execl("/qms/linker64", "/qms/linker64", "/qms/qms", NULL);
        _exit(121);
    }
    return qpid > 0 ? 0 : 8;
}

// The outer supervisor owns the namespace lifetime. Losing PID 1 also
// terminates the radio process and both managers before any restart.
int main(int argc, char **argv)
{
    if (argc != 2 || argv[1][0] != '/' || geteuid() != 0)
        return 64;
    if (wait_service()) {
        fprintf(stderr, "QRTR service 90 unavailable\n");
        return 65;
    }
    fprintf(stderr, "MPSS service 90 online\n");
    if (unshare(CLONE_NEWNS | CLONE_NEWPID) || mount(NULL, "/", NULL, MS_PRIVATE | MS_REC, NULL)) {
        perror("namespace");
        return 66;
    }
    pid_t init = fork();
    if (init < 0)
        return 67;
    if (init) {
        int st;
        if (waitpid(init, &st, 0) == init)
            fprintf(stderr, "namespace exit status=%d\n", st);
        return 68;
    }
    if (getpid() != 1 || clearenv())
        return 69;
    int rc = sandbox(argv[1]);
    if (rc) {
        fprintf(stderr, "sandbox stage=%d errno=%d\n", rc, errno);
        return 70;
    }
    rc = qstart();
    if (rc) {
        fprintf(stderr, "startup stage=%d errno=%d\n", rc, errno);
        return 71;
    }
    fprintf(stderr, "Binder registries and Bionic ready, QMS launched\n");
    int st;
    pid_t child;
    while ((child = wait(&st)) > 0) {
        if (child == qpid || child == qmgr[0] || child == qmgr[1]) {
            fprintf(stderr, "%s stopped status=%d\n", child == qpid ? "QMS" : "registry", st);
            break;
        }
    }
    return 72;
}
