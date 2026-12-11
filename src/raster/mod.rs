//! Reading GeoTIFF and Cloud-Optimized GeoTIFF rasters, from a file or over
//! HTTP(S): their georeferencing and overviews, tiles or windows of any
//! level as RGBA8 (orthomosaics) or `f32` (heights), and heights sampled at
//! points or along a line.
//!
//! Decoding is [`tiff_reader`]'s (Deflate, LZW, PackBits, JPEG including
//! YCbCr, ZSTD, LERC; predictors 2 and 3); GeoTIFF keys are parsed with
//! [`geotiff_core`]. Reads block, and a [`Raster`] is `Send + Sync`, so
//! several worker threads can read one at once.
//!
//! Overviews are the reduced-resolution IFDs in the main chain (as GDAL and
//! COGs store them); GDAL internal masks are the mask IFDs beside them.
//! Overviews in SubIFDs aren't found. A striped (non-tiled) file is read in
//! [`STRIP_TILE_SIZE`] windows, each decoding the whole strips it crosses,
//! so a file stored as one huge strip is decoded whole on the first read
//! (up to [`tiff_reader`]'s 1 GiB output budget); fine for modest sizes.

mod geo;
mod sample;
mod source;

use std::collections::HashMap;
use std::sync::Arc;

use geotiff_core::{CrsInfo, GeoKeyDirectory, ModelType, RasterType};
use tiff_reader::source::SharedSource;
use tiff_reader::{ColorModel, ExtraSample, Ifd, TagValue, TiffError, TiffFile};

use crate::cloud::Location;
pub use crate::crs::CrsKind;
pub use geo::{GeoTransform, Level, PixelWindow, WorldRect, choose_level};
pub use sample::{bilinear, bilinear_neighbours, profile_positions};

/// The tile size used to read striped (non-tiled) files.
pub const STRIP_TILE_SIZE: u32 = 256;

/// Most samples [`Raster::sample_profile`] takes in one call.
pub const MAX_PROFILE_SAMPLES: usize = 1_000_000;

const TAG_NEW_SUBFILE_TYPE: u16 = 254;
const TAG_MODEL_PIXEL_SCALE: u16 = 33550;
const TAG_MODEL_TIEPOINT: u16 = 33922;
const TAG_MODEL_TRANSFORMATION: u16 = 34264;
const TAG_GEO_KEY_DIRECTORY: u16 = 34735;
const TAG_GEO_DOUBLE_PARAMS: u16 = 34736;
const TAG_GEO_ASCII_PARAMS: u16 = 34737;
const TAG_GDAL_NODATA: u16 = 42113;
/// NewSubfileType bits.
const REDUCED: u32 = 1;
const MASK: u32 = 4;

#[derive(Debug, thiserror::Error)]
pub enum RasterError {
    #[error("not a valid file URL: {0}")]
    InvalidFileUrl(String),
    #[error(transparent)]
    Request(#[from] ureq::Error),
    #[error(
        "server replied {status} instead of 206 Partial Content; \
         reading a raster over HTTP needs a server that supports range requests"
    )]
    RangeNotSupported { status: u16 },
    #[error("server didn't say how long the file is (no total in Content-Range)")]
    UnknownLength,
    #[error("asked for {expected} bytes at offset {offset} but received {received}")]
    ShortRead {
        offset: u64,
        expected: u64,
        received: usize,
    },
    #[error("read of {len} bytes at offset {offset} goes past the end of the {file_len} byte file")]
    PastEnd {
        offset: u64,
        len: usize,
        file_len: u64,
    },
    #[error(transparent)]
    Tiff(#[from] TiffError),
    #[error("the TIFF has no full-resolution image")]
    NoImage,
    #[error("the TIFF isn't georeferenced: {0}")]
    NotGeoreferenced(&'static str),
    #[error("no level {level}; the raster has {levels}")]
    NoLevel { level: usize, levels: usize },
    #[error("no tile ({tx}, {ty}) in level {level}")]
    NoTile { level: usize, tx: u32, ty: u32 },
    #[error("window {window:?} isn't inside level {level}")]
    BadWindow { level: usize, window: PixelWindow },
    #[error("no band {band}; the raster has {bands}")]
    NoBand { band: usize, bands: usize },
    #[error("can't show {0} as RGBA")]
    NotRgba(String),
    #[error("can't read {0:?} samples as heights")]
    UnsupportedSampleType(SampleType),
    #[error("a profile of {0} samples is too many; use a longer step")]
    TooManySamples(usize),
}

/// How to open a raster over HTTP. Ignored for local files.
#[derive(Clone, Copy, Debug)]
pub struct OpenOptions {
    /// Requests are rounded out to whole blocks of this many bytes, which
    /// are cached.
    pub block_size: usize,
    /// Bytes to fetch in the first request, enough for a typical COG's
    /// header and IFDs.
    pub first_read: usize,
    /// Most bytes of blocks to keep.
    pub cache_bytes: usize,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            block_size: 16 * 1024,
            first_read: 64 * 1024,
            cache_bytes: 64 * 1024 * 1024,
        }
    }
}

/// How each sample is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    /// Any other combination of TIFF SampleFormat and BitsPerSample.
    Other {
        format: u16,
        bits: u16,
    },
}

impl SampleType {
    fn new(format: u16, bits: u16) -> Self {
        match (format, bits) {
            (1, 8) => Self::U8,
            (2, 8) => Self::I8,
            (1, 16) => Self::U16,
            (2, 16) => Self::I16,
            (1, 32) => Self::U32,
            (2, 32) => Self::I32,
            (1, 64) => Self::U64,
            (2, 64) => Self::I64,
            (3, 32) => Self::F32,
            (3, 64) => Self::F64,
            (format, bits) => Self::Other { format, bits },
        }
    }
}

/// What a raster is and where it lies, read when it's opened.
#[derive(Clone, Debug)]
pub struct RasterInfo {
    /// Full-resolution size in pixels.
    pub width: u32,
    pub height: u32,
    /// Samples per pixel, as stored (3 for RGB, also when JPEG-compressed
    /// in YCbCr).
    pub bands: usize,
    pub sample_type: SampleType,
    /// The file's tile size, or `None` for a striped file.
    pub tile_size: Option<[u32; 2]>,
    /// The full resolution (index 0) then each overview, finest first.
    pub levels: Vec<Level>,
    /// GDAL's nodata value, if set.
    pub nodata: Option<f64>,
    /// Full-resolution pixels to world coordinates, corner-based (pixel-is-
    /// point rasters are shifted half a pixel, as GDAL does).
    pub transform: GeoTransform,
    /// The CRS's EPSG code, if it's given as one.
    pub epsg: Option<u32>,
    /// What kind of CRS, from the GeoTIFF model type.
    pub crs: Option<CrsKind>,
    /// Whether the file says its pixels are points (PixelIsPoint) rather than
    /// areas. [`Self::transform`] accounts for it already.
    pub pixel_is_point: bool,
    /// The world-space rectangle the raster covers.
    pub bounds: WorldRect,
}

/// Pixels read from a level: `data` is row-major over `window`.
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels<T> {
    pub window: PixelWindow,
    pub data: Vec<T>,
}

impl<T: Copy> Pixels<T> {
    /// The pixel at level coordinates `(col, row)`, if it's in the window.
    pub fn get(&self, col: u32, row: u32) -> Option<T> {
        self.window.contains(col, row).then(|| {
            let i = (row - self.window.row) as usize * self.window.width as usize
                + (col - self.window.col) as usize;
            self.data[i]
        })
    }
}

/// One sample of a height profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileSample {
    /// Distance along the line from its start, in CRS units.
    pub distance: f64,
    pub position: [f64; 2],
    /// `None` off the raster or where it has no data.
    pub height: Option<f32>,
}

/// An open GeoTIFF. Cheap to share between threads behind an `Arc`.
pub struct Raster {
    tiff: TiffFile,
    info: RasterInfo,
    /// The IFD index of each level and of its mask, if any.
    ifds: Vec<(usize, Option<usize>)>,
}

impl Raster {
    /// Opens `source`: an `http(s)://` URL, a `file://` URL or a path.
    pub fn open(source: &str) -> Result<Self, RasterError> {
        Self::open_with(source, &OpenOptions::default())
    }

    pub fn open_with(source: &str, options: &OpenOptions) -> Result<Self, RasterError> {
        let location =
            Location::parse(source).map_err(|_| RasterError::InvalidFileUrl(source.to_owned()))?;
        let tiff = match location {
            Location::File(path) => TiffFile::open(path)?,
            Location::Http(url) => {
                let source: SharedSource = Arc::new(source::HttpRangeSource::open(&url, options)?);
                TiffFile::from_source(source)?
            }
        };
        Self::from_tiff(tiff)
    }

    /// Reads a raster from bytes in memory.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, RasterError> {
        Self::from_tiff(TiffFile::from_bytes(bytes)?)
    }

    fn from_tiff(tiff: TiffFile) -> Result<Self, RasterError> {
        let ifds = tiff.ifds();
        let subfile = |ifd: &Ifd| {
            ifd.tag(TAG_NEW_SUBFILE_TYPE)
                .and_then(|tag| tag.value.as_u32())
                .unwrap_or(0)
        };
        let base_index = ifds
            .iter()
            .position(|ifd| subfile(ifd) & (REDUCED | MASK) == 0)
            .ok_or(RasterError::NoImage)?;
        let base = &ifds[base_index];
        let bands = usize::from(base.samples_per_pixel());
        let mut overviews: Vec<usize> = (0..ifds.len())
            .filter(|&i| {
                let ifd = &ifds[i];
                subfile(ifd) & (REDUCED | MASK) == REDUCED
                    && usize::from(ifd.samples_per_pixel()) == bands
                    && ifd.width() < base.width()
            })
            .collect();
        overviews.sort_by_key(|&i| std::cmp::Reverse(ifds[i].width()));
        let masks: Vec<usize> = (0..ifds.len())
            .filter(|&i| subfile(&ifds[i]) & MASK != 0)
            .collect();
        let mask_for = |level: &Ifd| {
            masks
                .iter()
                .copied()
                .find(|&m| ifds[m].width() == level.width() && ifds[m].height() == level.height())
        };

        let geo = Georeferencing::read(base)?;
        let base_size = [base.width(), base.height()];
        let level = |ifd: &Ifd, has_mask: bool| {
            let size = [ifd.width(), ifd.height()];
            let (tile_width, tile_height) = match (ifd.tile_width(), ifd.tile_height()) {
                (Some(w), Some(h)) if ifd.is_tiled() => (w, h),
                _ => (STRIP_TILE_SIZE, STRIP_TILE_SIZE),
            };
            Level {
                width: size[0],
                height: size[1],
                tile_width: tile_width.max(1),
                tile_height: tile_height.max(1),
                tiled: ifd.is_tiled(),
                has_mask,
                transform: geo.transform.for_overview(base_size, size),
            }
        };
        let level_ifds: Vec<(usize, Option<usize>)> = std::iter::once(base_index)
            .chain(overviews)
            .map(|i| (i, mask_for(&ifds[i])))
            .collect();
        let levels = level_ifds
            .iter()
            .map(|&(i, mask)| level(&ifds[i], mask.is_some()))
            .collect();
        let layout = base.raster_layout()?;
        let info = RasterInfo {
            width: base.width(),
            height: base.height(),
            bands,
            sample_type: SampleType::new(layout.sample_format, layout.bits_per_sample),
            tile_size: base
                .is_tiled()
                .then(|| Some([base.tile_width()?, base.tile_height()?]))
                .flatten(),
            levels,
            nodata: base
                .tag(TAG_GDAL_NODATA)
                .and_then(|tag| tag.value.as_str())
                .and_then(|text| text.trim_end_matches('\0').trim().parse().ok()),
            transform: geo.transform,
            epsg: geo.epsg,
            crs: geo.crs,
            pixel_is_point: geo.pixel_is_point,
            bounds: geo.transform.bounds(base.width(), base.height()),
        };
        Ok(Self {
            tiff,
            info,
            ifds: level_ifds,
        })
    }

    pub fn info(&self) -> &RasterInfo {
        &self.info
    }

    fn level(&self, level: usize) -> Result<(&Level, &Ifd, Option<&Ifd>), RasterError> {
        let no_level = || RasterError::NoLevel {
            level,
            levels: self.info.levels.len(),
        };
        let &(ifd, mask) = self.ifds.get(level).ok_or_else(no_level)?;
        let mask = mask.map(|m| self.tiff.ifd(m)).transpose()?;
        Ok((&self.info.levels[level], self.tiff.ifd(ifd)?, mask))
    }

    fn tile(&self, level: usize, tx: u32, ty: u32) -> Result<PixelWindow, RasterError> {
        let (info, ..) = self.level(level)?;
        info.tile_window(tx, ty)
            .ok_or(RasterError::NoTile { level, tx, ty })
    }

    fn check_window(&self, level: usize, window: PixelWindow) -> Result<(), RasterError> {
        let (info, ..) = self.level(level)?;
        let inside = window.width > 0
            && window.height > 0
            && u64::from(window.col) + u64::from(window.width) <= u64::from(info.width)
            && u64::from(window.row) + u64::from(window.height) <= u64::from(info.height);
        if inside {
            Ok(())
        } else {
            Err(RasterError::BadWindow { level, window })
        }
    }

    /// Tile `(tx, ty)` of `level` as RGBA8; see [`Self::read_window_rgba`].
    pub fn read_tile_rgba(
        &self,
        level: usize,
        tx: u32,
        ty: u32,
    ) -> Result<Pixels<[u8; 4]>, RasterError> {
        self.read_window_rgba(level, self.tile(level, tx, ty)?)
    }

    /// A window of `level` as RGBA8, for 8-bit grey, grey + alpha, RGB, RGBA,
    /// YCbCr or palette images. A pixel is transparent where its alpha is 0,
    /// where the GDAL internal mask hides it, or where every colour sample
    /// equals the nodata value. Associated (premultiplied) alpha is
    /// unpremultiplied.
    pub fn read_window_rgba(
        &self,
        level: usize,
        window: PixelWindow,
    ) -> Result<Pixels<[u8; 4]>, RasterError> {
        self.check_window(level, window)?;
        let (_, ifd, mask) = self.level(level)?;
        let model = ifd.color_model()?;
        let (colours, extra) = match &model {
            ColorModel::Grayscale { extra_samples, .. } => (1, extra_samples),
            ColorModel::Rgb { extra_samples }
            | ColorModel::YCbCr { extra_samples, .. }
            | ColorModel::Palette { extra_samples, .. }
            | ColorModel::Cmyk { extra_samples }
            | ColorModel::CieLab { extra_samples } => (3, extra_samples),
            other => return Err(RasterError::NotRgba(format!("{other:?}"))),
        };
        let layout = ifd.decoded_raster_layout()?;
        if layout.bits_per_sample != 8 || layout.sample_format != 1 {
            return Err(RasterError::NotRgba(format!(
                "{:?} samples",
                SampleType::new(layout.sample_format, layout.bits_per_sample)
            )));
        }
        let alpha = extra
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ExtraSample::AssociatedAlpha | ExtraSample::UnassociatedAlpha
                )
            })
            .map(|i| (colours + i, extra[i] == ExtraSample::AssociatedAlpha));
        let nodata = self
            .info
            .nodata
            .filter(|v| v.fract() == 0.0 && (0.0..=255.0).contains(v))
            .map(|v| v as u8);
        let stride = layout.samples_per_pixel;
        let bytes = self.tiff.read_decoded_window_bytes_from_ifd(
            ifd,
            window.row as usize,
            window.col as usize,
            window.height as usize,
            window.width as usize,
        )?;
        let mask = mask
            .map(|mask| {
                self.tiff.read_decoded_window_bytes_from_ifd(
                    mask,
                    window.row as usize,
                    window.col as usize,
                    window.height as usize,
                    window.width as usize,
                )
            })
            .transpose()?;
        let data = bytes
            .chunks_exact(stride)
            .enumerate()
            .map(|(i, px)| {
                let rgb = if colours == 1 {
                    [px[0]; 3]
                } else {
                    [px[0], px[1], px[2]]
                };
                let mut a = alpha.map_or(255, |(at, _)| px[at]);
                if nodata.is_some_and(|v| px[..colours].iter().all(|&c| c == v)) {
                    a = 0;
                }
                if mask.as_ref().is_some_and(|m| m[i] == 0) {
                    a = 0;
                }
                let rgb = match alpha {
                    Some((_, true)) if a > 0 && a < 255 => {
                        rgb.map(|c| (u16::from(c) * 255 / u16::from(a)).min(255) as u8)
                    }
                    _ => rgb,
                };
                [rgb[0], rgb[1], rgb[2], a]
            })
            .collect();
        Ok(Pixels { window, data })
    }

    /// Tile `(tx, ty)` of `level`'s `band` as `f32`; see
    /// [`Self::read_window_f32`].
    pub fn read_tile_f32(
        &self,
        level: usize,
        tx: u32,
        ty: u32,
        band: usize,
    ) -> Result<Pixels<f32>, RasterError> {
        self.read_window_f32(level, self.tile(level, tx, ty)?, band)
    }

    /// A window of `level`'s `band` (0-based) as `f32`, from any integer or
    /// float samples, with nodata (and pixels the GDAL mask hides) as NaN.
    pub fn read_window_f32(
        &self,
        level: usize,
        window: PixelWindow,
        band: usize,
    ) -> Result<Pixels<f32>, RasterError> {
        self.check_window(level, window)?;
        if band >= self.info.bands {
            return Err(RasterError::NoBand {
                band,
                bands: self.info.bands,
            });
        }
        let (_, ifd, mask) = self.level(level)?;
        let layout = ifd.raster_layout()?;
        let sample_type = SampleType::new(layout.sample_format, layout.bits_per_sample);
        let bytes = self.tiff.read_band_window_bytes_from_ifd(
            ifd,
            band,
            window.row as usize,
            window.col as usize,
            window.height as usize,
            window.width as usize,
        )?;
        let nodata = self.info.nodata;
        let mut data = match sample_type {
            SampleType::U8 => to_f32::<u8>(&bytes, nodata),
            SampleType::I8 => to_f32::<i8>(&bytes, nodata),
            SampleType::U16 => to_f32::<u16>(&bytes, nodata),
            SampleType::I16 => to_f32::<i16>(&bytes, nodata),
            SampleType::U32 => to_f32::<u32>(&bytes, nodata),
            SampleType::I32 => to_f32::<i32>(&bytes, nodata),
            SampleType::U64 => to_f32::<u64>(&bytes, nodata),
            SampleType::I64 => to_f32::<i64>(&bytes, nodata),
            SampleType::F32 => to_f32::<f32>(&bytes, nodata),
            SampleType::F64 => to_f32::<f64>(&bytes, nodata),
            other => return Err(RasterError::UnsupportedSampleType(other)),
        };
        if let Some(mask) = mask {
            let mask = self.tiff.read_decoded_window_bytes_from_ifd(
                mask,
                window.row as usize,
                window.col as usize,
                window.height as usize,
                window.width as usize,
            )?;
            for (value, m) in data.iter_mut().zip(mask) {
                if m == 0 {
                    *value = f32::NAN;
                }
            }
        }
        Ok(Pixels { window, data })
    }

    /// The height (band 0, full resolution) at world `(x, y)`, interpolated
    /// bilinearly between pixel centres and skipping nodata pixels. `None`
    /// off the raster or where none of the nearest pixels has data.
    pub fn sample_height(&self, x: f64, y: f64) -> Result<Option<f32>, RasterError> {
        Ok(self.sample_heights(0, &[[x, y]])?[0])
    }

    /// Heights along a polyline in world coordinates: every `step` (CRS
    /// units) from its start, plus each vertex and its end (see
    /// [`profile_positions`]). Reads only the full-resolution tiles the
    /// samples need, each once.
    pub fn sample_profile(
        &self,
        line: &[[f64; 2]],
        step: f64,
    ) -> Result<Vec<ProfileSample>, RasterError> {
        self.sample_profile_at(0, line, step)
    }

    /// [`Self::sample_profile`] from `level` (0 is full resolution, then
    /// each overview, finest first), reading only that level's tiles.
    pub fn sample_profile_at(
        &self,
        level: usize,
        line: &[[f64; 2]],
        step: f64,
    ) -> Result<Vec<ProfileSample>, RasterError> {
        let levels = self.info.levels.len();
        if level >= levels {
            return Err(RasterError::NoLevel { level, levels });
        }
        let total: f64 = line
            .windows(2)
            .map(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]))
            .sum();
        let estimate = (total / step).ceil() + line.len() as f64;
        if step > 0.0 && estimate > MAX_PROFILE_SAMPLES as f64 {
            return Err(RasterError::TooManySamples(estimate as usize));
        }
        let positions = profile_positions(line, step);
        let points: Vec<[f64; 2]> = positions.iter().map(|&(_, p)| p).collect();
        let heights = self.sample_heights(level, &points)?;
        Ok(positions
            .into_iter()
            .zip(heights)
            .map(|((distance, position), height)| ProfileSample {
                distance,
                position,
                height,
            })
            .collect())
    }

    /// Bilinear heights at `points` from `level_index`, reading each needed
    /// tile once.
    fn sample_heights(
        &self,
        level_index: usize,
        points: &[[f64; 2]],
    ) -> Result<Vec<Option<f32>>, RasterError> {
        let level = &self.info.levels[level_index];
        let (width, height) = (i64::from(level.width), i64::from(level.height));
        let pixels: Vec<Option<[f64; 2]>> = points
            .iter()
            .map(|&[x, y]| {
                let [col, row] = level.transform.world_to_pixel(x, y)?;
                let inside =
                    (0.0..=width as f64).contains(&col) && (0.0..=height as f64).contains(&row);
                inside.then_some([col, row])
            })
            .collect();
        let on_raster = |i: i64, j: i64| (0..width).contains(&i) && (0..height).contains(&j);
        let mut tiles: HashMap<(u32, u32), Option<Pixels<f32>>> = HashMap::new();
        for &[col, row] in pixels.iter().flatten() {
            for (i, j, weight) in bilinear_neighbours(col, row) {
                if weight > 0.0 && on_raster(i, j) {
                    tiles.insert(level.tile_of(i as u32, j as u32), None);
                }
            }
        }
        for (&(tx, ty), tile) in tiles.iter_mut() {
            *tile = Some(self.read_tile_f32(level_index, tx, ty, 0)?);
        }
        let value = |i: i64, j: i64| {
            if !on_raster(i, j) {
                return None;
            }
            let (i, j) = (i as u32, j as u32);
            tiles.get(&level.tile_of(i, j))?.as_ref()?.get(i, j)
        };
        Ok(pixels
            .iter()
            .map(|pixel| pixel.and_then(|[col, row]| bilinear(col, row, value)))
            .collect())
    }
}

/// Samples of type `T` (native-endian bytes) as `f32`, nodata as NaN. Nodata
/// is compared in `T`, as GDAL does, so it matches whatever its text's
/// rounding.
fn to_f32<T: Sample>(bytes: &[u8], nodata: Option<f64>) -> Vec<f32> {
    let nodata = nodata.and_then(T::from_nodata);
    bytes
        .chunks_exact(T::SIZE)
        .map(|chunk| {
            let v = T::from_ne(chunk);
            if nodata.is_some_and(|n| v.matches(n)) {
                f32::NAN
            } else {
                v.to_f32()
            }
        })
        .collect()
}

trait Sample: Copy {
    const SIZE: usize = std::mem::size_of::<Self>();
    fn from_ne(bytes: &[u8]) -> Self;
    fn to_f32(self) -> f32;
    /// The nodata value as `Self`, if it's representable.
    fn from_nodata(value: f64) -> Option<Self>;
    fn matches(self, nodata: Self) -> bool;
}

macro_rules! integer_sample {
    ($($t:ty),*) => {$(
        impl Sample for $t {
            fn from_ne(bytes: &[u8]) -> Self {
                Self::from_ne_bytes(bytes.try_into().unwrap())
            }
            fn to_f32(self) -> f32 {
                self as f32
            }
            fn from_nodata(value: f64) -> Option<Self> {
                let cast = value as Self;
                (value.fract() == 0.0 && cast as f64 == value).then_some(cast)
            }
            fn matches(self, nodata: Self) -> bool {
                self == nodata
            }
        }
    )*};
}
integer_sample!(u8, i8, u16, i16, u32, i32, u64, i64);

macro_rules! float_sample {
    ($($t:ty),*) => {$(
        impl Sample for $t {
            fn from_ne(bytes: &[u8]) -> Self {
                Self::from_ne_bytes(bytes.try_into().unwrap())
            }
            fn to_f32(self) -> f32 {
                self as f32
            }
            fn from_nodata(value: f64) -> Option<Self> {
                Some(value as Self)
            }
            fn matches(self, nodata: Self) -> bool {
                self == nodata || (self.is_nan() && nodata.is_nan())
            }
        }
    )*};
}
float_sample!(f32, f64);

/// Georeferencing from the GeoTIFF tags of the full-resolution IFD.
struct Georeferencing {
    transform: GeoTransform,
    epsg: Option<u32>,
    crs: Option<CrsKind>,
    pixel_is_point: bool,
}

impl Georeferencing {
    fn read(ifd: &Ifd) -> Result<Self, RasterError> {
        let doubles = |code| {
            ifd.tag(code)
                .and_then(|tag| tag.value.as_f64_vec())
                .unwrap_or_default()
        };
        let geokeys = ifd.tag(TAG_GEO_KEY_DIRECTORY).and_then(|directory| {
            let shorts: Vec<u16> = match &directory.value {
                TagValue::Short(values) => values.clone(),
                other => other.as_u64_vec()?.into_iter().map(|v| v as u16).collect(),
            };
            let ascii = ifd
                .tag(TAG_GEO_ASCII_PARAMS)
                .and_then(|tag| tag.value.as_str())
                .unwrap_or("");
            GeoKeyDirectory::parse(&shorts, &doubles(TAG_GEO_DOUBLE_PARAMS), ascii)
        });
        let crs_info = geokeys.as_ref().map(CrsInfo::from_geokeys);
        let raster_type = crs_info
            .as_ref()
            .map_or(RasterType::PixelIsArea, CrsInfo::raster_type_enum);
        let pixel_is_point = raster_type == RasterType::PixelIsPoint;
        let crs = crs_info
            .as_ref()
            .and_then(|info| match info.model_type_enum() {
                ModelType::Projected => Some(CrsKind::Projected),
                ModelType::Geographic | ModelType::Geocentric => Some(CrsKind::Geographic),
                _ => None,
            });

        let scale = doubles(TAG_MODEL_PIXEL_SCALE);
        let tiepoints = doubles(TAG_MODEL_TIEPOINT);
        let matrix = doubles(TAG_MODEL_TRANSFORMATION);
        let transform = if let Ok(matrix) = <[f64; 16]>::try_from(matrix.as_slice()) {
            geotiff_core::GeoTransform::from_transformation_matrix_with_raster_type(
                &matrix,
                raster_type,
            )
        } else if tiepoints.len() == 6 && scale.len() >= 2 {
            let tiepoint: [f64; 6] = tiepoints.as_slice().try_into().unwrap();
            let scale = [scale[0], scale[1], scale.get(2).copied().unwrap_or(0.0)];
            geotiff_core::GeoTransform::from_tiepoint_and_scale_with_raster_type(
                &tiepoint,
                &scale,
                raster_type,
            )
        } else if tiepoints.len() > 6 {
            return Err(RasterError::NotGeoreferenced(
                "it has ground control points, not a transform",
            ));
        } else {
            return Err(RasterError::NotGeoreferenced(
                "no ModelTransformation, or ModelTiepoint with ModelPixelScale",
            ));
        };
        Ok(Self {
            transform: GeoTransform {
                origin_x: transform.origin_x,
                pixel_width: transform.pixel_width,
                skew_x: transform.skew_x,
                origin_y: transform.origin_y,
                skew_y: transform.skew_y,
                pixel_height: transform.pixel_height,
            },
            epsg: crs_info.as_ref().and_then(CrsInfo::epsg),
            crs,
            pixel_is_point,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_should_be_send_and_sync() {
        fn shareable<T: Send + Sync>() {}
        shareable::<Raster>();
    }

    #[test]
    fn to_f32_should_turn_nodata_into_nan_comparing_in_the_sample_type() {
        let bytes: Vec<u8> = [1.5f32, -9999.0, f32::MAX]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        let values = to_f32::<f32>(&bytes, Some(-9999.0));
        assert_eq!(values[0], 1.5);
        assert!(values[1].is_nan());
        // GDAL writes FLT_MAX with 15 digits, which only matches as f32.
        let values = to_f32::<f32>(&bytes, Some("3.40282346638529e+38".parse().unwrap()));
        assert!(values[2].is_nan() && !values[0].is_nan());
    }

    #[test]
    fn to_f32_should_ignore_nodata_an_integer_type_cant_hold() {
        let values = to_f32::<u8>(&[0, 255, 7], Some(-1.0));
        assert_eq!(values, [0.0, 255.0, 7.0]);
        let values = to_f32::<u8>(&[0, 255, 7], Some(255.0));
        assert!(values[1].is_nan());
        let values = to_f32::<i16>(&(-32768i16).to_ne_bytes(), Some(-32768.0));
        assert!(values[0].is_nan());
        let values = to_f32::<f64>(&f64::NAN.to_ne_bytes(), Some(f64::NAN));
        assert!(values[0].is_nan());
    }

    #[test]
    fn sample_type_should_name_tiff_formats() {
        assert_eq!(SampleType::new(1, 8), SampleType::U8);
        assert_eq!(SampleType::new(3, 32), SampleType::F32);
        assert_eq!(
            SampleType::new(1, 1),
            SampleType::Other { format: 1, bits: 1 }
        );
    }
}
