#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Counts the messages of a sensor behind the sensor DSP, also while the system sleeps.

    ssc-stream.py [SENSOR] [RATE_HZ] [SECONDS] [BATCH_S]      accel 2 5 0; as root

It asks for delivery during suspend, as the cover driver (patch 0081) does for the hall
sensor. With BATCH_S the DSP collects that long before it sends. So the tablet falls
asleep in peace and one message has to wake it:

    echo enabled > .../5c00000.remoteproc:glink-edge.IPCRTR.-1.-1/power/wakeup
    rtcwake -m no -s 25; ssc-stream.py accel 5 45 10 & sleep 2; systemctl suspend

Awake again well before the 25 s: messages wake the CPUs. Values are not shown."""
import socket
import struct
import sys
import time

CTRL = 0xfffffffe           # QRTR control port
SERVICE = 400               # sensor manager


def now():
    return time.clock_gettime(time.CLOCK_BOOTTIME)


def varint(v):
    out = b""
    while v > 127:
        out += bytes([v & 127 | 128])
        v >>= 7
    return out + bytes([v])


def field(number, data):
    """A length-delimited protobuf field."""
    return bytes([number << 3 | 2]) + varint(len(data)) + data


class Hub:
    def __init__(self):
        self.s = socket.socket(socket.AF_QIPCRTR, socket.SOCK_DGRAM)
        self.s.settimeout(3)
        self.txn = 0
        self.s.sendto(struct.pack("<5I", 10, SERVICE, 0, 0, 0), (self.s.getsockname()[0], CTRL))
        while True:
            data, sender = self.s.recvfrom(4096)
            if sender[1] != CTRL or len(data) < 20:
                continue
            cmd, service, _, node, port = struct.unpack("<5I", data[:20])
            if cmd == 4 and service == SERVICE:
                self.server = (node, port)
                return
            if cmd == 4 and service == 0:
                sys.exit("no sensor service: is the sensor DSP running?")

    def request(self, suid, msg, payload, spec=b""):
        self.txn += 1
        # suid, message, suspend config: delivery WAKEUP on processor 1, request
        m = field(1, b"\x09" + suid[:8] + b"\x11" + suid[8:]) + b"\x15" + struct.pack("<I", msg)
        m += field(3, b"\x08\x01\x10\x00") + field(4, spec + field(2, payload))
        tlv = b"\x01" + struct.pack("<HH", len(m) + 2, len(m)) + m + b"\x10\x01\x00\x01"
        self.s.sendto(struct.pack("<BHHH", 0, self.txn, 0x20, len(tlv)) + tlv, self.server)

    def find(self, name):
        self.request(b"\xab" * 16, 512, field(1, name) + b"\x10\x01\x18\x01")
        mark = field(1, name) + b"\x12\x12\x09"
        while True:
            data = self.s.recv(65536)
            i = data.find(mark)
            if i >= 0:
                i += len(mark)
                return data[i:i + 8] + data[i + 9:i + 17]


def main():
    args = sys.argv[1:] + ["accel", "2", "5", "0"][len(sys.argv) - 1:]
    rate, seconds, batch = map(float, args[1:4])
    hub = Hub()
    spec = field(1, b"\x08" + varint(int(batch * 1e6))) if batch else b""
    hub.request(hub.find(args[0].encode()), 513, b"\x0d" + struct.pack("<f", rate), spec)
    start, count = now(), 0
    hub.s.settimeout(1)
    while now() < start + seconds:
        try:
            data = hub.s.recv(65536)
        except TimeoutError:
            continue
        if data[0] == 4:
            count += 1
            if batch:
                print(f"{now() - start:.1f} s: {len(data)} bytes", flush=True)
    print(f"{args[0]}: {count} messages in {seconds:.0f} s")


main()
