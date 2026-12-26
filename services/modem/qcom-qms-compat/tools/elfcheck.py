"""Reject unsatisfied required imports before running the stock loader."""
from pathlib import Path
import subprocess
def check_imports(root):
    defs=set()
    needs=[]
    for p in root.iterdir():
        if p.name=='SHA256SUMS': continue
        for x in subprocess.check_output(['readelf','-W','--dyn-syms',p],text=True).splitlines():
            cols=x.replace('<OS specific>: 10','IFUNC').split()
            if len(cols)<8 or not cols[0][:-1].isdigit():continue
            name=cols[7].replace('@@','@')
            if cols[6]!='UND':
                defs.update((name,name.split('@')[0]))
            elif cols[4]!='WEAK':needs.append((p.name,name))
    missing=sorted((f,n) for f,n in needs if n not in defs)
    return missing
if __name__=='__main__':
    import sys
    missing=check_imports(Path(sys.argv[1]))
    print(len(missing),'unsatisfied',missing[:10])
    sys.exit(bool(missing))
