// SPDX-License-Identifier: Apache-2.0
#pragma once
#include <atomic>
#include <cerrno>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <sys/ioctl.h>
#include <unistd.h>
using std::atomic_int;
extern "C" {
#include "qcomtee_object.h"
#include "qcomtee_object_types.h"
}
namespace pdx {
using Ref = qcomtee_object *;
using Param = qcomtee_param;
inline Param in(const void *p, size_t n) {
    Param v{};
    v.attr = QCOMTEE_UBUF_INPUT;
    v.ubuf = {const_cast<void *>(p), n};
    return v;
}
inline Param out(void *p, size_t n) {
    Param v{};
    v.attr = QCOMTEE_UBUF_OUTPUT;
    v.ubuf = {p, n};
    return v;
}
inline Param obj() {
    Param v{};
    v.attr = QCOMTEE_OBJREF_OUTPUT;
    return v;
}
inline void drop(Ref &p) {
    if (p)
        qcomtee_object_refs_dec(p);
    p = nullptr;
}
template <size_t N> int invoke(Ref r, unsigned method, Param (&p)[N]) {
    if (!r)
        return -ENODEV;
    qcomtee_result_t status = UINT32_MAX;
    return qcomtee_object_invoke(r, method, p, N, &status) ? -EIO : static_cast<int>(status);
}
extern int stage;
extern bool closed;
int client(Ref &);
int lookup(const char *name, Ref &);
bool clean();
} // namespace pdx
#ifdef PDX_WORKER
namespace pdx {
enum class Operation { Passive, Verify, Enroll, Delete };
extern Operation operation;
extern bool authorized;
int waitContact(int, int);
} // namespace pdx
#endif
