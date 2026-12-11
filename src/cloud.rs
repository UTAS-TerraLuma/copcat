//! COPC file locations, metadata and coordinate conversion.

use std::ops::{Index, IndexMut};
use std::path::PathBuf;
use std::time::Duration;

use copc_streaming::{CopcError, CopcHeader, VoxelKey};
use glam::Vec3;

use crate::crs::{self, CrsKind};
use crate::dimensions::{self, ScalarDimension};
use crate::heights::{self, ExtraDimension, HeightKind, HeightSource, HeightSources};

/// Where a COPC file lives, parsed from the text the user pasted.
#[derive(Debug, PartialEq)]
pub enum Location {
    Http(String),
    File(PathBuf),
}

impl Location {
    /// Accepts `http(s)://` URLs, `file://` URLs and plain filesystem paths.
    /// Surrounding quotes are stripped because Windows "Copy as path" adds them.
    pub fn parse(input: &str) -> Result<Self, LoadError> {
        let input = input.trim().trim_matches('"');
        if input.is_empty() {
            return Err(LoadError::EmptyLocation);
        }
        if input.starts_with("http://") || input.starts_with("https://") {
            return Ok(Self::Http(input.to_owned()));
        }
        if input.starts_with("file://") {
            let url =
                url::Url::parse(input).map_err(|_| LoadError::InvalidFileUrl(input.to_owned()))?;
            let path = url
                .to_file_path()
                .map_err(|()| LoadError::InvalidFileUrl(input.to_owned()))?;
            return Ok(Self::File(path));
        }
        Ok(Self::File(PathBuf::from(input)))
    }
}

/// Summary of an opened COPC file, from its header.
pub struct CloudInfo {
    pub source: String,
    pub total_points: u64,
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
    /// Where local coordinates start: every position on the GPU is relative
    /// to this. The octree's centre for a cloud opened on its own, and the
    /// viewer's frame (the first cloud's centre) for every cloud opened
    /// beside it, so they all share one frame.
    ///
    /// Georeferenced coordinates (e.g. UTM eastings of ~600,000 m) only keep
    /// ~6 cm of precision in an `f32`, which the GPU needs. Subtracting the
    /// origin in `f64` first keeps sub-millimetre precision near the origin,
    /// so a cloud stays precise as long as it's near the frame's origin.
    pub origin: [f64; 3],
    /// Centre of the file's own COPC octree, in the file's coordinates.
    pub octree_centre: [f64; 3],
    /// Time to read the header and the whole octree hierarchy.
    pub open_time: Duration,
    /// Whether the point format stores RGB colour.
    pub has_rgb: bool,
    /// The extra dimensions a height can come from: those that are numbers.
    pub extra_dimensions: Vec<String>,
    /// Where each height was read from.
    pub heights: HeightSources,
    /// The dimensions points can be coloured by: the point format's, then
    /// the extra dimensions that are numbers.
    pub dimensions: Vec<ScalarDimension>,
    /// The kind of coordinate system, if the file says.
    pub crs: Option<CrsKind>,
    /// Its horizontal coordinate system's EPSG code, if the file gives one.
    pub epsg: Option<u32>,
}

impl CloudInfo {
    pub fn from_header(
        header: &CopcHeader,
        source: &str,
        open_time: Duration,
        extra_dimensions: Vec<String>,
        heights: HeightSources,
    ) -> Self {
        let las_header = header.las_header();
        let bounds = las_header.bounds();
        let format = las_header.point_format();
        let dimensions = dimensions::available(
            format.has_gps_time,
            format.has_nir,
            &self::extra_dimensions(header),
        );
        Self {
            source: source.trim().to_owned(),
            total_points: las_header.number_of_points(),
            bounds_min: [bounds.min.x, bounds.min.y, bounds.min.z],
            bounds_max: [bounds.max.x, bounds.max.y, bounds.max.z],
            origin: header.copc_info().center,
            octree_centre: header.copc_info().center,
            open_time,
            has_rgb: las_header.point_format().has_color,
            extra_dimensions,
            heights,
            dimensions,
            crs: crs_kind(header),
            epsg: crs_epsg(header),
        }
    }

    /// The heights the file has, elevation first.
    pub fn height_kinds(&self) -> impl Iterator<Item = HeightKind> + '_ {
        HeightKind::ALL
            .into_iter()
            .filter(|kind| self.heights[*kind].is_some())
    }

    /// The height to show first: the one in Z, whose octree bounds are exact.
    pub fn default_height(&self) -> HeightKind {
        self.height_kinds()
            .find(|kind| self.heights[*kind] == Some(HeightSource::Z))
            .or_else(|| self.height_kinds().next())
            .expect("resolving the heights checks there's at least one")
    }

    /// The file's bounding box relative to `origin`, in the same space as the points.
    pub fn local_bounds(&self) -> (Vec3, Vec3) {
        let to_local = |p: [f64; 3]| Vec3::from_array(to_local(p, self.origin));
        (to_local(self.bounds_min), to_local(self.bounds_max))
    }

    /// The octree's centre in local coordinates: zero unless the cloud was
    /// opened in another cloud's frame.
    pub fn local_octree_centre(&self) -> Vec3 {
        Vec3::from_array(to_local(self.octree_centre, self.origin))
    }

    /// Whether this cloud's bounding box and `other`'s overlap seen from
    /// above. Clouds in the same coordinate system usually do; ones that
    /// don't may be in different systems, or far apart.
    pub fn overlaps_xy(&self, other: &CloudInfo) -> bool {
        (0..2).all(|axis| {
            self.bounds_min[axis] <= other.bounds_max[axis]
                && other.bounds_min[axis] <= self.bounds_max[axis]
        })
    }
}

/// One of the open layers (so far, only point clouds). Each layer opened in
/// a session gets its own, never reused, so the renderer can keep the nodes
/// of every open cloud apart, shown or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u32);

/// Which part a cloud plays in what's drawn. Any number of clouds can be
/// open, all in one coordinate frame, but at most two are drawn at once:
/// the one being looked at (A) and, while comparing, a second one (B).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloudSlot {
    /// The cloud shown, or the first of the two compared.
    A,
    /// The cloud compared with A.
    B,
}

impl CloudSlot {
    pub const ALL: [Self; 2] = [Self::A, Self::B];

    /// What the layers list calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

/// One value for each of the two clouds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerCloud<T> {
    pub a: T,
    pub b: T,
}

impl<T: Clone> PerCloud<T> {
    /// The same value for both clouds.
    pub fn both(value: T) -> Self {
        Self {
            a: value.clone(),
            b: value,
        }
    }
}

impl<T> Index<CloudSlot> for PerCloud<T> {
    type Output = T;
    fn index(&self, slot: CloudSlot) -> &T {
        match slot {
            CloudSlot::A => &self.a,
            CloudSlot::B => &self.b,
        }
    }
}

impl<T> IndexMut<CloudSlot> for PerCloud<T> {
    fn index_mut(&mut self, slot: CloudSlot) -> &mut T {
        match slot {
            CloudSlot::A => &mut self.a,
            CloudSlot::B => &mut self.b,
        }
    }
}

/// A node of one of the open clouds: what the renderer keeps nodes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    pub cloud: LayerId,
    pub key: VoxelKey,
}

impl NodeId {
    pub fn new(cloud: LayerId, key: VoxelKey) -> Self {
        Self { cloud, key }
    }
}

/// The dimensions in the file's Extra Bytes VLR (or EVLR), if it has one.
pub fn extra_dimensions(header: &CopcHeader) -> Vec<ExtraDimension> {
    let las_header = header.las_header();
    las_header
        .vlrs()
        .iter()
        .chain(las_header.evlrs())
        .find(|vlr| {
            vlr.user_id == heights::EXTRA_BYTES_USER_ID
                && vlr.record_id == heights::EXTRA_BYTES_RECORD_ID
        })
        .map(|vlr| heights::parse_extra_bytes(&vlr.data))
        .unwrap_or_default()
}

/// The kind of CRS in the file's projection VLRs (or EVLRs), if any.
fn crs_kind(header: &CopcHeader) -> Option<CrsKind> {
    crs::crs_kind(
        projection_record(header, crs::WKT_RECORD_ID),
        projection_record(header, crs::GEOKEYS_RECORD_ID),
    )
}

/// The EPSG code of the CRS in the file's projection VLRs, if they give one.
fn crs_epsg(header: &CopcHeader) -> Option<u32> {
    crs::crs_epsg(
        projection_record(header, crs::WKT_RECORD_ID),
        projection_record(header, crs::GEOKEYS_RECORD_ID),
    )
}

/// The data of the projection VLR (or EVLR) `record_id`, if the file has it.
fn projection_record(header: &CopcHeader, record_id: u16) -> Option<&[u8]> {
    let las_header = header.las_header();
    las_header
        .vlrs()
        .iter()
        .chain(las_header.evlrs())
        .find(|vlr| vlr.user_id == crs::PROJECTION_USER_ID && vlr.record_id == record_id)
        .map(|vlr| vlr.data.as_slice())
}

/// Converts a world position to `f32` metres relative to `origin`.
pub fn to_local(position: [f64; 3], origin: [f64; 3]) -> [f32; 3] {
    let [x, y, z] = position;
    let [ox, oy, oz] = origin;
    [(x - ox) as f32, (y - oy) as f32, (z - oz) as f32]
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("no file path or URL given")]
    EmptyLocation,
    #[error("not a valid file URL: {0}")]
    InvalidFileUrl(String),
    #[error("could not open {path}: {source}")]
    OpenFile { path: PathBuf, source: CopcError },
    #[error(transparent)]
    Copc(#[from] CopcError),
    #[error("{0}")]
    Heights(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_should_keep_https_urls_as_http() {
        let location = Location::parse("https://example.com/a.copc.laz").unwrap();
        assert_eq!(
            location,
            Location::Http("https://example.com/a.copc.laz".into())
        );
    }

    #[test]
    fn parse_should_strip_quotes_from_windows_copy_as_path() {
        let location = Location::parse(r#""C:\data\site 1.copc.laz""#).unwrap();
        assert_eq!(
            location,
            Location::File(PathBuf::from(r"C:\data\site 1.copc.laz"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn parse_should_decode_percent_escapes_in_file_urls() {
        let location = Location::parse("file:///C:/data/site%201.copc.laz").unwrap();
        assert_eq!(
            location,
            Location::File(PathBuf::from(r"C:\data\site 1.copc.laz"))
        );
    }

    #[test]
    fn parse_should_reject_blank_input() {
        let error = Location::parse("   ").unwrap_err();
        assert_eq!(error.to_string(), "no file path or URL given");
    }

    /// A cloud covering `min` to `max` (east, north), 10 m tall.
    fn info(min: [f64; 2], max: [f64; 2]) -> CloudInfo {
        CloudInfo {
            source: "site.copc.laz".to_owned(),
            total_points: 1,
            bounds_min: [min[0], min[1], 0.0],
            bounds_max: [max[0], max[1], 10.0],
            origin: [0.0; 3],
            octree_centre: [0.0; 3],
            open_time: Duration::ZERO,
            has_rgb: false,
            extra_dimensions: Vec::new(),
            heights: HeightSources::default(),
            dimensions: Vec::new(),
            crs: None,
            epsg: None,
        }
    }

    #[test]
    fn overlaps_xy_should_be_true_for_clouds_sharing_ground() {
        let a = info([500_000.0, 5_400_000.0], [500_100.0, 5_400_060.0]);
        let b = info([500_090.0, 5_400_050.0], [500_200.0, 5_400_100.0]);
        assert!(a.overlaps_xy(&b) && b.overlaps_xy(&a));
    }

    #[test]
    fn overlaps_xy_should_be_false_for_clouds_apart_on_either_axis() {
        let a = info([500_000.0, 5_400_000.0], [500_100.0, 5_400_060.0]);
        let east = info([500_200.0, 5_400_000.0], [500_300.0, 5_400_060.0]);
        let north = info([500_000.0, 5_400_100.0], [500_100.0, 5_400_160.0]);
        assert!(!a.overlaps_xy(&east) && !a.overlaps_xy(&north));
    }

    #[test]
    fn local_octree_centre_should_be_the_centre_relative_to_the_frame() {
        let mut b = info([0.0; 2], [1.0; 2]);
        b.origin = [500_000.0, 5_400_000.0, 100.0];
        b.octree_centre = [500_050.5, 5_399_990.0, 100.0];
        assert_eq!(b.local_octree_centre(), Vec3::new(50.5, -10.0, 0.0));
    }

    #[test]
    fn to_local_should_keep_millimetres_at_utm_scale() {
        let [x, _, _] = to_local([600_000.123, 0.0, 0.0], [600_000.0, 0.0, 0.0]);
        assert!((x - 0.123).abs() < 1e-6, "{x}");
    }
}
