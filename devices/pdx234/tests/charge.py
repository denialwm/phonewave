"""Run the restore hook only against temporary files."""

from pathlib import Path
from subprocess import run
from tempfile import TemporaryDirectory

hook = Path(__file__).resolve().parents[1] / "boot/tail/libexec/restore-charge-limit"
with TemporaryDirectory() as tmp:
    root = Path(tmp)
    script = hook.read_text()
    for name in ("proc", "var", "usr", "sys"):
        script = script.replace("/" + name + "/", tmp + "/" + name + "/")
    (root / "hook").write_text(script)

    def put(path, text):
        p = root / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
        return p

    dt = put("proc/device-tree/compatible", "sony,pdx234\0qcom,sm8550\0")
    flag = put("var/lib/upower/charging-threshold-status", "0")
    put("usr/lib/udev/hwdb.d/61-phonewave-battery.hwdb", " CHARGE_LIMIT=75,80\n")
    base = "sys/class/power_supply/qcom-battmgr-bat/charge_control_"
    start = put(base + "start_threshold", "95")
    end = put(base + "end_threshold", "100")

    def expect(a, b):
        run(["bash", root / "hook"], check=True)
        assert (int(start.read_text()), int(end.read_text())) == (a, b)

    expect(95, 100)
    flag.write_text("1")
    expect(75, 80)
    expect(75, 80)
    start.write_text("60")
    end.write_text("70")
    expect(60, 70)
    # Firmware readback can differ from the last successful sysfs write.
    for first, last, valid in ((0, 80, True), (60, 80, False), (0, 100, False)):
        start.write_text("95")
        end.write_text("100")
        simulated = script.replace('actual=$(cat "$start")', f"actual={first}").replace(
            'limit=$(cat "$end")', f"limit={last}"
        )
        (root / "hook").write_text(simulated)
        result = run(["bash", root / "hook"])
        assert (result.returncode == 0) == valid
        assert int(start.read_text()) == 75 and int(end.read_text()) == 80
    (root / "hook").write_text(script)
    dt.write_text("another,board\0")
    start.write_text("95")
    end.write_text("100")
    expect(95, 100)
