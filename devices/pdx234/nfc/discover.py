"""NFC generic netlink control only. Never GET_TARGET or open a card socket."""

import errno
import select
import signal
import socket
import struct
import time
from pathlib import Path

CTRL, GET_FAMILY, NL_ERROR = 16, 3, 2
UP, DOWN, START, STOP, FOUND = 2, 3, 6, 7, 9
FELICA = 1 << 3


def align(n):
    return (n + 3) & ~3


def attr(tag, value):
    if isinstance(value, int):
        value = struct.pack("=I", value)
    return struct.pack("=HH", len(value) + 4, tag) + value.ljust(
        align(len(value)), b"\0"
    )


def attrs(data):
    while data:
        size, tag = struct.unpack_from("=HH", data)
        if not 4 <= size <= len(data):
            raise ValueError("invalid netlink attribute")
        yield tag & 0x3FFF, data[4:size]
        data = data[align(size) :]


def scalar(data):
    if len(data) not in (2, 4):
        raise ValueError("invalid scalar")
    return int.from_bytes(data, "little")


def messages(data):
    while data:
        size, typ, _, seq, _ = struct.unpack_from("=IHHII", data)
        if not 16 <= size <= len(data):
            raise ValueError("invalid netlink packet")
        yield typ, seq, data[16:size]
        data = data[align(size) :]


def event_group(reply):
    info = dict(attrs(reply))
    for _, group in attrs(info[7]):
        entry = dict(attrs(group))
        if entry[1] == b"events\0":
            return scalar(info[1]), scalar(entry[2])
    raise RuntimeError("no NFC events group")


class Reader:
    def __init__(self, sock, index):
        self.sock = sock
        self.seq = 0
        self.found = False
        self.idx = index
        self.family = None
        reply = self.request(CTRL, GET_FAMILY, attr(2, b"nfc\0"))
        self.family, group = event_group(reply)
        sock.setsockopt(270, 1, group)  # SOL_NETLINK, NETLINK_ADD_MEMBERSHIP

    def receive(self):
        packet, addr = self.sock.recvfrom(16384)
        if addr[0] != 0:
            return []
        result = []
        for typ, seq, data in messages(packet):
            if typ == self.family and data[:1] == bytes([FOUND]):
                if scalar(dict(attrs(data[4:]))[1]) == self.idx:
                    self.found = True
            elif seq == self.seq:
                result.append((typ, data))
        return result

    def request(self, family, cmd, body):
        self.seq += 1
        flags = 1 if family == CTRL else 5
        pkt = (
            struct.pack(
                "=IHHIIBBH", 20 + len(body), family, flags, self.seq, 0, cmd, 1, 0
            )
            + body
        )
        self.sock.sendto(pkt, (0, 0))
        end = time.monotonic() + 7
        while time.monotonic() < end:
            for typ, data in self.receive():
                if typ == NL_ERROR:
                    code = -struct.unpack_from("=i", data)[0]
                    if code:
                        raise OSError(code, f"NFC command {cmd}")
                    return
                if family == CTRL and typ == CTRL:
                    return data[4:]
        raise TimeoutError("netlink reply")

    def cycle(self, seconds):
        dev = attr(1, self.idx)
        self.found = False
        self.request(self.family, UP, dev)
        try:
            print("NCI up", flush=True)
            if seconds:
                self.request(self.family, START, dev + attr(13, FELICA))
                print("NFC-F polling", seconds, flush=True)
                try:
                    deadline = time.monotonic() + seconds
                    while not self.found:
                        left = deadline - time.monotonic()
                        if left <= 0 or not select.select([self.sock], [], [], left)[0]:
                            break
                        self.receive()
                    print("target event", self.found, flush=True)
                finally:
                    if not self.found:
                        try:
                            self.request(self.family, STOP, dev)
                        except OSError as exc:
                            if exc.errno not in (
                                errno.EALREADY,
                                errno.EBUSY,
                                errno.EINVAL,
                            ):
                                raise
        finally:
            self.request(self.family, DOWN, dev)
            print("NCI down", flush=True)


def terminate(*_):
    raise SystemExit(1)


def main():
    devices = list(Path("/sys/class/nfc").glob("nfc[0-9]*"))
    if len(devices) != 1 or not any(
        (parent / "driver").resolve().name == "pdx234_nci"
        for parent in devices[0].resolve().parents
    ):
        raise RuntimeError("expected the Xperia controller only")
    idx = int(devices[0].name[3:])
    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGHUP, terminate)
    with socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 16) as sock:
        sock.bind((0, 0))
        sock.settimeout(8)
        Reader(sock, idx).cycle(2)


if __name__ == "__main__":
    main()
