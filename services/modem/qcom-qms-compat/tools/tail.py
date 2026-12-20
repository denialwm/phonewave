"""Generate a local overlay for an unmounted Denial boot tail."""
from pathlib import Path
import os
import shutil
import sys
import tempfile


def stage(out):
    if not out.is_absolute() or out.exists() or out.is_symlink():
        raise ValueError('Use an absolute path to a new overlay directory')
    if not out.parent.is_dir():
        raise ValueError('Parent directory missing')
    unit = 'qcom-qms-compat.service'
    src = Path(__file__).resolve().parents[1]
    with tempfile.TemporaryDirectory(dir=out.parent) as directory:
        temp = Path(directory)
        root = temp/'qcom-qms-compat'
        root.mkdir()
        shutil.copy2(src/'build/supervisor', root)
        shutil.copytree(src/'build/root', root/'root')
        system = temp/'systemd/system'
        wants = system/'multi-user.target.wants'
        wants.mkdir(parents=True)
        original = (src/'systemd'/unit).read_text()
        normal = '/usr/lib/qcom-qms-compat'
        if original.count(normal) != 2:
            raise ValueError('Unexpected ExecStart layout')
        (system/unit).write_text(original.replace(normal, '/usr/lib/modules/%v/qcom-qms-compat'))
        (wants/unit).symlink_to('../'+unit)
        temp.chmod(0o755)
        temp.rename(out)


if __name__ == '__main__':
    os.umask(0o022)
    stage(Path(sys.argv[1]))
