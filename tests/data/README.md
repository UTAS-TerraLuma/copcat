# Test data

`fixture.copc.laz` is a synthetic COPC file made by `generate_fixture.py`
(Python standard library plus `pdal` on PATH; it was made with PDAL 2.10.2
via its `readers.text` → `writers.copc` pipeline). No real survey data is in
it, so there are no licensing or privacy concerns.

- 7,739 points, LAS 1.4 point format 7 (RGB), scale 0.01 m
- Bounds X 500000–500100, Y 5400000–5400060, Z 100–125 (exact: the ground's
  corners and the tallest tree's tip are placed on them)
- Classes: 2 ground 3,969; 3 low vegetation 400; 5 high vegetation 2,465;
  6 building 905
- Ground sloping up to the east, a building in the north-west with a hedge
  south of it, four cone trees in the south-east. It is asymmetric so a
  mirrored or rotated render fails the tests.

The integration tests (`tests/common/mod.rs`, `expected`) assert these
numbers, and `tests/golden/*.png` are renders of this exact file.

`survey_points.csv` is a hand-written CSV of survey points over the fixture, laid out
like a GNSS rover file (`point_code,Pole height,easting,northing,ellipsoid_height`),
for `tests/ui_survey_points.rs`. Heights are from `ground_z` in `generate_fixture.py`:

- `gcp_sw`, `gcp_se`, `gcp_ne`: on the ground at (10, 10), (95, 5) and (90, 50) m
  from the south-west corner
- `roof`: on the building's roof, at its centre (21, 44)
- `tree_tip`: the tallest tree's tip, (80, 15) at Z 125
- `above_ground`: 2 m above the ground at (50, 30)
- `under_roof`: on the ground under the building's roof, at (26, 40)
- `no_fix`: no height, so it's skipped

`fixture-b.copc.laz` is the same scene changed, to compare with the fixture
(`python generate_fixture.py b`, which writes only this file). Every point
they share is at the same coordinates, drawn from the same random numbers:

- 7,621 points, the same format, scale, offsets and bounds
- The smallest tree (the fourth, at 55, 10 m from the south-west corner) is
  gone: its 481 points are only in the fixture
- A new shed on open ground, 6 × 5 m and 3 m tall at 35–41, 20–25 m: 363
  points (class 6) only in B
- Classes: 2 ground 3,969; 3 low vegetation 400; 5 high vegetation 1,984;
  6 building 1,268

`expected_b` in `tests/common/mod.rs` asserts these, and the `difference_*`
goldens are renders of the two together.

`fixture-dims.copc.laz` is the fixture's scene with values to colour by
(`python generate_fixture.py dims`, which writes only this file): the same
7,739 points, format and bounds, plus intensities and a float extra-bytes
dimension, `Confidence` (PDAL's `extra_dims: "Confidence=float"`). The values
come from their own random numbers, so the points are the fixture's exactly:

- Intensity: open ground 600–2,400, brighter to the north; the building's roof
  4,000 and walls 2,500; the hedge 1,200; trees 200–500. About 1% of points
  are saturated at 65,535 (so 200–65,535 in all, mean 1,948), which the
  automatic range should leave out.
- Confidence: open ground 0.95 in the west falling to 0.35 in the east; the
  building 0.9; the hedge 0.5; trees 0.1–0.3.

`tests/golden_render.rs` (`top_intensity`, `default_confidence`) and
`tests/ui_dimension.rs` use it, and the loader's unit tests read its root node.

`fixture-sparse.copc.laz` is a scene for adaptive point sizes, where dense, sparse
and lone points meet (`python generate_sparse_fixture.py`, PDAL 2.10.2, 50 KB):

- 15,264 points, LAS 1.4 point format 7 (RGB), scale 0.01 m, no CRS
- A dense patch: a 12 × 12 m grid 0.1 m apart (14,641 points, light brown) at X
  500020–500032, Y 5400020–5400032, on a gentle slope (Z 100.5–100.8)
- 400 scattered ground points over 60 × 60 m from (500000, 5400000) on the same
  slope (dark red), some of them over the patch
- A 7.8 m pole at (500005, 5400045) and a wire 49.8 m east from its top: lines of
  points 0.3 m apart (27 grey, class 15; 166 yellow, class 14)
- 30 lone points in the air over 230 m, 10 to 60 m up (blue, class 1), so the
  octree's cube is 225 m wide: bounds X 499922.30–500133.63, Y
  5399919.39–5400144.71, Z 100.04–154.71
- Classes: 1 unclassified 30; 2 ground 15,041; 14 wire 166; 15 pole 27

PDAL put most of the patch in one level 1 node, measured 0.1 m apart, and the
scattered, wire and air points with some of the patch in the root, about 3 m apart:
the root's points over the patch were drawn as bumps on it, and the air points as
the biggest discs. `tests/golden_render.rs` (`sparse_patch_adaptive`) renders it.

`stac/` holds hand-written STAC catalogs pointing at the fixture, served by
the test server (`tests/common/server.rs`) for `tests/stac_client.rs` and
`tests/ui_connectors.rs`:

- `stac/static/`: a static catalog → collection → three items: Site A with one
  COPC asset (the fixture), Site B with none, Site C with two (the fixture,
  and an `s3://` link that can't be opened).
- `stac/api/`: a fake STAC API (landing page, `/collections`, three pages of
  items; the last item, "Late flight", has a PNG thumbnail). Directories are served as their `index.json`, and the server writes
  its own address in place of `{{base}}`.

PDAL's COPC writer doesn't lay out the octree identically on every run, so
regenerating gives a file with the same points but different bytes and node
contents. That changes renders slightly: after regenerating, update the
goldens (see `tests/golden_render.rs`) and say why in the commit.

`raster/` holds synthetic GeoTIFFs over the fixture for the raster reader
(`src/raster/`, `tests/raster.rs`), made by `generate_rasters.py` with GDAL
3.13.3 from conda-forge (its Python bindings and numpy). All cover X
500000–500100, Y 5400000–5400060 in EPSG:32755 (WGS 84 / UTM 55S), the
fixture's extent, and their values are analytic:

- `dsm-cog.tif`: Float32 heights at 1 m (100 × 60), a COG with 32 × 32 tiles,
  Deflate with the floating-point predictor, and average overviews 50 × 30 and
  25 × 15 (which GDAL wrote in 128 × 128 tiles). Heights are `ground_z` from `generate_fixture.py` at pixel centres
  (a plane, so bilinear sampling is exact), with nodata -9999 over the
  building's footprint, 12–30, 38–50 m from the south-west corner.
- `dsm-strips.tif`: the same as a plain striped GeoTIFF (LZW, 8 rows a strip,
  no overviews) tagged PixelIsPoint; it must georeference the same as the COG.
- `rgb-cog.tif`: RGB u8 at 0.5 m (200 × 120), a COG with 64 × 64 Deflate
  tiles, average overviews 100 × 60 and 50 × 30, and a GDAL internal mask.
  Colours are constant over 2 m cells: for the cell `(i, j) = (floor(x / 2),
  floor(y / 2))` (metres from the south-west corner) red is `5 i`, green `8 j`
  and blue 128. The mask hides the north-east corner, 90–100, 50–60 m.
- `rgb-jpeg-cog.tif`: the same pixels and mask, JPEG in YCbCr (quality 95,
  4:2:0), as GDAL writes orthomosaics.
- `rgba-strips.tif`: the same colours at 2 m (50 × 30) with an alpha band, 0
  over the same corner; striped, Deflate.

Each is under 17 KB. GDAL warns that COG block sizes under 128 are unusual;
they're small here to give several tiles and overviews in a few KB.
