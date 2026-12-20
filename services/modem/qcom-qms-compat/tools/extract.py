"""Build the private root from three local, trusted, raw Sony ext4 images."""
from pathlib import Path
import hashlib, os, sys, tempfile
import bundle, dual

def verify(folder, manifest):
    for line in Path(__file__).with_name(manifest).read_text().splitlines():
        digest, name = line.split()
        if hashlib.sha256((folder/name).read_bytes()).hexdigest() != digest:
            raise ValueError('Unexpected Sony build or file ' + name)

def extract(images, out):
    vendor = images/'vendor_a.img'
    out.parent.mkdir(parents=True, exist_ok=True)
    if out.exists():
        raise FileExistsError(out)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        work = Path(tmp)
        bundle.build(work/'runtime', vendor)
        dual.build(work)
        verify(work/'dual', 'sony.sha256')
        if (work/'dual/SHA256SUMS').read_bytes() != Path(__file__).with_name('sony.sha256').read_bytes():
            raise ValueError('Unexpected dependency list')
        root = work/'root'
        for d in ('dev','proc','data','run','vendor/etc/seccomp_policy'):
            (root/d).mkdir(parents=True)
        policy = root/'vendor/etc/seccomp_policy/qms.policy'
        policy.write_bytes(bundle.fs(vendor,'cat /etc/seccomp_policy/qms.policy'))
        verify(policy.parent, 'policy.sha256')
        (work/'dual').rename(root/'qms')
        for p in (root/'qms').iterdir():
            p.chmod(0o755 if p.name in ('linker64','qms') else 0o644)
        (root/'qms').chmod(0o755)
        root.rename(out)

if __name__ == '__main__':
    os.umask(0o022)
    extract(*map(Path, sys.argv[1:]))
