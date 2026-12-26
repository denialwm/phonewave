// SPDX-License-Identifier: LGPL-2.1-or-later
// One Phonewave UFF operation per Sony session. No service socket of our own.
#include "egistec/bix/BixSensor.h"
#include "sensor/CancelToken.h"
#include <algorithm>
#include <charconv>
#include <csignal>
#include <linux/magic.h>
#include <poll.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/vfs.h>
extern "C" {
#include "irq-wait.h"
extern volatile sig_atomic_t worker_stopping;
int egis_authorize(uint64_t, uint8_t *);
}

namespace pdx {
using namespace std::literals;
using Sensor = egistec::bix::BixSensor;
using Ids = std::vector<uint32_t>;
constexpr int group = 941003;
Operation operation = Operation::Passive;
bool authorized = false;
static void stop(int) { worker_stopping = 1; }
static bool expect(std::string_view line) {
    for (char c : line) {
        pollfd p{0, POLLIN, 0};
        char ch;
        if (worker_stopping || poll(&p, 1, 3000) != 1 || p.revents != POLLIN ||
            read(0, &ch, 1) != 1 || ch != c)
            return false;
    }
    return true;
}
static bool emit(const char *line) {
    return !worker_stopping && write(1, line, strlen(line)) == (ssize_t)strlen(line);
}
// Waiting for a contact is the only suspendable state. SPI is gated here
// by BixSensor. Disarm IRQ before acknowledging a suspend to the bridge.
static bool down;
static bool contact() {
    if (down)
        return true;

    down = emit("UFW1 down\n") && expect("capture\n");
    return down;
}
int waitContact(int fd, int ms) {
    uint32_t seq;
    while (!worker_stopping) {
        int ret = egis_wait_irq(fd, 0, ms < 0 ? 30000 : ms, &seq);
        if (worker_stopping)
            return -ECANCELED;
        if (ret == -ETIMEDOUT && ms < 0)
            continue;
        if (operation == Operation::Verify && !down) {
            if (!ret)
                return contact() ? 0 : -ECANCELED;
            if (ret == -ECANCELED && expect("suspend\n") && emit("UFW1 suspended\n")) {
                pollfd ctl{0, POLLIN, 0};
                if (poll(&ctl, 1, -1) != 1 || !expect("resume\n") || !emit("UFW1 resumed\n"))
                    return -ECANCELED;
                continue;
            }
        }
        return ret;
    }
    return -ECANCELED;
}
static bool validHat(const hw_auth_token_t &hat, uint64_t challenge, unsigned type) {
    static_assert(sizeof(hat) == 69);
    const auto *b = hat.opaque;
    uint64_t reply = 0, sid = 0;
    memcpy(&reply, b + 1, 8);
    memcpy(&sid, b + 9, 8);
    return !b[0] && challenge && reply == challenge && sid && !b[25] && !b[26] && !b[27] &&
           b[28] == type && std::any_of(b + 37, b + 69, [](uint8_t x) { return x != 0; });
}
struct Reply {
    unsigned code = 0, id = 0;
    Ids list;
    bool send() const {
        for (auto fid : list)
            if (dprintf(1, "UFF1 item %u\n", fid) < 0)
                return false;
        return dprintf(1, "UFF1 result %u %u\n", code, id) > 0;
    }
};
static bool contains(const Ids &v, unsigned id) {
    return id && std::find(v.begin(), v.end(), id) != v.end();
}
static bool persistentSlot(Ids &ids, unsigned fid) {
    if (ids.empty() || ids.size() > 5 || !contains(ids, fid))
        return false;
    std::sort(ids.begin(), ids.end());
    return ids.front() != 0 && std::adjacent_find(ids.begin(), ids.end()) == ids.end();
}
struct Events final : sensor::SensorListener {
    sensor::CancelToken token;
    unsigned fid = 0;
    bool failed = false, final = false, rejected = false;
    uint64_t opId = 0;
    void fail() {
        failed = true;
        token.Cancel();
    }
    void progress(unsigned code, unsigned remaining) {
        if (worker_stopping || dprintf(1, "UFW1 sample %u %u 0 20\n", code, remaining) < 0 ||
            !expect("finish\n") || !emit("UFW1 idle\n") || !expect("capture\n"))
            fail();
    }
    void OnAcquired(sensor::Acquired a) override {
        if (operation == Operation::Enroll && a == sensor::Acquired::kInsufficient)
            progress(3, 1);
    }
    void OnEnrollProgress(uint32_t id, uint32_t remaining) override {
        if (!id || (fid && fid != id) || final || remaining > 19) {
            fail();
            return;
        }
        fid = id;
        if (remaining)
            progress(0, remaining);
        else
            final = true;
    }
    void OnAuthRejected() override {

        rejected = true;
        token.Cancel(); // fprintd owns retries and the failure budget.
    }
    void OnAuthAccepted(uint32_t id, const hw_auth_token_t &hat) override {

        if (rejected || !id || !validHat(hat, opId, 2)) {
            fail();
            return;
        }

        fid = id;
        final = true;
    }
};
struct Credential {
    hw_auth_token_t hat{};
    ~Credential() {
        explicit_bzero(&hat, sizeof hat);
        authorized = false;
    }
};
static bool run(Sensor &s, std::string_view op, uint32_t target, Reply &result) {
    int64_t challenge = 0;
    if (stage != 39 || s.GetHardwareVersion() != "Egistec 0617" || s.GenerateChallenge(challenge) ||
        stage != 44 || !challenge)
        return false;
    Ids ids;
    if (s.Enumerate(group, ids) || stage != 123 || ids.size() > 5 || worker_stopping)
        return false;
    std::sort(ids.begin(), ids.end());
    if (std::adjacent_find(ids.begin(), ids.end()) != ids.end())
        return false;
    if (operation == Operation::Passive) {
        if (op == "list")
            result.list = ids;
        return true;
    }
    if (operation == Operation::Delete) {
        if (!contains(ids, target) || s.Remove(group, target))
            return false;
        Ids after;
        if (s.Enumerate(group, after))
            return false;
        std::erase(ids, target);
        std::sort(after.begin(), after.end());
        return after == ids;
    }
    Events e;
    if (e.token.GetFd() < 0)
        return false;
    if (operation == Operation::Enroll) {
        Credential c;
        if (ids.size() >= 5 || egis_authorize(challenge, c.hat.opaque) ||
            !validHat(c.hat, challenge, 1) || !emit("UFW1 prepared\n") || !expect("capture\n") ||
            worker_stopping)
            return false;
        authorized = true;
        auto status = s.Enroll(group, c.hat, e, e.token);
        if (status != sensor::Outcome::kDone || e.failed || !e.final || contains(ids, e.fid) ||
            !e.fid)
            return false;
        result.id = e.fid;
        return true;
    }

    if (ids.empty() || getrandom(&e.opId, sizeof e.opId, 0) != sizeof e.opId || !e.opId ||
        !emit("UFW1 standby\n"))
        return false;

    auto status = s.Authenticate(group, e.opId, e, e.token);
    if (worker_stopping || e.failed) {
        return false;
    }
    if (e.rejected && status == sensor::Outcome::kCanceled && !e.final)
        result.code = 1;
    else if (status == sensor::Outcome::kDone && e.final && !e.rejected && contains(ids, e.fid))
        result.id = e.fid;
    else {
        return false;
    }

    return contact();
}
} // namespace pdx
int main(int argc, char **argv) {
    using namespace pdx;
    if ((argc != 3 && argc != 4) || getuid() || geteuid() || strcmp(argv[2], FP_TZ_FIRMWARE_PATH))
        return 2;
    std::string_view op(argv[1]);
    uint32_t target = 0;
    if (op == "delete") {
        if (argc != 4 || *argv[3] == '0')
            return 2;
        auto end = argv[3] + strlen(argv[3]);
        auto parsed = std::from_chars(argv[3], end, target);
        if (parsed.ec != std::errc{} || parsed.ptr != end || !target)
            return 2;
        operation = Operation::Delete;
    } else if (argc != 3)
        return 2;
    else if (op == "enroll")
        operation = Operation::Enroll;
    else if (op == "verify")
        operation = Operation::Verify;
    else if (op != "list" && op != "open" && op != "probe")
        return 2;
    struct rlimit zero = {0, 0};
    if (setrlimit(RLIMIT_CORE, &zero) || prctl(PR_SET_DUMPABLE, 0) ||
        prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || close_range(3, ~0U, 0) ||
        mlockall(MCL_CURRENT | MCL_FUTURE))
        return 11;
    struct statfs fs{};
    struct stat st{};
    if (statfs(FP_TZ_FIRMWARE_PATH, &fs) || fs.f_type != EROFS_SUPER_MAGIC_V1 ||
        lstat(FP_TZ_FIRMWARE_PATH, &st) || !S_ISREG(st.st_mode) || st.st_uid ||
        (st.st_mode & 022) || st.st_size != 3563608)
        return 13;
    struct sigaction a{};
    a.sa_handler = stop;
    sigemptyset(&a.sa_mask);
    if (sigaction(SIGTERM, &a, nullptr) || sigaction(SIGINT, &a, nullptr) ||
        sigaction(SIGPIPE, &a, nullptr))
        return 14;

    Reply result;
    bool success = false;
    try {
        egistec::EgisFpDevice device;
        if (device.PowerOn())
            return 18;
        Sensor s(std::move(device));

        success = run(s, op, target, result);
    } catch (...) {
        return 19;
    }
    if (!success || worker_stopping || !closed || !clean()) {

        return 20;
    }

    // End-of-enrollment success in an open TA is insufficient. A new,
    // independently initialized session must enumerate the same identifier.
    if (operation == Operation::Enroll) {

        closed = false;
        bool saved = false;
        try {
            egistec::EgisFpDevice device;
            if (device.PowerOn())
                return 23;
            Sensor sensor(std::move(device));
            int64_t challenge = 0;
            Ids ids;
            saved = stage == 39 && sensor.GetHardwareVersion() == "Egistec 0617" &&
                    !sensor.GenerateChallenge(challenge) && stage == 44 && challenge &&
                    !sensor.Enumerate(group, ids) && stage == 123 && persistentSlot(ids, result.id);
        } catch (...) {
            return 23;
        }
        if (!saved || worker_stopping || !closed || !clean()) {

            return 23;
        }
    }
    // The helper can pass a verify sample to libfprint immediately. Never
    // publish even the sample until Sony has powered down and released the TA.
    if (operation == Operation::Verify || operation == Operation::Enroll) {
        if (dprintf(1, "UFW1 sample %u 0 %u %u\n", result.code, result.id,
                    operation == Operation::Enroll ? 20 : 0) < 0 ||
            !expect("finish\n") || !emit("UFW1 cleaned\n"))
            return 21;
    }
    bool sent = !worker_stopping && result.send();

    return sent ? 0 : 22;
}
