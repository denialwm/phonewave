# SPDX-License-Identifier: MIT
"""PDX234. Only fetch the two audio triplets, never persist or print them."""

import os
import signal
import stat
import struct
import subprocess as sp
import threading
import time
from contextlib import contextmanager
from pathlib import Path

MAGIC = 0x3BF8E9C1
BLOCK = 131072
UNIT = (4703, 4704, 4705, 4709, 4710, 4711)
FIELDS = ("CAL_R", "CAL_STATUS", "CAL_CHECKSUM")
PA = "AMP Enable Switch"
PRE = "DSP1 Preload Switch"
SPK = "Xperia SPK Audio Mixer MultiMedia1"
HP = "RX_CODEC_DMA_RX_0 Audio Mixer MultiMedia1"


def need(cond, msg):
    if not cond:
        raise RuntimeError(msg)


def scan(read):
    found = {i: set() for i in UNIT}
    headers = {}
    for base in range(0, 8388608, BLOCK):
        hdr = read(12, base)
        if int.from_bytes(hdr[:4], "little") != MAGIC:
            continue
        headers[base] = hdr
    stride = BLOCK if any(b % (4 * BLOCK) for b in headers) else 4 * BLOCK
    print("Block size", stride, "headers", len(headers))
    for base, hdr in headers.items():
        end = base + min(stride, (1 + hdr[11]) * 2048)
        pos = base + 12
        while pos + 16 <= end:
            uid, size, tag = struct.unpack("<III", read(12, pos))
            if tag != MAGIC:
                break
            if pos + 16 + size > end:
                need(uid not in UNIT, "invalid audio record boundary")
                break
            if uid in found:
                need(size == 4, f"audio field length {size}")
                data = read(4, pos + 16)
                need(len(data) == 4, "short read")
                found[uid].add(data)
            pos += 16 + ((size + 3) & ~3)
    need(all(len(v) == 1 for v in found.values()), "missing or conflicting calibration")
    return [next(iter(found[i])) for i in UNIT]


def validate(data):
    vals = [int.from_bytes(d, "little") for d in data]
    for i, side in [(0, "L"), (3, "R")]:
        r, status, checksum = vals[i : i + 3]
        print(
            side,
            "resistance present",
            0 < r < 0xFFFFFF,
            "success",
            status == 1,
            "sum ok",
            checksum == r + status,
        )
        need(
            0 < r < 0xFFFFFF and status == 1 and checksum == r + status,
            "invalid calibration",
        )
    return {"L": vals[:3], "R": vals[3:]}


def audio_partition(root=Path("/sys/class/block")):
    # SCSI disk letters can change between UFS probe runs. Never follow
    # a removable disk, a duplicate label or a different partition size.
    found = []
    for part in root.glob("sd[a-z]1"):
        if "1d84000.ufshc" not in part.resolve().parts:
            continue
        if "PARTNAME=TA" in (part / "uevent").read_text().splitlines():
            found.append(part)
    need(len(found) == 1, "expected one internal UFS TA")
    part = found[0]
    need((part / "size").read_text().strip() == "16384", "TA size")
    return part


def factory():
    info = audio_partition()
    major, minor = map(int, (info / "dev").read_text().split(":"))
    fd = os.open("/dev/" + info.name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        st = os.fstat(fd)
        need(
            stat.S_ISBLK(st.st_mode)
            and st.st_rdev == os.makedev(major, minor)
            and os.lseek(fd, 0, os.SEEK_END) == 8388608,
            "TA device identity",
        )
        print("UFS audio partition verified", info.name)
        return validate(scan(lambda n, pos: os.pread(fd, n, pos)))
    finally:
        os.close(fd)


def ctl(name, val=None):
    spec = ("iface=CARD," if name == "Headphone Jack" else "") + "name='" + name + "'"
    args = ["amixer", "-c", "0"]
    args += ["cget", spec] if val is None else ["-q", "cset", spec, str(val)]
    out = sp.run(args, check=False, capture_output=True, text=True, timeout=2)
    need(out.returncode == 0, "control unavailable " + name)
    if val is None:
        need(": values=" in out.stdout, "control asleep or unavailable " + name)
        return out.stdout.split(": values=")[-1].splitlines()[0].strip()


def dsp(side, key, value=None):
    name = (
        side + " DSP1 Protection " + ("4fa00 " if key == "HALO_STATE" else "cd ") + key
    )
    if value is not None:
        ctl(name, ",".join(f"0x{b:02x}" for b in value.to_bytes(4, "big")))
    data = bytes(int(b, 0) for b in ctl(name).split(","))
    need(len(data) == 4, "DSP field length")
    return int.from_bytes(data, "big")


def initial():
    need(Path("/proc/asound/card0/id").read_text().strip() == "XperiaPDX234", "card")
    need(
        Path("/proc/asound/card0/pcm0p/sub0/status").read_text().strip() == "closed",
        "busy",
    )
    need(
        ctl("Headphone Jack") == "off" and ctl(SPK) == "off,off", "jack or active route"
    )
    for side in "LR":
        need(all(ctl(side + " " + name) == "off" for name in (PA, PRE)), "active amps")


def wait_halo(side):
    # DSP preload may still be populating volatile controls on cold boot.
    limit = time.monotonic() + 2.5
    while True:
        need(ctl(side + " " + PA) == "off", "amplifier active during preload")
        try:
            if dsp(side, "HALO_STATE") == 9:
                return
        except RuntimeError as e:
            if not str(e).startswith(
                ("control asleep or unavailable", "control unavailable")
            ):
                raise
        need(time.monotonic() < limit, "DSP readiness timeout " + side)
        time.sleep(0.1)


def load(cal):
    for side in "LR":
        ctl(side + " " + PRE, "on")
        time.sleep(0.35)
        wait_halo(side)
        need(
            ctl(side + " " + PA) == "off"
            and dsp(side, "HALO_STATE") == 9
            and dsp(side, "CSPL_ENABLE") == 1
            and dsp(side, "CSPL_ERRORNO") == 0,
            "DSP preload",
        )
        for key, val in zip(FIELDS, cal[side]):
            need(dsp(side, key, val) == val, "readback " + key)
        print(side, "calibration readback OK")


def report(cal):
    for side in "LR":
        print(
            side,
            "state",
            dsp(side, "CSPL_STATE"),
            "err",
            dsp(side, "CSPL_ERRORNO"),
            "set",
            dsp(side, "CAL_SET_STATUS"),
            "selected",
            dsp(side, "CAL_R_SELECTED") == cal[side][0],
        )


def setmix(name, value):
    ctl(name, value)
    check = ctl(name).split(",")
    need(
        check[0] == str(value) and all(b == "off" for b in check[1:]),
        "readback " + name,
    )


def check_active(cal):
    for side in "LR":
        need(
            ctl(side + " DACPCM Source") == "3"
            and ctl(side + " " + PA) == "on"
            and dsp(side, "CSPL_ENABLE") == 1
            and dsp(side, "CSPL_ERRORNO") == 0
            and dsp(side, "CAL_SET_STATUS") == 2
            and dsp(side, "CAL_R_SELECTED") == cal[side][0]
            and dsp(side, "HALO_STATE") == 9
            and ctl("Headphone Jack") == "off",
            "speaker protection " + side,
        )


@contextmanager
def awake():
    # Cover preload and the two calibration passes, not general playback.
    previous = {}
    try:
        for bus in ("11-0030", "11-0031"):
            power = Path("/sys/bus/i2c/devices") / bus / "power"
            ctrl = power / "control"
            old = ctrl.read_text().strip()
            need(old in ("auto", "on"), "runtime PM state")
            previous[ctrl] = old
            if old == "auto":
                ctrl.write_text("on")
            need(
                (power / "runtime_status").read_text().strip() == "active",
                "runtime PM resume",
            )
        yield
    finally:
        for ctrl, old in previous.items():
            if old == "auto":
                ctrl.write_text(old)


def feed(player, stop):
    try:
        while not stop.is_set():
            player.stdin.write(bytes(3840))
    except BrokenPipeError:
        pass


def protected(cal):
    oldhp = ctl(HP)
    need(oldhp in ("on,off", "off,off"), "headphone route")
    player = None
    stop = threading.Event()
    try:
        setmix(HP, "off")
        for idx, side in enumerate("LR", 1):
            setmix(side + " Digital PCM Volume", 0)
            for i, src in enumerate((idx, idx, 3, 4, 7), 1):
                setmix(f"{side} DSP_RX{i} Source", src)
            setmix(side + " DACPCM Source", 3)
        setmix(SPK, "on")
        player = sp.Popen(
            [
                "aplay",
                "-D",
                "hw:0,0",
                "-t",
                "raw",
                "-f",
                "S16_LE",
                "-r48000",
                "-c2",
                "--buffer-time=150000",
                "--period-time=30000",
            ],
            stdin=sp.PIPE,
        )
        worker = threading.Thread(target=feed, args=(player, stop), daemon=True)
        worker.start()
        time.sleep(0.4)
        need(
            player.poll() is None
            and "RUNNING" in Path("/proc/asound/card0/pcm0p/sub0/status").read_text(),
            "aplay",
        )
        for side in "LR":
            need(
                ctl(side + " Digital PCM Volume") == "0"
                and dsp(side, "CSPL_ENABLE") == 1
                and dsp(side, "CSPL_ERRORNO") == 0
                and ctl("Headphone Jack") == "off",
                "muted path",
            )
            setmix(side + " " + PA, "on")
        time.sleep(0.5)
        report(cal)
        need(player.poll() is None, "stream lost")
        check_active(cal)
        print("MUTED_PLAYBACK_COMPLETE", flush=True)
    finally:
        stop.set()
        for name, value in [("Digital PCM Volume", 0), (PA, "off")]:
            for side in "RL":
                try:
                    ctl(side + " " + name, value)
                except (OSError, RuntimeError, sp.SubprocessError):
                    print("Cleanup error", side, name)
        if player is not None:
            worker.join(3)
            try:
                if worker.is_alive():
                    player.terminate()
                player.stdin.close()
            except BrokenPipeError:
                pass
            try:
                player.wait(timeout=2)
            except sp.TimeoutExpired:
                player.kill()
                player.wait()
        setmix(SPK, "off")
        if oldhp.startswith("on"):
            setmix(HP, "on")
        print("Amps off", all(ctl(side + " " + PA) == "off" for side in "LR"))


def initialize():
    cal = factory()
    for _ in range(80):
        if Path("/proc/asound/card0/pcm0p/sub0/status").exists():
            break
        time.sleep(0.125)
    initial()
    retain = False
    try:
        load(cal)
        # cs_dsp restores the updated coefficient cache on power-up.
        # Both PAs remain disconnected throughout this reload.
        for side in "RL":
            setmix(side + " " + PRE, "off")
        time.sleep(0.15)
        initial()
        load(cal)
        report(cal)
        protected(cal)
        for side in "LR":
            need(
                ctl(side + " " + PA) == "off"
                and ctl(side + " Digital PCM Volume") == "0"
                and ctl(side + " " + PRE) == "on"
                and dsp(side, "CSPL_ERRORNO") == 0
                and dsp(side, "CAL_R") == cal[side][0],
                "profile lost",
            )
        with open("/run/pdx234-speaker-ready", "x") as flag:
            os.fchmod(flag.fileno(), 0o644)
        retain = True
    finally:
        if not retain:
            for s in "RL":
                ctl(s + " " + PRE, "off")


def boot_checked():
    try:
        initialize()
    except RuntimeError as exc:
        if str(exc) not in ("DSP readiness timeout L", "DSP readiness timeout R"):
            raise
        # initialize() dropped preload in its finally block. Retry only from an
        # idle pair, checking calibration and protection again.
        initial()
        time.sleep(0.5)
        print("Retrying inactive DSP preload once")
        initialize()


def interrupt(*args):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    raise RuntimeError("calibration interrupted")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupt)
    signal.signal(signal.SIGHUP, interrupt)
    Path("/run/pdx234-speaker-ready").unlink(missing_ok=True)
    with awake():
        boot_checked()
