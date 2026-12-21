#!/usr/bin/env bash
# Install the public device files with their Git modes, regardless of the
# umask used to check them out. Never change modes on the merged tree: it
# also carries the private registry and per-phone clock offset.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
case "${1:-}" in
    tail|installed) ;;
    *) echo "Unknown device overlay" >&2; exit 2 ;;
esac
target=${2:?missing staging directory}
[[ -d $target && ! -L $target ]]
tar -C "$here/$1" --mode='u=rwX,go=rX' -cf - . | tar -C "$target" -xpf -
