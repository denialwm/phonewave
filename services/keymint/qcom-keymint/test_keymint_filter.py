#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Host unit tests for qcom-keymint CBOR safety filter (no TEE device needed)."""
import os
from pathlib import Path
import subprocess
import tempfile

source = Path(__file__).resolve().parent
qcbor = Path(os.environ.get("PHONEWAVE_DEPENDENCIES", str(Path.home() / ".cache/phonewave/src"))) / "qcbor"
qcbor_srcs = [qcbor / "src" / f for f in ("UsefulBuf.c", "ieee754.c", "qcbor_encode.c", "qcbor_decode.c", "qcbor_err_to_str.c")]

with tempfile.TemporaryDirectory(prefix="qcom-keymint-filter-test-") as folder:
    binary = Path(folder) / "test"
    subprocess.run([
        os.environ.get("CC", "cc"),
        "-std=gnu11", "-Wall", "-Wextra", "-Werror",
        "-g", "-O1", "-fsanitize=address,undefined", "-fno-omit-frame-pointer",
        "-I" + str(qcbor / "inc"),
        str(source / "test_keymint_filter.c"),
        str(source / "keymint-filter.c"),
        *map(str, qcbor_srcs),
        "-lm",
        "-o", str(binary),
    ], check=True)
    subprocess.run([str(binary)], check=True)
