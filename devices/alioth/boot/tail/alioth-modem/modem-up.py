#!/usr/bin/env python3
"""Bring up the Xiaomi alioth external SDX55 modem over PCIe2/MHI + QRTR.

Starts tqftpserv-sdx55 (QRTR instance 3), Sahara image server and EFS server,
loads MHI transport modules and mhi_pci_generic, waits for Mission Mode and
QRTR DMS, brings up mhi_hwip0 so dmail can own DMS/DPM/WDA/rmnet, and
supervises the EFS/Sahara/TFTP helper daemons.
"""
import ctypes
import os
import struct
import subprocess
import sys
import time

MOD_DIR = os.path.dirname(os.path.realpath(__file__))
LOG_PATH = "/var/log/alioth-modem.log"

DMS_SVC = 2
NAS_SVC = 3
UIM_SVC = 11
WDA_SVC = 26
DPM_SVC = 47

EP_TYPE_PCIE = 3
EP_IFACE = 4
MUX_ID = 1


def log(msg):
    line = f"[{time.strftime('%H:%M:%S')}] {msg}"
    print(line, flush=True)
    try:
        with open(LOG_PATH, "a") as f:
            f.write(line + "\n")
    except OSError:
        pass


def run_cmd(cmd, check=False):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"{cmd}: rc={r.returncode} {r.stderr.strip()}")
    return r


def find_qrtr_service(service_id):
    r = run_cmd(["qrtr-lookup"])
    for line in r.stdout.splitlines():
        f = line.split()
        if len(f) >= 5 and f[0].isdigit() and int(f[0]) == service_id:
            return int(f[3]), int(f[4])
    return None, None


class QmiClient:
    def __init__(self, node, port):
        self.lib = ctypes.CDLL("libqrtr.so.1")
        self.sock = self.lib.qrtr_open(0)
        if self.sock < 0:
            raise RuntimeError("qrtr_open failed")
        self.node = node
        self.port = port
        self.txn = 0

    def close(self):
        if self.sock >= 0:
            os.close(self.sock)
            self.sock = -1

    def call(self, msg_id, tlvs=(), timeout=15):
        self.txn = (self.txn + 1) & 0xFFFF
        body = b"".join(struct.pack("<BH", t, len(v)) + v for t, v in tlvs)
        req = struct.pack("<BHHH", 0, self.txn, msg_id, len(body)) + body
        self.lib.qrtr_sendto(self.sock, self.node, self.port, req, len(req))

        buf = ctypes.create_string_buffer(8192)
        n_node, n_port = ctypes.c_uint32(), ctypes.c_uint32()
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self.lib.qrtr_poll(self.sock, 500) <= 0:
                continue
            n = self.lib.qrtr_recvfrom(
                self.sock, buf, 8192, ctypes.byref(n_node), ctypes.byref(n_port)
            )
            if n <= 0:
                continue
            resp = buf.raw[:n]
            if len(resp) < 7:
                continue
            typ, _txn, mid, _ln = struct.unpack_from("<BHHH", resp, 0)
            if typ == 2 and mid == msg_id:
                out, off = {}, 7
                while off + 3 <= len(resp):
                    t, ln = struct.unpack_from("<BH", resp, off)
                    out[t] = resp[off + 3 : off + 3 + ln]
                    off += 3 + ln
                return out
        return None


def qmi_rc(tlvs):
    if not tlvs or 0x02 not in tlvs or len(tlvs[0x02]) < 4:
        return (-1, -1)
    return struct.unpack("<HH", tlvs[0x02][:4])


def main():
    os.makedirs("/readwrite", exist_ok=True)
    os.makedirs("/var/lib/alioth-modem/efs_writeback", exist_ok=True)
    os.makedirs("/var/log", exist_ok=True)

    log("starting tqftpserv-sdx55 (QRTR instance 3), sahara_srv and efs_srv")
    log_f = open(LOG_PATH, "a")

    tqftp_bin = os.path.join(MOD_DIR, "tqftpserv-sdx55")
    procs = []
    if os.path.exists(tqftp_bin):
        procs.append(subprocess.Popen([tqftp_bin], stdout=log_f, stderr=log_f))
    else:
        log("WARNING: tqftpserv-sdx55 missing")

    for mod in ("qrtr_mhi", "mhi_wwan_ctrl", "mhi_net", "rmnet"):
        r = run_cmd(["modprobe", mod])
        if r.returncode != 0:
            log(f"modprobe {mod} rc={r.returncode}: {r.stderr.strip()}")

    procs.append(
        subprocess.Popen(
            [sys.executable, "-u", os.path.join(MOD_DIR, "sahara_srv.py")],
            stdout=log_f,
            stderr=log_f,
        )
    )
    procs.append(
        subprocess.Popen(
            [sys.executable, "-u", os.path.join(MOD_DIR, "efs_srv.py")],
            stdout=log_f,
            stderr=log_f,
        )
    )
    time.sleep(1.5)

    log("loading mhi_pci_generic to boot SDX55")
    r = run_cmd(["modprobe", "mhi_pci_generic"])
    if r.returncode != 0:
        log(f"modprobe mhi_pci_generic rc={r.returncode}: {r.stderr.strip()}")
        return 1

    for _ in range(60):
        if os.path.exists("/dev/wwan0qmi0"):
            break
        time.sleep(1.5)

    if not os.path.exists("/dev/wwan0qmi0"):
        log("ERROR: /dev/wwan0qmi0 did not appear (modem did not reach Mission Mode)")
        return 1
    log("SDX55 reached Mission Mode (/dev/wwan0qmi0 present)")

    # Wait for DMS on QRTR
    dms_node, dms_port = None, None
    for _ in range(30):
        dms_node, dms_port = find_qrtr_service(DMS_SVC)
        if dms_node is not None:
            break
        time.sleep(1.5)

    if dms_node is None:
        log("ERROR: DMS QMI service did not register on QRTR")
        return 1
    log(f"DMS service up at qrtr node={dms_node} port={dms_port}")

    dms = QmiClient(dms_node, dms_port)
    try:
        ids = dms.call(0x0025)  # DMS_GET_IDS
        if ids and 0x11 in ids:
            imei = ids[0x11].decode("ascii", errors="ignore").strip("\x00")
            log(f"modem IMEI={imei[:6]}********{imei[-2:] if len(imei) >= 8 else ''}")
    finally:
        dms.close()

    # Bring up parent mhi_hwip0 interface; dmail manages DPM, WDA, DMS online, and rmnet_data0.
    if os.path.exists("/sys/class/net/mhi_hwip0"):
        run_cmd(["ip", "link", "set", "mhi_hwip0", "up"])
        log("mhi_hwip0 up (dmail owns DPM/WDA/rmnet_data0)")

    log("SDX55 bring-up complete; supervising helper daemons")
    for p in procs:
        p.wait()
    return 0


if __name__ == "__main__":
    sys.exit(main())
