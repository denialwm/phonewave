// SPDX-License-Identifier: Apache-2.0
#pragma once
#include "bridge.h"

namespace pdx {
// One environment per single-threaded HAL constructor. Each caller owns
// its own strong reference. Only the transport is shared, never an app.
class ClientEnvironment {
    Ref handle = nullptr;

  public:
    ClientEnvironment() = default;
    ClientEnvironment(const ClientEnvironment &) = delete;
    ClientEnvironment &operator=(const ClientEnvironment &) = delete;
    ~ClientEnvironment() { drop(handle); }

    int acquire(Ref &target, int (*connect)(Ref &)) {
        if (target)
            return -EINVAL;
        if (!handle) {
            Ref fresh = nullptr;
            int rc = connect(fresh);
            if (rc || !fresh) {
                drop(fresh);
                return rc ? rc : -EIO;
            }
            handle = fresh;
        }
        if (qcomtee_object_refs_inc(handle))
            return -ENODEV;
        target = handle;
        return 0;
    }
};
} // namespace pdx
