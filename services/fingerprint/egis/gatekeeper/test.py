"""Run the pinned upstream Gatekeeper codec on a host-only QTEE simulation."""

from pathlib import Path
import hashlib
import subprocess
import tempfile

if not __debug__:
    raise SystemExit("Assertions required")
here = Path(__file__).resolve().parent
import os

g = here.parents[1] / "gatekeeper"
inc = Path(os.environ["PHONEWAVE_DEPENDENCIES"]) / "quic-teec/libqcomtee/include"


def pinned(file, digest):
    raw = (g / file).read_bytes()
    assert hashlib.sha256(raw).hexdigest() == digest
    return raw.decode()


codec = pinned(
    "gatekeeper-qseecom.c",
    "9c351bc8db23ec2ad6aa8d9eb2d75355e15be242a575029d504538c966c5cac4",
)
test = pinned(
    "test_gatekeeper_qseecom.c",
    "8511fcba334b3d5a2338fa83bfc212fd870a863de92a388f34cfce86bb9d6ed6",
)
codec = codec.replace("#include <linux/qcom_qseecom.h>", '#include "qcomtee_object.h"')
codec = codec.replace("int fd;\n\tuint32_t app_id;", "struct qcomtee_object *app;")
codec = (
    codec[: codec.index("static int qseecom_exchange(")]
    + '#include "transport.inc"\n\n'
    + codec[codec.index("static bool credential_valid(") :]
)
test = (
    test[: test.index("static int fake_exchange(")]
    + '#include "mock.inc"\n\n'
    + test[test.index("static void make_handle") :]
)
test = test.replace(
    ".fd = -1, .app_id = 1, .exchange = fake_exchange };",
    ".app = &mock_app, .exchange = sony_exchange };\n\ttransport_errors(&b);",
)
assert "transport_errors(&b)" in test and "gatekeeper_backend_open(" not in codec
with tempfile.TemporaryDirectory() as name:
    tmp = Path(name)
    (tmp / "gatekeeper-qseecom.c").write_text(codec)
    (tmp / "check.c").write_text(test)
    args = [
        "-std=gnu11",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-O1",
        "-I",
        str(inc),
        "-I",
        str(g),
        "-I",
        str(here),
        str(tmp / "check.c"),
    ]
    subprocess.run(
        [
            "cc",
            *args,
            "-fsanitize=undefined,address",
            "-fno-sanitize-recover=all",
            "-o",
            str(tmp / "check"),
        ],
        check=True,
    )
    subprocess.run([str(tmp / "check")], check=True)
    subprocess.run(
        ["aarch64-linux-gnu-gcc", *args, "-c", "-o", str(tmp / "check.o")], check=True
    )
    print(
        "PASS host QTEE simulation, 5 transport error paths, ARM64 compile. No hardware access."
    )
