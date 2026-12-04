#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Synthetic Gatekeeper wire tests; no device or real credential is used."""
import os
from pathlib import Path
import subprocess
import tempfile

source = Path(__file__).resolve().parent
with tempfile.TemporaryDirectory(prefix="goodix-gatekeeper-test-") as directory:
    binary = Path(directory) / "test-gatekeeper"
    subprocess.run([
        os.environ.get("CC", "cc"), "-std=gnu11", "-Wall", "-Wextra", "-Werror",
        "-O1", "-g", "-fsanitize=address,undefined", "-fno-omit-frame-pointer",
        str(source / "test_gatekeeper.c"), str(source / "gatekeeper.c"),
        "-o", str(binary),
    ], check=True)
    subprocess.run([str(binary)], check=True)


# The worker that serves this Gatekeeper, and the Trusty one, share their core.
subprocess.run([os.environ.get("PYTHON", "python3"), str(source.parent / "gatekeeper/test_gatekeeper.py")], check=True)
