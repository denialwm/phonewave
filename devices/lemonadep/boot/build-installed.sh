#!/usr/bin/env bash
# Compatibility entry point for the tested Denial Mobile 2026.12.20 root.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
exec "$here/build-boot.sh" --installed "$@"
