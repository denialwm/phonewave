#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-2.1-or-later
"""Host ASan/UBSan tests for KeyMint disk-key message codec and config parser."""
import os
from pathlib import Path
import subprocess
import tempfile

source = Path(__file__).resolve().parent
cc = [
    os.environ.get("CC", "cc"),
    "-std=gnu11",
    "-D_GNU_SOURCE",
    "-Wall",
    "-Wextra",
    "-Werror",
    "-O1",
    "-g",
    "-fsanitize=address,undefined",
    "-fno-omit-frame-pointer",
    f"-I{source}",
]
with tempfile.TemporaryDirectory(prefix="keymint-test-") as directory:
    binary = Path(directory) / "test_km_messages"
    subprocess.run(
        [*cc, str(source / "test_km_messages.c"),
         str(source / "km-messages.c"),
         str(source / "keymint-config.c"),
         "-o", str(binary)],
        check=True,
    )
    env = os.environ.copy()
    env.setdefault("ASAN_OPTIONS", "detect_leaks=0")
    subprocess.run([str(binary)], check=True, env=env)
