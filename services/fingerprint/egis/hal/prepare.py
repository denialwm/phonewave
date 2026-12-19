"""Build a private Linux edition of the pinned Sony HAL. No Binder or raw IPC server."""

from pathlib import Path
import sys

src, build = map(Path, sys.argv[1:])


def put(name, data):
    p = build / name
    p.parent.mkdir(exist_ok=True, parents=True)
    p.write_text(data)


def part(path):
    return (src / path).read_text()


def cut(s, start, end, replacement):
    assert s.count(start) == 1 and s.count(end) == 1
    return s[: s.index(start)] + replacement + s[s.index(end) :]


# Use only the Linux object transport for Egis. No legacy DMA backend.
s = part("egistec/bix/BixTrustlet.cpp")
s = cut(
    s,
    "void BixTrustlet::Load() {",
    "void BixTrustlet::LoadMink() {",
    "void BixTrustlet::Load() { LoadMink(); }\n\n",
)
s = cut(s, "void BixTrustlet::LoadQsee() {", "void BixTrustlet::Unload() {", "")
s = (
    s[: s.index("BixTrustlet::Result BixTrustlet::TransactQsee(")]
    + """BixTrustlet::Result BixTrustlet::TransactQsee(CommandId, util::Bytes, uint32_t, bool, util::Bytes) {
    throw std::runtime_error("unsupported transport");
}
} // namespace egistec::bix
"""
)
s = cut(s, "/** How the TZ app is called,", "}  // namespace\n", "")
put("BixTrustlet.cpp", s)
put("BufferAllocator/BufferAllocator.h", "#pragma once\nclass BufferAllocator {};\n")
# Packed wire bytes. The live variant obtains enrollment authorization from Denial.
put(
    "hardware/hw_auth_token.h",
    "#pragma once\nstruct hw_auth_token_t { unsigned char opaque[69]; };\n",
)
put(
    "android-base/logging.h",
    """#pragma once
struct NoLog { template<class T> void operator<<(T&&) {} };
#define LOG(x) if (false) NoLog()
#define LOG_IF(x,cond) if (false && (cond)) NoLog()
""",
)
# The service is already resident. Do not read partitions or fake Android properties.
s = part("qsee/KeymasterTrustlet.cpp").replace(
    "#include <android-base/properties.h>", ""
)
s = cut(s, "std::string PartitionPath() {", "}  // namespace\n", "")
s = cut(
    s,
    "KeymasterTrustlet KeymasterTrustlet::Load() {",
    "MasterKey KeymasterTrustlet::GetKey() {",
    "KeymasterTrustlet KeymasterTrustlet::Load() { return KeymasterTrustlet(); }\n\n",
)
# Fail closed on any truncated/unexpected provider reply.
i = s.index("    if (ret->length > kMasterKeySize)")
s = (
    s[:i]
    + """    if (ret->offset < sizeof(Response) || ret->offset > kSharedBufferSize ||
        ret->length != kMasterKeySize || ret->length > kSharedBufferSize-ret->offset)
        throw std::runtime_error("invalid provider response");
"""
    + s[s.index("    const auto *keyPtr", i) :]
)
put("KeymasterTrustlet.cpp", s)
s = part("qsee/Trustlet.cpp")
s = cut(
    s,
    "const Trustlet::Api &Trustlet::GetApi() {",
    "Trustlet::Trustlet(std::string_view appName, uint32_t sharedBufferSize",
    """#include "private-api.inc"
""",
)
put("LinuxTrustlet.cpp", s)
s = part("qsee/MinkApp.cpp")
s = cut(
    s,
    "GetClientEnvFn Resolve() {",
    "/** A little endian u32",
    """int LinuxEnvironment(Object *);
GetClientEnvFn Resolve() { return LinuxEnvironment; }
#include "private-mink.inc"
""",
)
s = s.replace(
    "    for (;;) {",
    '    for (int chunkNo=0;; ++chunkNo) {\n        if(chunkNo>=4) throw std::runtime_error("oversize response");',
)
# Mirror the process-lived Android client environment in a scoped Linux
# owner. Keep it until after the app, controller and loader have gone away.
h = part("qsee/MinkApp.h")
assert h.count("Object mLoader") == 1
put(
    "qsee/MinkApp.h",
    h.replace(
        "Object mLoader", "Object mEnvironment = Object_NULL;\n    Object mLoader"
    ),
)
for a, b in [
    (
        "    Object_ASSIGN_NULL(env);\n    LOGI",
        "    mEnvironment=std::exchange(env,Object_NULL);\n    LOGI",
    ),
    (
        "Object_ASSIGN_NULL(mLoader);",
        "Object_ASSIGN_NULL(mLoader);\n    Object_ASSIGN_NULL(mEnvironment);",
    ),
    (
        ": mLoader(std::exchange",
        ": mEnvironment(std::exchange(other.mEnvironment,Object_NULL)),\n      mLoader(std::exchange",
    ),
    (
        "mLoader     = std::exchange",
        "mEnvironment = std::exchange(other.mEnvironment,Object_NULL);\n        mLoader     = std::exchange",
    ),
]:
    assert s.count(a) == 1
    s = s.replace(a, b)
put("LinuxMink.cpp", s)
# Restore the rail on exceptions in the Sony constructor as well as normal shutdown.
s = part("egistec/bix/BixSensor.cpp")
s = s.replace(
    "    Init();\n}",
    """    try { Init(); }
    catch (...) {
        if (mSpiPowered) { try { PowerDown(); } catch (...) {} }
        mDev.PowerOff();
        throw;
    }
}""",
    1,
)
assert "try { Init(); }" in s
# Reject incomplete fixed fields without padding. See BIX_PROTOCOL.md.
resize = "    d.resize(std::max<size_t>(d.size(), kRegistrationsOutLen), 0);"
assert s.count(resize) == 1
s = s.replace(
    resize,
    "#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)\n    if(!pdx::registrationShape(d))return -EMSGSIZE;\n#else\n"
    + resize
    + "\n#endif",
)
put(
    "BixSensor.cpp",
    '#if defined(PDX_EMPTY_STORE) || defined(PDX_WORKER)\n#include "empty-list.h"\n#endif\n'
    + s,
)
