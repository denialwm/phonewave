"""Resolve local Sony ELFs for a standalone loader check. No phone writes."""
import io, zipfile, hashlib, re, subprocess, tempfile
from pathlib import Path
def fs(img,cmd):
    return subprocess.check_output(['debugfs','-R',cmd,img],stderr=subprocess.DEVNULL)
def build(out, IMAGE):
    if out.exists(): raise FileExistsError(out)
    runtime=out.parent/'runtime.img'
    apex=fs(IMAGE.with_name('system_a.img'),'cat /system/apex/com.android.runtime.apex')
    with zipfile.ZipFile(io.BytesIO(apex)) as z:
        runtime.write_bytes(z.read('apex_payload.img'))
    vndk=out.parent/'vndk.img'
    payload=fs(IMAGE.with_name('system_ext_a.img'),'cat /apex/com.android.vndk.v33.apex')
    with zipfile.ZipFile(io.BytesIO(payload)) as z:
        expected=z.read('apex_payload.img')
    if not vndk.exists():
        with vndk.open('xb') as w:w.write(expected)
    if vndk.read_bytes()!=expected:raise ValueError('VNDK mismatch')
    table={}
    for img,path in [(vndk,'/lib64'),(IMAGE.with_name('system_a.img'),'/system/lib64'),
                     (IMAGE.with_name('system_ext_a.img'),'/lib64'),
                     (IMAGE,'/lib64'),(runtime,'/lib64/bionic')]:
        for entry in fs(img,'ls -p '+path).decode().splitlines():
            f=entry.split('/')
            if len(f)>6 and f[2].startswith('10') and re.fullmatch(r'[\w.+@-]+\.so',f[5]):
                table[f[5]]=(img,path+'/'+f[5])
    table['qms']=(IMAGE,'/bin/qms')
    table['linker64']=(runtime,'/bin/linker64')
    queue=['qms','linker64','libdl.so']
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        tmp=Path(tmp)
        sources={}
        while queue:
            f=queue.pop()
            if f in sources:continue
            if f not in table:raise ValueError('missing '+f)
            img,path=table[f]
            data=fs(img,'cat '+path)
            if data[:6]!=b'\x7fELF\x02\x01' or data[18:20]!=b'\xb7\0':raise ValueError(f)
            (tmp/f).write_bytes(data)
            (tmp/f).chmod(0o700 if f in ('qms','linker64') else 0o600)
            deps=subprocess.check_output(['readelf','-dW',tmp/f],text=True)
            queue+=re.findall(r'NEEDED.*?\[(.*?)\]',deps)
            sources[f]=hashlib.sha256(data).hexdigest()
        (tmp/'SHA256SUMS').write_text(''.join(f'{v}  {n}\n' for n,v in sorted(sources.items())))
        print(len(sources),'AArch64 binaries and dependencies')
        tmp.rename(out)
