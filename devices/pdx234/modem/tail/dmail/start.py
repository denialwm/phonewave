"""Serve the modem only. This process runs in a private mount namespace."""
import os, socket, subprocess, time, sys
from pathlib import Path
root=Path(__file__).resolve().parent
rt=root.parent/'qcom-qms-compat'/'root'/'qms'
linker=str(rt/'linker64')
env={'LD_LIBRARY_PATH':str(rt)+':'+str(root)}
dev='/dev/disk/by-partlabel/TA'
if not Path(dev).is_block_device():sys.exit(1)
# Never allow the original Android storage daemon to open a writable device.
os.umask(0o077)
with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as server:
    server.bind('/dev/socket/tad')
    fd=server.fileno()
    tad=subprocess.Popen([linker,str(root/'tad-ro'),dev,'0,16'],
        env=dict(env,ANDROID_SOCKET_tad=str(fd)),pass_fds=(fd,),
        stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    for i in range(100):
        if tad.poll() is not None:break
        if server.getsockopt(socket.SOL_SOCKET,socket.SO_ACCEPTCONN):break
        time.sleep(.02)
    if tad.poll() is not None or not server.getsockopt(socket.SOL_SOCKET,socket.SO_ACCEPTCONN):
        sys.exit('read-only factory reader unavailable')
    print('factory reader ready',flush=True)
os.execve(linker,[linker,str(root/'sony-qmi')],env)
