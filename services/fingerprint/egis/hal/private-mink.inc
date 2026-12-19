// Android Mink object lifetime with the Linux QCOMTEE UAPI. No IPC endpoint.
#include <time.h>
enum class Kind { Env, Loader, Controller, App };
template <Kind kind> int32_t direct(ObjectCxt c, ObjectOp op, ObjectArg *args, ObjectCounts n) {
    using namespace pdx;
    auto ref = static_cast<Ref>(c);
    if (op == Object_OP_release && n == 0) {
        drop(ref);
        return 0;
    }
    if (!args || !ref)
        return -EINVAL;
    if constexpr (kind == Kind::App) {
        if (op != 0 || n != ObjectCounts_pack(1, 2, 0, 0) || args[2].b.size != 4 ||
            (args[0].bi.size != 1040 && args[0].bi.size != 2064) ||
            (args[1].b.size != 0 && args[1].b.size != 2048))
            return -EINVAL;
        uint32_t cmd;
        memcpy(&cmd, static_cast<const char *>(args[0].bi.ptr) + 20, 4);
        using Id = egistec::bix::CommandId;
#ifdef PDX_WORKER
        // Sony operations only, after successful selection of the one private
        // namespace. No externally supplied command numbers or raw messages.
        if (stage == 123) {
            const bool enroll = operation == Operation::Enroll && authorized;
            const bool verify = operation == Operation::Verify;
            switch (static_cast<Id>(cmd)) {
            case Id::kSpiPower:
            case Id::kGetProperty:
                break;
            case Id::kSetProperty:
            case Id::kServiceReply:
                if (!verify && !enroll)
                    return -EPERM;
                break;
            case Id::kVerifyStage:
                if (!verify)
                    return -EPERM;
                break;
            case Id::kEnrollSetup:
            case Id::kEnrollStage:
            case Id::kEnrollEnd:
            case Id::kSync:
                if (!enroll)
                    return -EPERM;
                break;
            case Id::kDelete:
                if (operation != Operation::Delete)
                    return -EPERM;
                break;
            default:
                return -EPERM;
            }
        } else
#endif
            switch (static_cast<Id>(cmd)) {
            case Id::kSpiPower:
                if (stage < 30)
                    stage = 30;
                break;
            case Id::kProbe:
                if (stage != 30)
                    return -EPERM;
                break;
            case Id::kSetMasterKey:
                if (stage != 33)
                    return -EPERM;
                stage = 34;
                break;
            case Id::kInitSensor:
                if (stage != 34)
                    return -EPERM;
                stage = 35;
                break;
            case Id::kSetConfig:
#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)
                if (stage == 44) {
                    stage = 120;
                    break;
                }
#endif
                if (stage != 52)
                    return -EPERM;
                stage = 36;
                break;
#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)
            case Id::kSetDataPath:
                if (stage != 121)
                    return -EPERM;
                stage = 122;
                break;
#endif
            case Id::kGetProperty:
#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)
                if ((stage == 120 || stage == 122) && args[1].b.size == 2048) {
                    stage++;
                    break;
                }
#endif
                if (stage != 36 && stage != 37)
                    return -EPERM;
                stage++;
                break;
            case Id::kChallenge:
                if (stage != 39 || args[1].b.size != 2048)
                    return -EPERM;
                stage = 44;
                break;
            case Id::kSync:
                if (stage != 38)
                    return -EPERM;
                stage = 39;
                break;
            default:
                return -EPERM;
            }
        Param data[] = {in(args[0].bi.ptr, args[0].bi.size), out(args[1].b.ptr, args[1].b.size),
                        out(args[2].b.ptr, args[2].b.size)};
        const bool init = static_cast<Id>(cmd) == Id::kInitSensor;
        static int duration = 0;
        timespec start{}, finish{};
        if (init)
            clock_gettime(CLOCK_MONOTONIC, &start);
        errno = 0;
        int rc = invoke(ref, 0, data);
        int sysError = errno;
        if (stage == 103 && static_cast<Id>(cmd) == Id::kSpiPower) {
            // The HAL's mandatory shutdown, never a second init attempt.
            stage = rc == -90 ? 81 + duration : (!rc ? 86 : 87);
        }
        if (init) {
            clock_gettime(CLOCK_MONOTONIC, &finish);
            long ns = (finish.tv_sec - start.tv_sec) * 1000000000L + finish.tv_nsec - start.tv_nsec;
            duration = ns < 10000000    ? 0
                       : ns < 100000000 ? 1
                       : ns < 150000000 ? 2
                       : ns < 200000000 ? 3
                       : ns < 250000000 ? 4
                       : ns < 350000000 ? 5
                       : ns < 500000000 ? 6
                       : ns < 750000000 ? 7
                                        : 8;
            if (!rc)
                stage = 51;
            else if (rc >= -103 && rc <= -90)
                stage = 90 + rc + 103;
            else if (rc > 0 && rc <= 31)
                stage = rc <= 19 ? 103 + rc : 63;
            else if (rc == -EIO) {
                switch (sysError) {
                case ENOMEM:
                    stage = 54;
                    break;
                case EINVAL:
                    stage = 55;
                    break;
                case ETIMEDOUT:
                    stage = 56;
                    break;
                case EIO:
                    stage = 57;
                    break;
                case EBUSY:
                    stage = 58;
                    break;
                case EPERM:
                case EACCES:
                    stage = 59;
                    break;
                default:
                    stage = 60;
                }
            } else
                stage = rc < 0 ? 61 : 62;
        }
        if (rc || data[2].ubuf.size != 4 || data[1].ubuf.size > args[1].b.size)
            return -EIO;
        int32_t status;
        memcpy(&status, args[2].b.ptr, 4);
        // Only the numeric sensor init result is diagnostic. No payloads.
        if (init)
            stage = !status ? 52 : (status > 0 && status <= 16 ? 64 + status : 53);
        if (static_cast<Id>(cmd) == Id::kProbe) {
            if (status != 1)
                return -EPROTO;
            stage = 31;
        }
        return 0;
    } else if constexpr (kind == Kind::Controller) {
        stage = 24;
        if (op != 2 || n != ObjectCounts_pack(0, 0, 0, 1))
            return -EINVAL;
        Param get[] = {obj()};
        if (invoke(ref, 2, get) || !get[0].object)
            return -EIO;
        args[0].o = {direct<Kind::App>, get[0].object};
        return 0;
    } else {
        if (op || n != ObjectCounts_pack(1, 0, 0, 1))
            return -EINVAL;
        if constexpr (kind == Kind::Env) {
            uint32_t uid = 0;
            if (args[0].bi.size != 4)
                return -EINVAL;
            memcpy(&uid, args[0].bi.ptr, 4);
            if (uid != 3)
                return -EPERM;
            stage = 22;
        } else {
            if (args[0].bi.size != 3563608)
                return -EINVAL;
            stage = 23;
        }
        Param req[] = {in(args[0].bi.ptr, args[0].bi.size), obj()};
        if (invoke(ref, 0, req) || !req[1].object)
            return -EIO;
        args[1].o = {direct < kind == Kind::Env ? Kind::Loader : Kind::Controller >, req[1].object};
        return 0;
    }
}
int LinuxEnvironment(Object *env) {
    pdx::Ref handle = nullptr;
#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)
    if (pdx::stage >= 44)
        return -EPERM; // No retry or second TA after a failed path selection
#endif
    pdx::stage = 21;
    if (pdx::client(handle))
        return -ENODEV;
    *env = {direct<Kind::Env>, handle};
    return 0;
}
