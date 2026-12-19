import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "boot/tail/libexec"))
import board


class Staging(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.stage = Path(tmp.name)
        self.soc = self.stage / "socinfo"
        self.soc.mkdir()
        self.debug = self.stage / "debug"
        self.debug.mkdir()
        for k, v in {
            "soc_id": "519",
            "revision": "2.0",
            "hw_platform": "QRD",
            "platform_subtype": "QRD",
            "platform_version": "65536",
        }.items():
            (self.soc / k).write_text(v + "\n")
        for k, v in {
            "hardware_platform": "11",
            "platform_version": "65536",
            "hardware_platform_subtype": "0",
        }.items():
            (self.debug / k).write_text(v + "\n")

    def test_repeated_stage_and_different_board(self):
        board.stage_platform(self.stage, self.debug)
        board.stage_platform(self.stage, self.debug)
        self.assertEqual((self.soc / "platform_subtype_id").read_text(), "0\n")
        (self.debug / "hardware_platform_subtype").write_text("1\n")
        with self.assertRaises(ValueError):
            board.stage_platform(self.stage, self.debug)

    def test_missing_and_invalid_subtype(self):
        f = self.debug / "hardware_platform_subtype"
        for value in ("-1", "0.5", "256", "01", "1\n2", ""):
            f.write_text(value)
            with self.assertRaises(ValueError):
                board.stage_platform(self.stage, self.debug)
        self.assertFalse((self.soc / "platform_subtype_id").exists())

    def test_different_platform(self):
        (self.debug / "hardware_platform").write_text("12\n")
        with self.assertRaises(ValueError):
            board.stage_platform(self.stage, self.debug)

    def test_stock_inputs(self):
        config = self.stage / "sensors/config"
        config.mkdir(parents=True)
        reg = config.parent / "sns_reg.conf"
        reg.write_text("test")
        for i in range(82):
            (config / f"{i}.json").write_text("{}")
        key = board.config_key(config, reg)
        with self.assertRaises(ValueError):
            board.validate(self.stage, key)
        (config.parent / "registry").mkdir()
        (config.parent / "registry/item").write_text("x")
        board.validate(self.stage, key)
        (config / "1.json").write_text("changed")
        with self.assertRaises(ValueError):
            board.validate(self.stage, key)


if __name__ == "__main__":
    unittest.main()
