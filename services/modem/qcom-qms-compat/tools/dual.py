"""Separate the two Android Binder ABIs in a flat local load directory.
Only system libbinder and libbinder_ndk ELF link metadata are renamed.
"""
import hashlib,struct,tempfile,subprocess
from pathlib import Path
from bundle import fs
from elfcheck import check_imports

def elf_hash(s):
    h=0
    for c in s:
        h=(h<<4)+c
        h=(h ^ ((h & 0xf0000000)>>24))&0xfffffff
    return h
def rename(data):
    data=bytearray(data)
    if len(data)<64 or data[:6]!=b'\x7fELF\x02\x01':raise ValueError('expected ELF64 LE')
    base=off=struct.unpack_from('<Q',data,40)[0]
    stride,count=struct.unpack_from('<HH',data,58)
    if stride!=64 or off+count*stride>len(data):raise ValueError('section table')
    sections={}
    links=set()
    for i in range(count):
        typ=struct.unpack_from('<I',data,off+4)[0]
        if typ in (0x6ffffffd,0x6ffffffe,11):
            links.add(struct.unpack_from('<I',data,off+40)[0])
            sections[typ]=struct.unpack_from('<QQ',data,off+24)
        off+=stride
    if len(links)!=1 or 11 not in sections:raise ValueError('inconsistent dynstr links')
    idx=links.pop()
    off=base+idx*stride
    if idx>=count or struct.unpack_from('<I',data,off+4)[0]!=3:raise ValueError('expected STRTAB')
    strings,size=struct.unpack_from('<QQ',data,off+24)
    if strings+size>len(data):raise ValueError('truncated dynstr')
    def metadata(at,field):
        pos=strings+struct.unpack_from('<I',data,field)[0]
        tag=bytes(data[pos:data.index(0,pos)])
        if tag in replacements:
            if struct.unpack_from('<I',data,at)[0]!=elf_hash(tag):
                raise ValueError('unexpected version metadata')
            struct.pack_into('<I',data,at,elf_hash(replacements[tag]))
            seen.add(tag)
    replacements={b'LIBBINDER':b'SYSBINDER',b'libbinder.so':b'libbindnd.so'}
    seen=set()
    at,length=sections[0x6ffffffd]
    stop=at+length
    while at<stop:
        aux,nxt=struct.unpack_from('<II',data,at+12)
        metadata(at+8,at+aux)
        if not nxt:break
        at+=nxt
    at,length=sections[0x6ffffffe]
    stop=at+length
    while at<stop:
        aux,nxt=struct.unpack_from('<II',data,at+8)
        a=at+aux
        while True:
            metadata(a,a+8)
            step=struct.unpack_from('<I',data,a+12)[0]
            if not step:break
            a+=step
        if not nxt:break
        at+=nxt
    if b'LIBBINDER' not in seen:raise ValueError('no Binder version')
    for old,new in replacements.items():
        if len(old)!=len(new) or data.count(old+b'\0',strings,strings+size)!=1:
            raise ValueError('unexpected string table')
        pos=data.index(old+b'\0',strings,strings+size)
        data[pos:pos+len(old)]=new
    return data

def build(work):
    orig=work/'runtime'
    vendor=fs(work/'vndk.img','cat /lib64/libbinder.so')
    if hashlib.sha256(vendor).hexdigest()!='026d4153494dfa697b7155cfaaed46c5887e3cf6f9521d7f042b0cf165d4d954':
        raise ValueError('different vendor Binder')
    dst=work/'dual'
    if dst.exists():raise FileExistsError(dst)
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        tmp=Path(tmp)
        for p in orig.iterdir():
            if p.name=='SHA256SUMS':continue
            name='libbindnd.so' if p.name=='libbinder.so' else p.name
            blob=p.read_bytes()
            if name in ('libbindnd.so','libbinder_ndk.so'):blob=rename(blob)
            (tmp/name).write_bytes(blob)
        (tmp/'libbinder.so').write_bytes(vendor)
        missing=check_imports(tmp)
        if missing:raise ValueError(missing[:5])
        (tmp/'SHA256SUMS').write_text(''.join(hashlib.sha256(p.read_bytes()).hexdigest()+'  '+p.name+'\n' for p in sorted(tmp.iterdir())))
        for p in tmp.iterdir():p.chmod(0o700 if p.name in ('linker64','qms') else 0o600)
        tmp.rename(dst)
    print('verified',dst)
