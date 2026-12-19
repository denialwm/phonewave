// SPDX-License-Identifier: LGPL-2.1-or-later
#include "goodix-worker-ops.h"
#include <signal.h>
volatile sig_atomic_t worker_stopping;
#include "goodix-authorization.h"
_Static_assert(GOODIX_NATIVE_GROUP == 941003, "Phonewave namespace changed");
int egis_authorize(uint64_t challenge, uint8_t token[69]) {
    return worker_authorize(NULL, challenge, token);
}
