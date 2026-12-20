# SPDX-License-Identifier: MIT
"""Offline board checks. No firmware, network or physical SIM needed."""
from pathlib import Path
import runpy
import subprocess
import tempfile
import tomllib
import unittest
import xml.etree.ElementTree as ET

board = Path(__file__).resolve().parents[1]
modem = board / "modem"
profile = runpy.run_path(str(modem / "internet.py"))["profile"]


def stock():
    db = ET.Element("apns")
    for mnc in ("51", "54"):
        ET.SubElement(db, "apn", mcc="440", mnc=mnc, mvno_type="gid",
                      mvno_match_data="20", apn="uqmobile.jp", authtype="2",
                      type="default,supl", protocol="IPV4V6", user="test",
                      password='syn"thetic')
    return db


class Modem(unittest.TestCase):
    def test_group(self):
        cfg = tomllib.loads(profile(stock()))
        self.assertEqual(cfg["mnc"], [51, 54])
        self.assertEqual(cfg["group"], 0x20)
        self.assertEqual(cfg["password"], 'syn"thetic')

    def test_no_ambiguous_or_wrong_profile(self):
        for key, value in (("mvno_match_data", "21"), ("mcc", "999"),
                           ("type", "ims"), ("authtype", "0"),
                           ("password", "different")):
            db = stock()
            db[0].set(key, value)
            with self.assertRaises(ValueError):
                profile(db)

    def test_default_off_and_missing_binder(self):
        self.assertNotIn("modem=", (board / "boot/tail/phone.conf").read_text())
        with tempfile.TemporaryDirectory() as temp:
            cfg = Path(temp) / "config"
            cfg.write_text("CONFIG_ANDROID_BINDER_IPC=y\n")
            run = subprocess.run([modem / "build", temp, temp, cfg, temp],
                                 capture_output=True, text=True)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn("CONFIG_ANDROID_BINDERFS", run.stderr)
            self.assertFalse((Path(temp) / "dmail").exists())

    def test_device(self):
        data = tomllib.loads((modem / "tail/dmail/device.toml").read_text())
        self.assertEqual(set(data), {"data"})
        self.assertEqual(data["data"]["mtu_max"], 1492)
        self.assertEqual(data["data"]["ipa_netdev"], "rmnet_ipa0")
        self.assertEqual(len((modem / "tail/dmail/firmware.sha256").read_text().splitlines()), 43)


if __name__ == "__main__":
    unittest.main()
