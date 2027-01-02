"""Convert Cheetah rear_nagual_normal golden LSC protobuf to a Braun shading table."""
import math
from pathlib import Path
import struct
import sys

def number(it):
    value = 0
    for shift in range(0, 64, 7):
        byte = next(it)
        value |= (byte & 127) << shift
        if byte < 128:
            return value
    raise ValueError("invalid varint")

def fields(blob):
    it = iter(blob)
    result = {}
    while True:
        try:
            first = next(it)
        except StopIteration:
            return result
        tag, kind = divmod(first, 8)
        if tag == 0 or first >= 128 or tag in result or kind not in (0, 2):
            raise ValueError("unrecognized field layout")
        n = number(it)
        if kind == 2 and n > len(blob):
            raise ValueError("bad length")
        result[tag] = n if kind == 0 else bytes(next(it) for _ in range(n))

def convert(blob):
    envelope = fields(blob)
    any_data = fields(envelope[2])
    if any_data[1] != b'type.googleapis.com/apcamera.whitechapel.WhiSensorFactoryCalibrationData':
        raise ValueError("unexpected sensor calibration")
    table = fields(fields(any_data[2])[1])
    if (table[1], table[2]) != (33, 25):
        raise ValueError("expected 33x25 grid")
    r, gr, gb, b = [struct.unpack('<825f', table[k]) for k in range(3,7)]
    if any(not math.isfinite(x) or x <= 0 for channel in (r,gr,gb,b) for x in channel):
        raise ValueError("invalid sample")
    green = [(x+y)/2 for x,y in zip(gr,gb)]
    # Single map. Braun uses the same map at every colour temperature.
    result = ['','[[shading]]','ct = 5000.0']
    for name, values in [('red', r), ('green', green), ('blue', b)]:
        gains = [values[412]/values[33*y+x] for y in range(0,25,2) for x in range(0,33,2)]
        if min(gains) < 0.90 or max(gains) > 7.0:
            raise ValueError("unexpected response range")
        result.append(name + ' = [' + ', '.join(f'{x:.5f}' for x in gains) + ']')
    return '\n'.join(result)

if __name__ == '__main__':
    print(convert(Path(sys.argv[1]).read_bytes()))
