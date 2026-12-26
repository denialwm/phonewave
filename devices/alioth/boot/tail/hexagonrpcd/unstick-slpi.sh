#!/bin/sh
# On SM8250 cold boot, hexagonrpcd's initial FastRPC attach can stall on
# socinfo/hw_platform before SLPI finishes initializing its listener. If
# hexagonrpcd is still stuck there after 8 s, restart it once cleanly.
set -eu

sleep 8
pid=$(pidof hexagonrpcd 2>/dev/null || true)
if [ -n "$pid" ] && ls -l "/proc/$pid/fd" 2>/dev/null | grep -q 'socinfo/hw_platform'; then
	echo "unstick-slpi: hexagonrpcd ($pid) stalled on socinfo/hw_platform; restarting once"
	systemctl restart hexagonrpcd@sdsp.service
fi
