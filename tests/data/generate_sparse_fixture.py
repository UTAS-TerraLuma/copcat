"""Generates tests/data/fixture-sparse.copc.laz: a small synthetic COPC file
whose octree mixes a dense patch with sparse and lone points, for testing
adaptive point sizes.

Usage (needs `pdal` 2.6+ on PATH; Python standard library only):

    python tests/data/generate_sparse_fixture.py

The scene is deterministic (the same LCG as generate_fixture.py):

- A dense patch: a 12 x 12 m grid of points 0.1 m apart at X 20..32,
  Y 20..32 m from (X0, Y0), on a gentle slope. Light brown, class 2.
- 400 scattered ground points over X 0..60, Y 0..60 m, on the same slope,
  some of them over the patch. Dark red, class 2.
- A pole at X 5, Y 45 m, 7.8 m tall (grey, class 15), and a wire from its
  top 49.8 m east (yellow, class 14): lines of points 0.3 m apart, a thin
  feature that mustn't be drawn as specks.
- 30 points in the air, spread over 230 m (X -85..145, Y -85..145 m) and
  10 to 60 m up. Blue, class 1. They make the octree's cube about 230 m wide,
  so its upper levels are far coarser than the patch.

PDAL puts the scattered points in the coarse nodes and the patch mostly in
deep ones: a coarse node's spacing is metres where the patch's is 0.1 m.
"""

import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OUTPUT = os.path.join(HERE, "fixture-sparse.copc.laz")

X0, Y0, Z0 = 500000.0, 5400000.0, 100.0


class Lcg:
    """Numerical Recipes' 32-bit LCG: the same numbers on every platform."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFF

    def unit(self):
        self.state = (1664525 * self.state + 1013904223) & 0xFFFFFFFF
        return self.state / 2**32


def ground_z(x, y):
    """Rises 1 m over 60 m to the east and 0.5 m to the north."""
    return Z0 + x / 60.0 + 0.5 * y / 60.0


def scene():
    rng = Lcg(20261211)
    points = []  # (x, y relative to X0/Y0, absolute z, class, r, g, b)

    # The dense patch: 121 x 121 points, exactly 0.1 m apart.
    for j in range(121):
        for i in range(121):
            x, y = 20.0 + i * 0.1, 20.0 + j * 0.1
            points.append((x, y, ground_z(x, y), 2, 190, 165, 120))

    # Scattered ground points.
    for _ in range(400):
        x, y = rng.unit() * 60.0, rng.unit() * 60.0
        points.append((x, y, ground_z(x, y), 2, 150, 30, 30))

    # A pole and a wire from it: thin lines of points 0.3 m apart.
    for k in range(27):
        z = ground_z(5.0, 45.0) + k * 0.3
        points.append((5.0, 45.0, z, 15, 120, 120, 120))
    for i in range(1, 167):
        x = 5.0 + i * 0.3
        points.append((x, 45.0, ground_z(5.0, 45.0) + 7.8, 14, 230, 200, 40))

    # Lone points in the air, far apart.
    for _ in range(30):
        x, y = -85.0 + rng.unit() * 230.0, -85.0 + rng.unit() * 230.0
        z = Z0 + 10.0 + rng.unit() * 50.0
        points.append((x, y, z, 1, 40, 80, 220))
    return points


def main():
    points = scene()
    with tempfile.TemporaryDirectory() as tmp:
        csv = os.path.join(tmp, "points.csv")
        with open(csv, "w", newline="\n") as f:
            f.write("X,Y,Z,Classification,Red,Green,Blue\n")
            for x, y, z, cls, r, g, b in points:
                # 8-bit colours scaled to LAS's 16 bits.
                f.write(f"{X0 + x:.2f},{Y0 + y:.2f},{z:.2f},{cls},{r * 257},{g * 257},{b * 257}\n")
        writer = {
            "type": "writers.copc",
            "filename": OUTPUT,
            "scale_x": 0.01,
            "scale_y": 0.01,
            "scale_z": 0.01,
            "offset_x": X0,
            "offset_y": Y0,
            "offset_z": Z0,
            "software_id": "copcat generate_sparse_fixture.py",
            "creation_doy": 1,
            "creation_year": 2026,
        }
        pipeline = [{"type": "readers.text", "filename": csv}, writer]
        subprocess.run(
            ["pdal", "pipeline", "--stdin"],
            input=json.dumps(pipeline),
            text=True,
            check=True,
        )
    print(f"Wrote {OUTPUT}: {len(points)} points, {os.path.getsize(OUTPUT)} bytes")


if __name__ == "__main__":
    sys.exit(main())
