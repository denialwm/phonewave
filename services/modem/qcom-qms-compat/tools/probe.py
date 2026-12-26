#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Check fresh NAS and DMS replies without querying identifiers or starting data."""
import socket
import struct
import sys
import time


def discover():
    # CTRL NEW_LOOKUP, with a zero service and instance for an initial snapshot.
    ports = {2: set(), 3: set()}
    with socket.socket(socket.AF_QIPCRTR, socket.SOCK_DGRAM) as sock:
        ns = (sock.getsockname()[0], 0xfffffffe)
        sock.sendto(struct.pack('<5I', 10, 0, 0, 0, 0), ns)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            sock.settimeout(max(0.001, deadline - time.monotonic()))
            packet, source = sock.recvfrom(64)
            if source != ns or len(packet) != 20:
                continue
            op, service, _, node, port = struct.unpack('<5I', packet)
            if op == 4 and not service and not port:
                break
            if service in ports and node == 0 and port:
                if op == 4:
                    ports[service].add(port)
                elif op == 5:
                    ports[service].discard(port)
        else:
            raise TimeoutError('Incomplete QRTR listing')
    if any(len(p) != 1 for p in ports.values()):
        raise ValueError('Missing or ambiguous DMS/NAS service on MPSS')
    return {k: p.pop() for k, p in ports.items()}


def validate(reply, command):
    if len(reply) < 14 or struct.unpack_from('<BHHH', reply) != (2, 1, command, len(reply)-7):
        raise ValueError('Bad QMI header')
    pos, ok, payload = 7, False, False
    while pos < len(reply):
        if pos + 3 > len(reply):
            raise ValueError('Short TLV header')
        tag, size = struct.unpack_from('<BH', reply, pos)
        pos += 3
        end = pos + size
        if end > len(reply):
            raise ValueError('Short TLV')
        if tag == 2:
            if ok or reply[pos:end] != bytes(4):
                raise ValueError('QMI error or repeated result')
            ok = True
        elif tag == 1:
            valid = (size == 1 if command == 0x2d
                     else size >= 5 and size == 5 + reply[pos+4])
            if payload or not valid:
                raise ValueError('Unexpected response fields')
            payload = True
        pos = end
    if not (ok and payload):
        raise ValueError('Missing mandatory fields')


def query(port, command):
    peer = (0, port)
    with socket.socket(socket.AF_QIPCRTR, socket.SOCK_DGRAM) as sock:
        sock.settimeout(2)
        start = time.monotonic()
        sock.sendto(struct.pack('<BHHH', 0, 1, command, 0), peer)
        reply, src = sock.recvfrom(8192)
        elapsed = 1000 * (time.monotonic() - start)
        if src != peer:
            raise ValueError('Unexpected peer')
        validate(reply, command)
        return elapsed


def main():
    if not hasattr(socket, 'AF_QIPCRTR'):
        sys.exit('Python with AF_QIPCRTR required')
    try:
        ports = discover()
        for name, service, command in [('NAS', 3, 0x24), ('DMS', 2, 0x2d)]:
            latency = query(ports[service], command)
            print(f'{name} response_ok 1 elapsed_ms {latency:.3f}')
    except (OSError, ValueError) as exc:
        sys.exit(f'Probe failed ({type(exc).__name__})')


if __name__ == '__main__':
    main()
