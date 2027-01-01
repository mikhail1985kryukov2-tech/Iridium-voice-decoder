"""Rebuild the optional detailed map data from Natural Earth 10m ZIPs.
Run from the checkout with Python 3 and pyshp 3.2.1, passing the directory
containing the three archives listed in DATA-LICENSES.txt. No network I/O.
"""
import json
from pathlib import Path
import struct
import sys

import shapefile


def geometry(layer, river):
    # Short chunks enable viewport culling. Millidegree offsets are unsigned
    # relative to the minimum corner. Adjacent chunks share one endpoint.
    def encode(chunk):
        x0, y0 = map(min, zip(*chunk))
        points = [(x - x0, y - y0) for x, y in chunk]
        width, height = map(max, zip(*points))
        head = struct.pack("<iiHHH", x0, y0, width, height, len(chunk) | (river << 15))
        return head + b"".join(struct.pack("<HH", *p) for p in points)

    for shape in layer.iterShapes():
        for start, stop in zip(shape.parts, [*shape.parts[1:], len(shape.points)]):
            part = []
            for lon, lat in shape.points[start:stop]:
                p = (round(lon * 1000), round(lat * 1000))
                if part and abs(part[-1][0] - p[0]) > 180000:
                    if len(part) >= 2:
                        yield encode(part)
                    part = []
                if part and p == part[-1]:
                    continue
                if len(part) == 64 or (part and any(abs(a-b) > 30000 for a, b in zip(part[0], p))):
                    if len(part) >= 2:
                        yield encode(part)
                    part = part[-1:]
                part.append(p)
            if len(part) >= 2:
                yield encode(part)


def main(root):
    def layer(name):
        return shapefile.Reader(str(root / f"ne_10m_{name}.zip"))

    water = b"".join(geometry(layer("coastline"), False))
    water += b"".join(geometry(layer("rivers_lake_centerlines"), True))
    cities = []
    for item in layer("populated_places").iterShapeRecords():
        r = item.record
        name = r.NAME_RU or r.NAME
        lon, lat = item.shape.points[0]
        if name:
            cities.append([r.SCALERANK, round(lon, 4), round(lat, 4), name])
    cities.sort()
    Path("assets/water.dat").write_bytes(water)
    Path("assets/places.json").write_bytes(
        ("[\n" + ",\n".join(json.dumps(c, ensure_ascii=False) for c in cities) + "\n]\n").encode()
    )
    print(len(water), "bytes and", len(cities), "place labels")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
