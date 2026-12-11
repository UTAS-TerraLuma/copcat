"""Generates the synthetic GeoTIFF fixtures in tests/data/raster/, which lie
over fixture.copc.laz (see README.md), for the raster reader's tests.

Usage (needs GDAL 3.6+ with its Python bindings and numpy; made with GDAL
3.13.3 from conda-forge, e.g. `pixi global install gdal`, then that
environment's python):

    python tests/data/generate_rasters.py

Every file covers X 500000..500100, Y 5400000..5400060 in EPSG:32755 (WGS 84
/ UTM zone 55S). Their contents are analytic, so tests can assert exact
values:

- dsm-cog.tif: Float32 heights, 1 m pixels (100 x 60), a tiled COG
  (32 x 32 tiles, Deflate with the floating-point predictor) with two
  average overviews (50 x 30, 25 x 15). The height is the fixture's ground
  plane, `ground_z`, at each pixel's centre, so bilinear sampling is exact
  anywhere. Nodata -9999 over the building's footprint, X 12..30, Y 38..50 m
  from the south-west corner.
- dsm-strips.tif: the same heights and nodata as a plain striped GeoTIFF
  (LZW, 8 rows a strip, no overviews), tagged PixelIsPoint, so reading it
  must give the same georeferencing as the COG.
- rgb-cog.tif: RGB u8, 0.5 m pixels (200 x 120), a tiled COG (64 x 64,
  Deflate) with two average overviews (100 x 60, 50 x 30) and a GDAL internal
  mask. Colours are constant over 2 m cells: for the cell (i, j) =
  (floor(x / 2), floor(y / 2)), metres from the south-west corner, red is
  5 i, green 8 j and blue 128. The mask hides the north-east corner,
  X 90..100, Y 50..60, whose pixels are 0.
- rgb-jpeg-cog.tif: rgb-cog.tif's pixels and mask, JPEG-compressed in YCbCr
  (quality 95), as GDAL writes orthomosaics.
- rgba-strips.tif: the same colours at 2 m (50 x 30) with an alpha band
  that's 0 over the same corner, striped and Deflate-compressed.
"""

import os
import sys

import numpy as np
from osgeo import gdal, osr

gdal.UseExceptions()

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "raster")

X0, Y0, Z0 = 500000.0, 5400000.0, 100.0
WIDTH, DEPTH = 100.0, 60.0
EPSG = 32755
NODATA = -9999.0
# The building's footprint (see generate_fixture.py), nodata in the DSMs.
HOLE = (12.0, 38.0, 30.0, 50.0)
# The corner the RGB mask and alpha hide.
HIDDEN = (90.0, 50.0, 100.0, 60.0)


def ground_z(x, y):
    """generate_fixture.py's ground: rises 4 m west to east, 1 m south to north."""
    return Z0 + 4.0 * x / WIDTH + 1.0 * y / DEPTH


def centres(pixel):
    """Pixel-centre coordinates, metres from the south-west corner, as
    (x, y) grids in north-up row order."""
    cols = int(WIDTH / pixel)
    rows = int(DEPTH / pixel)
    x = (np.arange(cols) + 0.5) * pixel
    y = DEPTH - (np.arange(rows) + 0.5) * pixel
    return np.meshgrid(x, y)


def inside(x, y, box):
    x0, y0, x1, y1 = box
    return (x >= x0) & (x < x1) & (y >= y0) & (y < y1)


def mem(bands, pixel, dtype):
    cols = int(WIDTH / pixel)
    rows = int(DEPTH / pixel)
    ds = gdal.GetDriverByName("MEM").Create("", cols, rows, bands, dtype)
    ds.SetGeoTransform((X0, pixel, 0.0, Y0 + DEPTH, 0.0, -pixel))
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(EPSG)
    ds.SetProjection(srs.ExportToWkt())
    return ds


def dsm():
    x, y = centres(1.0)
    z = ground_z(x, y).astype(np.float32)
    z[inside(x, y, HOLE)] = NODATA
    ds = mem(1, 1.0, gdal.GDT_Float32)
    band = ds.GetRasterBand(1)
    band.SetNoDataValue(NODATA)
    band.WriteArray(z)
    return ds


def colours(pixel):
    x, y = centres(pixel)
    i = np.floor(x / 2.0)
    j = np.floor(y / 2.0)
    rgb = [5 * i, 8 * j, np.full_like(x, 128)]
    hidden = inside(x, y, HIDDEN)
    for channel in rgb:
        channel[hidden] = 0
    return [c.astype(np.uint8) for c in rgb], hidden


COLOUR_INTERPRETATIONS = (gdal.GCI_RedBand, gdal.GCI_GreenBand, gdal.GCI_BlueBand, gdal.GCI_AlphaBand)


def write_bands(ds, channels):
    for index, channel in enumerate(channels):
        band = ds.GetRasterBand(index + 1)
        band.WriteArray(channel)
        band.SetColorInterpretation(COLOUR_INTERPRETATIONS[index])


def rgb_with_mask():
    (r, g, b), hidden = colours(0.5)
    ds = mem(3, 0.5, gdal.GDT_Byte)
    write_bands(ds, (r, g, b))
    ds.CreateMaskBand(gdal.GMF_PER_DATASET)
    ds.GetRasterBand(1).GetMaskBand().WriteArray(np.where(hidden, 0, 255).astype(np.uint8))
    return ds


def rgba():
    (r, g, b), hidden = colours(2.0)
    ds = mem(4, 2.0, gdal.GDT_Byte)
    alpha = np.where(hidden, 0, 255).astype(np.uint8)
    write_bands(ds, (r, g, b, alpha))
    return ds


def cog(src, name, options):
    path = os.path.join(OUT, name)
    gdal.Translate(path, src, format="COG", creationOptions=options)
    return path


def gtiff(src, name, options, metadata=None):
    path = os.path.join(OUT, name)
    if metadata:
        src.SetMetadata(metadata)
    gdal.Translate(path, src, format="GTiff", creationOptions=options)
    return path


def main():
    os.makedirs(OUT, exist_ok=True)
    common = ["RESAMPLING=AVERAGE", "OVERVIEWS=IGNORE_EXISTING"]
    written = [
        cog(dsm(), "dsm-cog.tif", ["BLOCKSIZE=32", "COMPRESS=DEFLATE", "PREDICTOR=YES"] + common),
        gtiff(
            dsm(),
            "dsm-strips.tif",
            ["COMPRESS=LZW", "BLOCKYSIZE=8"],
            {"AREA_OR_POINT": "Point"},
        ),
        cog(rgb_with_mask(), "rgb-cog.tif", ["BLOCKSIZE=64", "COMPRESS=DEFLATE"] + common),
        cog(
            rgb_with_mask(),
            "rgb-jpeg-cog.tif",
            ["BLOCKSIZE=64", "COMPRESS=JPEG", "QUALITY=95"] + common,
        ),
        gtiff(rgba(), "rgba-strips.tif", ["COMPRESS=DEFLATE", "ALPHA=YES", "BLOCKYSIZE=10"]),
    ]
    for path in written:
        info = gdal.Info(path, format="json")
        overviews = [f"{o['size'][0]}x{o['size'][1]}" for o in info["bands"][0].get("overviews", [])]
        print(
            f"{os.path.basename(path)}: {os.path.getsize(path)} bytes, "
            f"{info['size'][0]}x{info['size'][1]}, "
            f"layout {info['metadata'].get('IMAGE_STRUCTURE', {}).get('LAYOUT', '-')}, "
            f"overviews {overviews or '-'}"
        )


if __name__ == "__main__":
    sys.exit(main())
