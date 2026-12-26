"""Run the exact policy helper against a temporary, synthetic sysfs tree."""

import sys
from pathlib import Path
from subprocess import run
from tempfile import TemporaryDirectory

s = (
    Path(sys.argv[1])
    if len(sys.argv) > 1
    else (Path(__file__).resolve().parents[1] / "boot/tail/libexec/enable-sleep")
).read_text()
with TemporaryDirectory() as td:
    r = Path(td)

    def put(path, value):
        p = r / path
        p.parent.mkdir(exist_ok=True, parents=True)
        p.write_text(value)

    for prefix in ("/proc/", "/sys/", "/etc/", "/run/", "/usr/lib/"):
        s = s.replace(prefix, td + prefix)
    put("script", s)
    put("proc/device-tree/model", "Sony Xperia 1 V\0")
    put("sys/power/state", "freeze mem")
    put("sys/power/mem_sleep", "s2idle [deep]")
    put("sys/class/rtc/rtc0/device/power/wakeup", "enabled")
    put(
        "sys/bus/platform/devices/c400000.spmi:pmic@0:pon@1300:pwrkey/power/wakeup",
        "enabled",
    )
    put("sys/class/drm/card2-DSI-1/enabled", "enabled")
    put("run/pdx234-display/panel/enabled", "enabled")
    put(
        "usr/lib/systemd/sleep.conf.d/70-phone-no-sleep.conf",
        "[Sleep]\nAllowSuspend=no\n",
    )
    cfg = r / "run/systemd/sleep.conf.d/90-pdx234.conf"

    def start():
        return run(["bash", r / "script", "start"], check=False).returncode

    assert start() != 0 and not cfg.exists()
    put("sys/class/rtc/rtc0/wakealarm", "")
    assert start() == 0 and "SuspendState=freeze" in cfg.read_text()
    run(["bash", r / "script", "stop"], check=True)
    assert not cfg.exists()
    (r / "usr/lib/systemd/sleep.conf.d/70-phone-no-sleep.conf").unlink()
    assert start() != 0 and not cfg.exists()
    put(
        "usr/lib/systemd/sleep.conf.d/70-phone-sleep.conf", "[Sleep]\nAllowSuspend=no\n"
    )
    put("run/systemd/sleep.conf.d/70-phone-sleep.conf", "[Sleep]\nAllowSuspend=no\n")
    assert start() == 0 and not cfg.exists()
    (r / "run/systemd/sleep.conf.d/70-phone-sleep.conf").unlink()
    assert start() == 0 and "MemorySleepMode=s2idle" in cfg.read_text()
    run(["bash", r / "script", "stop"], check=True)
    put("etc/systemd/sleep.conf.d/owner.conf", "[Sleep]\nAllowSuspend=no\n")
    assert start() == 0 and not cfg.exists()
    print("PM policy: missing wakealarm, start, rollback and local opt-out passed")
