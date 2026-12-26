"""Validate the Sony runtime registry, complete the volatile SoC metadata."""

import hashlib
import re
from pathlib import Path

CONFIG = "f21274ad5bda26a7de5d8f672d94820cb42aa99afde34e99811d6490423cbf85"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def digest(path):
    require(
        not path.is_symlink() and path.is_file() and path.stat().st_size <= 8388608,
        "unexpected file",
    )
    return hashlib.sha256(path.read_bytes()).hexdigest()


def config_key(config, reg):
    require(config.is_dir() and not config.is_symlink(), "no config")
    files = sorted(config.iterdir())
    require(
        len(files) == 82 and all(f.suffix == ".json" for f in files), "config count"
    )
    h = hashlib.sha256(digest(reg).encode())
    for f in files:
        h.update(f.name.encode("ascii") + b"\0" + digest(f).encode())
    return h.hexdigest()


def validate(root, expected):
    sensors = root / "sensors"
    require(not root.is_symlink() and not sensors.is_symlink(), "stage path")
    require(
        config_key(sensors / "config", sensors / "sns_reg.conf") == expected,
        "Sony config mismatch",
    )
    registry = sensors / "registry"
    require(
        registry.is_dir()
        and not registry.is_symlink()
        and any(
            p.is_file() and not p.is_symlink() and p.stat().st_size > 0
            for p in registry.iterdir()
        ),
        "registry unavailable",
    )


def stage_platform(root, debug=Path("/sys/kernel/debug/qcom_socinfo")):
    """Complete the *volatile* stock-sensors staging tree on the sampled QRD.

    The sub-type number isn't in the Android snapshot. Take the decimal
    value directly from SMEM via the kernel, never guess it from a name.
    """
    dest = root / "socinfo"
    require(dest.is_dir() and not dest.is_symlink(), "socinfo stage unavailable")
    for field, expected in [
        ("soc_id", "519"),
        ("revision", "2.0"),
        ("hw_platform", "QRD"),
        ("platform_subtype", "QRD"),
        ("platform_version", "65536"),
    ]:
        path = dest / field
        require(
            path.is_file()
            and not path.is_symlink()
            and path.read_text().strip() == expected,
            "socinfo stage mismatch",
        )
    require(
        (debug / "hardware_platform").read_text().strip() == "11"
        and (debug / "platform_version").read_text().strip() == "65536",
        "live platform mismatch",
    )
    subtype = (debug / "hardware_platform_subtype").read_text().strip()
    require(
        re.fullmatch(r"0|[1-9][0-9]{0,2}", subtype) and int(subtype) <= 255,
        "invalid platform subtype",
    )
    if (dest / "platform_subtype_id").exists():
        path = dest / "platform_subtype_id"
        require(
            not path.is_symlink() and path.read_text().strip() == subtype,
            "mismatched subtype",
        )
        return
    with (dest / "platform_subtype_id").open("x", encoding="ascii") as f:
        f.write(subtype + "\n")


if __name__ == "__main__":
    root = Path("/run/hexagonrpcd")
    validate(root, CONFIG)
    stage_platform(root)
