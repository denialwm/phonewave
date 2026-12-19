// SPDX-License-Identifier: Apache-2.0
#include "client-env.h"
#include "egistec/EgisFpDevice.h"
#include "sensor/TemplateDir.h"
#include <fcntl.h>
#include <linux/tee.h>
#include <linux/tee_fp.h>
#include <stdexcept>
#include <sys/stat.h>
#include <utility>
extern "C" {
#include "irq-wait.h"
}

namespace pdx {
int stage = 10;
bool closed = false;
static int connectEnv(Ref &env) {
    int fd = open("/dev/tee0", O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0)
        return -ENODEV;
    tee_ioctl_version_data ver{};
    bool good = !ioctl(fd, TEE_IOC_VERSION, &ver) && ver.impl_id == TEE_IMPL_ID_QTEE &&
                (ver.gen_caps & TEE_GEN_CAP_OBJREF);
    close(fd);
    if (!good || geteuid() != 0)
        return -ENODEV;
    Ref root = qcomtee_object_root_init("/dev/tee0", ioctl, nullptr, nullptr);
    if (!root)
        return -ENODEV;
    const uint8_t ident[] = {0xa2, 1,   0x1a, 0,   0,   0,   0,   3,  0x68,
                             'e',  'g', 'i',  's', '-', 'h', 'a', 'l'};
    Param reg[] = {in(ident, sizeof ident), obj()};
    int rc = invoke(root, 1, reg);
    drop(root);
    if (rc || !reg[1].object)
        return -EIO;
    env = reg[1].object;
    return 0;
}
int client(Ref &env) {
    static ClientEnvironment shared;
    return shared.acquire(env, connectEnv);
}
int lookup(const char *name, Ref &app) {
    Ref env = nullptr;
    if (client(env))
        return -EIO;
    uint32_t service = 122, arch = 0;
    Param get[] = {in(&service, 4), obj()};
    int rc = invoke(env, 0, get);
    drop(env);
    if (rc || !get[1].object)
        return -EIO;
    Param find[] = {in(name, strlen(name)), out(&arch, 4), obj()};
    rc = invoke(get[1].object, 2, find);
    drop(get[1].object);
    if (rc)
        return rc;
    app = find[2].object;
    if (!app || arch != 2) {
        drop(app);
        return -EPROTO;
    }
    return 0;
}
bool clean() {
    Ref old = nullptr;
    int rc = lookup("egisap", old);
    drop(old);
    return rc == 23;
}
} // namespace pdx
namespace egistec {
// Single device per process. Compare with the reset counter on acquisition.
static uint32_t acquiredReset;
EgisFpDevice::EgisFpDevice() {
    pdx::stage = 18;
    int fd = open("/dev/tee_fp", O_RDWR | O_CLOEXEC | O_NONBLOCK | O_NOFOLLOW);
    tee_fp_state s{};
    struct stat st{};
    if (fd < 0 || fstat(fd, &st) || !S_ISCHR(st.st_mode) || st.st_uid ||
        (st.st_mode & 0777) != 0600 || ioctl(fd, TEE_FP_IOC_GET_STATE, &s) || s.version != 1 ||
        s.powered || !pdx::clean()) {
        if (fd >= 0)
            close(fd);
        throw std::runtime_error("device unavailable");
    }
    acquiredReset = s.reset_sequence;
    mFd = fd;
    mProtocol = Protocol::kBix;
}
EgisFpDevice::EgisFpDevice(EgisFpDevice &&dev) noexcept
    : mFd(std::exchange(dev.mFd, -1)), mPowered(std::exchange(dev.mPowered, false)),
      mProtocol(dev.mProtocol) {}
EgisFpDevice::~EgisFpDevice() {
    if (mFd >= 0) {
        tee_fp_state s{};
        bool off =
            !PowerOff() && !ioctl(mFd, TEE_FP_IOC_GET_STATE, &s) && s.version == 1 && !s.powered;
        pdx::closed = !close(mFd) && off;
    }
}
int EgisFpDevice::PowerOn() const {
    tee_fp_state before{}, after{};
    if (mPowered) {
        if (ioctl(mFd, TEE_FP_IOC_GET_STATE, &before) || !before.powered ||
            before.reset_sequence != acquiredReset || before.version != 1) {
            pdx::stage = 49;
            return -EIO;
        }
        return 0;
    }
    if (ioctl(mFd, TEE_FP_IOC_GET_STATE, &before) || before.powered ||
        before.reset_sequence != acquiredReset || ioctl(mFd, TEE_FP_IOC_ENABLE_HELD)) {
        pdx::stage = 49;
        return -EIO;
    }
    mPowered = true;
    if (ioctl(mFd, TEE_FP_IOC_GET_STATE, &after) || !after.powered ||
        after.reset_sequence != before.reset_sequence) {
        pdx::stage = 49;
        return -EIO;
    }
    return 0;
}
int EgisFpDevice::Reset() const {
    tee_fp_state before{}, after{};
    if (ioctl(mFd, TEE_FP_IOC_GET_STATE, &before) || !before.powered ||
        ioctl(mFd, TEE_FP_IOC_RESET) || ioctl(mFd, TEE_FP_IOC_GET_STATE, &after) ||
        !after.powered || after.reset_sequence != before.reset_sequence + 1) {
        pdx::stage = 48;
        return -EIO;
    }
    acquiredReset = after.reset_sequence;
    return 0;
}
int EgisFpDevice::PowerOff() const {
    if (mPowered && ioctl(mFd, TEE_FP_IOC_DISABLE_POWER))
        return -errno;
    mPowered = false;
    return 0;
}
Wake EgisFpDevice::WaitForFinger(const sensor::CancelToken &token, int ms) const {
    uint32_t seq;
    if (token.IsCanceled())
        return Wake::kCanceled;
#ifdef PDX_WORKER
    (void)seq;
    int rc = pdx::waitContact(mFd, ms);
#else
    int rc = egis_wait_irq(mFd, token.GetFd(), ms < 0 ? 30000 : ms, &seq);
#endif
    if (rc == -ECANCELED || token.IsCanceled())
        return Wake::kCanceled;
    if (rc == -ETIMEDOUT)
        return Wake::kTimeout;
    return rc ? Wake::kError : Wake::kFinger;
}
} // namespace egistec
#ifdef PDX_WORKER
namespace sensor {
static constexpr char base[] = "/var/lib/phonewave-fingerprint";
// BIX sends this logical name to the existing Phonewave GPFS listener.
// Never use it as a host path. The systemd mount is private to the listener.
static constexpr char wire[] = "/data/vendor_de/0/fpdata";
static constexpr char path[] = "/var/lib/phonewave-fingerprint/egis-941003";
static bool safeDir(const char *name) {
    struct stat st{};
    return !lstat(name, &st) && S_ISDIR(st.st_mode) && !st.st_uid && (st.st_mode & 07777) == 0700;
}
std::string TemplateDir(int32_t uid) {
    if (uid != 941003)
        throw std::runtime_error("namespace");
    return wire;
}
void EnsureTemplateDir(const std::string &dir) {
    if (dir != wire || !safeDir(base) || !safeDir(path))
        throw std::runtime_error("state directory");
}
} // namespace sensor
#endif
