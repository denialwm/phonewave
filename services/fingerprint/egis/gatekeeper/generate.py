"""Prepare the Phonewave Keymaster 4.1 backend for an Xperia QTEE worker."""

from pathlib import Path
import hashlib, sys

src, out = map(Path, sys.argv[1:])


def read(name, digest):
    data = (src / name).read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(name)
    return data.decode()


read(
    "gatekeeper-worker.c",
    "ca571b6ddb3e0a9cd765f523a9a07a286a7383195de5c8ad3644129f31cac861",
)
read(
    "gatekeeper-backend.h",
    "cd94af4453f1056f26e91d28ead372eec8fe680d9d84bf4274a9514ec66f3445",
)
s = read(
    "gatekeeper-qseecom.c",
    "9c351bc8db23ec2ad6aa8d9eb2d75355e15be242a575029d504538c966c5cac4",
)
s = s.replace("#include <linux/qcom_qseecom.h>", '#include "qcomtee_object.h"')
s = s.replace(
    "int fd;\n\tuint32_t app_id;", "struct qcomtee_object *root,*env,*loader,*app;"
)
s = (
    s[: s.index("static int qseecom_exchange(")]
    + '#include "transport.inc"\n#include "backend.inc"\n\n'
    + s[s.index("static bool credential_valid(") :]
)
out.write_text(s)
