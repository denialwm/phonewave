#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The Gatekeeper worker's core and its Trusty backend, on this machine; no
device or real credential is used. goodix/test_gatekeeper.py runs this too."""
import os
from pathlib import Path
import subprocess
import tempfile

source = Path(__file__).resolve().parent
cc = [os.environ.get("CC", "cc"), "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-O1", "-g",
      "-fsanitize=address,undefined", "-fno-omit-frame-pointer"]
with tempfile.TemporaryDirectory(prefix="gatekeeper-test-") as directory:
    for test in ("test_gatekeeper_worker", "test_gatekeeper_trusty"):
        binary = Path(directory) / test
        subprocess.run([*cc, str(source / f"{test}.c"), "-o", str(binary)], check=True)
        subprocess.run([str(binary)], check=True)
