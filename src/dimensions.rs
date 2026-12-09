//! Colouring points by a number each one has: a standard LAS dimension such
//! as intensity, or an extra bytes dimension the file declares, such as a
//! confidence.
//!
//! Only the dimension being coloured by is decoded, into one `f32` per point
//! (a [`NodeScalar`]), and only while colouring by it: choosing another
//! decodes the nodes again (see [`crate::loader`]). The colour ramp's range
//! comes from a sample of the values loaded so far ([`DimensionSamples`],
//! [`estimate_range`]).

use std::collections::HashMap;
use std::fmt;

use copc_streaming::{Chunk, Fields, VoxelKey};

use crate::heights::ExtraDimension;

/// A dimension every LAS point format (or the ones named) stores, that means
/// something as a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StandardDimension {
    Intensity,
    ReturnNumber,
    NumberOfReturns,
    /// In degrees.
    ScanAngle,
    UserData,
    PointSourceId,
    /// Formats with GPS time (all of COPC's).
    GpsTime,
    /// Near infrared, in format 8.
    Nir,
}

impl StandardDimension {
    pub const ALL: [Self; 8] = [
        Self::Intensity,
        Self::ReturnNumber,
        Self::NumberOfReturns,
        Self::ScanAngle,
        Self::UserData,
        Self::PointSourceId,
        Self::GpsTime,
        Self::Nir,
    ];

    /// What the viewer calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Intensity => "Intensity",
            Self::ReturnNumber => "Return number",
            Self::NumberOfReturns => "Number of returns",
            Self::ScanAngle => "Scan angle",
            Self::UserData => "User data",
            Self::PointSourceId => "Point source ID",
            Self::GpsTime => "GPS time",
            Self::Nir => "NIR",
        }
    }

    /// What `copcat render --dimension` calls it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Intensity => "intensity",
            Self::ReturnNumber => "return-number",
            Self::NumberOfReturns => "number-of-returns",
            Self::ScanAngle => "scan-angle",
            Self::UserData => "user-data",
            Self::PointSourceId => "point-source-id",
            Self::GpsTime => "gps-time",
            Self::Nir => "nir",
        }
    }

    /// The layer to decompress for it, if it isn't always decoded.
    fn field(self) -> Fields {
        match self {
            Self::Intensity => Fields::INTENSITY,
            // In the base layer, which is always decoded.
            Self::ReturnNumber | Self::NumberOfReturns => Fields::empty(),
            Self::ScanAngle => Fields::SCAN_ANGLE,
            Self::UserData => Fields::USER_DATA,
            Self::PointSourceId => Fields::POINT_SOURCE_ID,
            Self::GpsTime => Fields::GPS_TIME,
            Self::Nir => Fields::NIR,
        }
    }
}

/// A dimension points can be coloured by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScalarDimension {
    Standard(StandardDimension),
    /// An extra bytes dimension, by name.
    Extra(String),
}

impl ScalarDimension {
    pub const INTENSITY: Self = Self::Standard(StandardDimension::Intensity);

    /// What the viewer calls it: an extra dimension by its own name.
    pub fn label(&self) -> &str {
        match self {
            Self::Standard(standard) => standard.label(),
            Self::Extra(name) => name,
        }
    }

    /// What `copcat render --dimension` calls it, which [`find`] reads back.
    pub fn name(&self) -> &str {
        match self {
            Self::Standard(standard) => standard.name(),
            Self::Extra(name) => name,
        }
    }
}

impl fmt::Display for ScalarDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The dimensions a file can be coloured by: the standard ones its point
/// format has, then its extra dimensions that are numbers, in file order.
pub fn available(
    has_gps_time: bool,
    has_nir: bool,
    extra: &[ExtraDimension],
) -> Vec<ScalarDimension> {
    StandardDimension::ALL
        .into_iter()
        .filter(|standard| match standard {
            StandardDimension::GpsTime => has_gps_time,
            StandardDimension::Nir => has_nir,
            _ => true,
        })
        .map(ScalarDimension::Standard)
        .chain(
            extra
                .iter()
                .filter(|dimension| dimension.is_number())
                .map(|dimension| ScalarDimension::Extra(dimension.name.clone())),
        )
        .collect()
}

/// Lower case letters and digits only, so `Return_Number`, `return-number`
/// and `ReturnNumber` match.
fn normalise(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The dimension of `available` that `text` names: an extra dimension's
/// exact name, or else any dimension's name or label in any case, with or
/// without spaces, dashes and underscores.
pub fn find(text: &str, available: &[ScalarDimension]) -> Result<ScalarDimension, String> {
    let text = text.trim();
    let exact = available
        .iter()
        .find(|dimension| matches!(dimension, ScalarDimension::Extra(name) if name == text));
    let wanted = normalise(text);
    let loose = || {
        available.iter().find(|dimension| {
            normalise(dimension.name()) == wanted || normalise(dimension.label()) == wanted
        })
    };
    exact.or_else(loose).cloned().ok_or_else(|| {
        let names: Vec<&str> = available.iter().map(ScalarDimension::name).collect();
        format!(
            "the file has no dimension called {text} (it has {})",
            names.join(", ")
        )
    })
}

/// The dimension to colour by: `chosen` if it's `available`, else intensity,
/// else the first. `None` only if nothing is available.
pub fn effective(
    chosen: Option<&ScalarDimension>,
    available: &[ScalarDimension],
) -> Option<ScalarDimension> {
    chosen
        .filter(|chosen| available.contains(chosen))
        .or_else(|| available.iter().find(|d| **d == ScalarDimension::INTENSITY))
        .or_else(|| available.first())
        .cloned()
}

/// One node's values of a dimension, one per point.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeScalar {
    pub dimension: ScalarDimension,
    /// Taken off every value before it was made an `f32`, so big values,
    /// such as GPS times around 10⁹ s, keep their small differences: a
    /// point's value is `offset + values[i]`.
    pub offset: f64,
    /// NaN for a value that couldn't be read.
    pub values: Vec<f32>,
}

impl NodeScalar {
    /// `values` as `f32`s after `offset`, which is the first finite value
    /// rounded down (or 0 if there's none).
    pub fn new(dimension: ScalarDimension, values: &[f64]) -> Self {
        let offset = values
            .iter()
            .find(|value| value.is_finite())
            .map_or(0.0, |value| value.floor());
        Self {
            dimension,
            offset,
            values: values.iter().map(|value| (value - offset) as f32).collect(),
        }
    }

    /// Point `i`'s value.
    pub fn value(&self, i: usize) -> f64 {
        self.offset + f64::from(self.values[i])
    }
}

/// How to read one dimension from a file's nodes.
#[derive(Clone, Debug)]
pub(crate) struct DimensionReader {
    dimension: ScalarDimension,
    /// Where an extra dimension is in each point's extra bytes.
    extra: Option<ExtraDimension>,
}

impl DimensionReader {
    /// Reads `dimension` from a file with the extra dimensions `extra`.
    /// `None` for an extra dimension the file doesn't have as a number.
    pub(crate) fn new(dimension: ScalarDimension, extra: &[ExtraDimension]) -> Option<Self> {
        let extra = match &dimension {
            ScalarDimension::Standard(_) => None,
            ScalarDimension::Extra(name) => Some(
                extra
                    .iter()
                    .find(|d| d.name == *name && d.is_number())?
                    .clone(),
            ),
        };
        Some(Self { dimension, extra })
    }

    /// The layers to decompress, besides those always decoded.
    pub(crate) fn fields(&self) -> Fields {
        match &self.dimension {
            ScalarDimension::Standard(standard) => standard.field(),
            ScalarDimension::Extra(_) => Fields::EXTRA_BYTES,
        }
    }

    /// The values of the dimension in `chunk`, decompressed with
    /// [`Self::fields`]. Each point's extra bytes start `extra_start` bytes
    /// into its record. `None` if the chunk doesn't have them.
    pub(crate) fn read(&self, chunk: &Chunk, extra_start: usize) -> Option<NodeScalar> {
        let cloud = chunk.cloud();
        let values: Vec<f64> = match (&self.dimension, &self.extra) {
            (ScalarDimension::Standard(standard), _) => match standard {
                StandardDimension::Intensity => chunk.intensity()?.map(f64::from).collect(),
                StandardDimension::ReturnNumber => cloud.return_number().map(f64::from).collect(),
                StandardDimension::NumberOfReturns => {
                    cloud.number_of_returns().map(f64::from).collect()
                }
                StandardDimension::ScanAngle => chunk.scan_angle()?.map(f64::from).collect(),
                StandardDimension::UserData => chunk.user_data()?.map(f64::from).collect(),
                StandardDimension::PointSourceId => {
                    chunk.point_source_id()?.map(f64::from).collect()
                }
                StandardDimension::GpsTime => chunk.gps_time()?.collect(),
                StandardDimension::Nir => chunk.nir()?.map(f64::from).collect(),
            },
            (ScalarDimension::Extra(_), Some(extra)) => {
                let record_len = cloud.record_len();
                cloud
                    .raw_bytes()
                    .chunks_exact(record_len)
                    .map(|record| extra.read(&record[extra_start..]).unwrap_or(f64::NAN))
                    .collect()
            }
            (ScalarDimension::Extra(_), None) => return None,
        };
        Some(NodeScalar::new(self.dimension.clone(), &values))
    }
}

/// At most this many values are kept from each node to choose the range
/// from, evenly through its points.
const SAMPLES_PER_NODE: usize = 256;

/// Values of the dimension being coloured by, sampled from each node loaded
/// so far, to choose the colour ramp's range from. Kept by node, so a node
/// loaded again replaces its sample and the order nodes arrive in doesn't
/// matter.
#[derive(Clone, Debug, Default)]
pub struct DimensionSamples {
    dimension: Option<ScalarDimension>,
    by_node: HashMap<VoxelKey, Vec<f64>>,
    /// Changes whenever the sample does.
    version: u64,
}

impl DimensionSamples {
    /// Samples `dimension` from now on, dropping the sample so far if it was
    /// of another.
    pub fn sample(&mut self, dimension: Option<&ScalarDimension>) {
        if self.dimension.as_ref() != dimension {
            self.dimension = dimension.cloned();
            self.by_node.clear();
            self.version += 1;
        }
    }

    /// Adds node `key`'s values, if they're of the dimension sampled.
    pub fn record(&mut self, key: VoxelKey, scalar: &NodeScalar) {
        if self.dimension.as_ref() != Some(&scalar.dimension) || scalar.values.is_empty() {
            return;
        }
        let stride = scalar.values.len().div_ceil(SAMPLES_PER_NODE);
        let values = (0..scalar.values.len())
            .step_by(stride)
            .map(|i| scalar.value(i))
            .collect();
        self.by_node.insert(key, values);
        self.version += 1;
    }

    /// The dimension sampled.
    pub fn dimension(&self) -> Option<&ScalarDimension> {
        self.dimension.as_ref()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Every value sampled, in no particular order.
    pub fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.by_node.values().flatten().copied()
    }
}

/// The range to colour values over, and the values' full extent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueRange {
    /// Mapped to the ends of the colour ramp; values outside are clamped.
    pub auto: [f64; 2],
    /// The lowest and highest values seen.
    pub extent: [f64; 2],
}

/// With this many different values or fewer, such as return numbers or
/// flags, every value gets its own colour: the range is the whole extent.
const FEW_VALUES: usize = 16;
/// The share of values left out at each end of the automatic range, so a
/// long tail, such as intensity's few very bright returns, doesn't take the
/// colours from the rest.
const TAIL: f64 = 0.02;

/// A range that shows `values` well: the 2nd to 98th percentile, or the
/// whole extent if there are only a few different values. `None` if there
/// are no finite values. Doesn't depend on the order of `values`.
pub fn estimate_range(mut values: Vec<f64>) -> Option<ValueRange> {
    values.retain(|value| value.is_finite());
    let (min, max) = values.iter().fold(None, |range, &value| match range {
        None => Some((value, value)),
        Some((low, high)) => Some((f64::min(low, value), f64::max(high, value))),
    })?;
    let mut auto = if has_few_values(&values) {
        [min, max]
    } else {
        let last = values.len() - 1;
        let mut percentile = |share: f64| {
            let index = (last as f64 * share).round() as usize;
            *values.select_nth_unstable_by(index, f64::total_cmp).1
        };
        [percentile(TAIL), percentile(1.0 - TAIL)]
    };
    if auto[0] >= auto[1] {
        auto = [min, max];
    }
    if auto[0] >= auto[1] {
        // Every value the same: the middle of the ramp.
        auto = [min - 0.5, max + 0.5];
    }
    Some(ValueRange {
        auto,
        extent: [min, max],
    })
}

/// Whether `values` hold at most [`FEW_VALUES`] different values.
fn has_few_values(values: &[f64]) -> bool {
    let mut seen: Vec<f64> = Vec::with_capacity(FEW_VALUES + 1);
    for &value in values {
        if !seen.contains(&value) {
            if seen.len() == FEW_VALUES {
                return false;
            }
            seen.push(value);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard(standard: StandardDimension) -> ScalarDimension {
        ScalarDimension::Standard(standard)
    }

    fn extra_descriptor(name: &str, data_type: u8) -> Vec<u8> {
        let mut bytes = vec![0; 192];
        bytes[2] = data_type;
        bytes[4..4 + name.len()].copy_from_slice(name.as_bytes());
        bytes
    }

    #[test]
    fn available_should_list_the_formats_dimensions_then_numeric_extra_ones() {
        let mut undocumented = extra_descriptor("Blob", 0);
        undocumented[3] = 2;
        let extra = crate::heights::parse_extra_bytes(
            &[
                extra_descriptor("Confidence", 9),
                undocumented,
                extra_descriptor("HeightAboveGround", 10),
            ]
            .concat(),
        );
        let dimensions = available(true, false, &extra);
        let names: Vec<&str> = dimensions.iter().map(ScalarDimension::name).collect();
        assert_eq!(
            names,
            [
                "intensity",
                "return-number",
                "number-of-returns",
                "scan-angle",
                "user-data",
                "point-source-id",
                "gps-time",
                "Confidence",
                "HeightAboveGround",
            ]
        );
        let with_nir = available(false, true, &[]);
        assert!(with_nir.contains(&standard(StandardDimension::Nir)));
        assert!(!with_nir.contains(&standard(StandardDimension::GpsTime)));
    }

    #[test]
    fn find_should_match_names_and_labels_loosely_and_extra_names_exactly() {
        let dimensions = [
            ScalarDimension::INTENSITY,
            standard(StandardDimension::ReturnNumber),
            ScalarDimension::Extra("confidence".to_owned()),
            ScalarDimension::Extra("Confidence".to_owned()),
        ];
        for text in ["intensity", "Intensity", " INTENSITY "] {
            assert_eq!(find(text, &dimensions), Ok(ScalarDimension::INTENSITY));
        }
        for text in [
            "return-number",
            "Return number",
            "ReturnNumber",
            "return_number",
        ] {
            assert_eq!(
                find(text, &dimensions),
                Ok(standard(StandardDimension::ReturnNumber))
            );
        }
        // An exact name wins over one that only matches loosely.
        assert_eq!(
            find("Confidence", &dimensions),
            Ok(ScalarDimension::Extra("Confidence".to_owned()))
        );
        let error = find("gps-time", &dimensions).unwrap_err();
        assert!(
            error.contains("no dimension called gps-time")
                && error.contains("intensity, return-number, confidence"),
            "{error}"
        );
        // Every name finds its own dimension again.
        for dimension in available(true, true, &[]) {
            let found = find(dimension.name(), std::slice::from_ref(&dimension));
            assert_eq!(found, Ok(dimension));
        }
    }

    #[test]
    fn effective_should_fall_back_to_intensity_then_the_first() {
        let confidence = ScalarDimension::Extra("Confidence".to_owned());
        let both = [ScalarDimension::INTENSITY, confidence.clone()];
        assert_eq!(
            effective(Some(&confidence), &both),
            Some(confidence.clone())
        );
        assert_eq!(effective(None, &both), Some(ScalarDimension::INTENSITY));
        let missing = ScalarDimension::Extra("Other".to_owned());
        assert_eq!(
            effective(Some(&missing), &both),
            Some(ScalarDimension::INTENSITY)
        );
        assert_eq!(
            effective(None, std::slice::from_ref(&confidence)),
            Some(confidence)
        );
        assert_eq!(effective(None, &[]), None);
    }

    #[test]
    fn node_scalar_should_keep_small_differences_between_big_values() {
        // GPS times a few milliseconds apart, which an f32 alone would merge.
        let times = [
            1_400_000_000.125,
            1_400_000_000.126,
            f64::NAN,
            1_400_000_100.5,
        ];
        let scalar = NodeScalar::new(standard(StandardDimension::GpsTime), &times);
        assert_eq!(scalar.offset, 1_400_000_000.0);
        assert!((scalar.value(1) - scalar.value(0) - 0.001).abs() < 1e-5);
        assert!((scalar.value(3) - 1_400_000_100.5).abs() < 1e-4);
        assert!(scalar.value(2).is_nan());
    }

    #[test]
    fn reader_should_need_a_numeric_extra_dimension() {
        let extra = crate::heights::parse_extra_bytes(
            &[
                extra_descriptor("Blob", 0),
                extra_descriptor("Confidence", 9),
            ]
            .concat(),
        );
        let confidence = ScalarDimension::Extra("Confidence".to_owned());
        let reader = DimensionReader::new(confidence, &extra).unwrap();
        assert_eq!(reader.fields(), Fields::EXTRA_BYTES);
        assert!(DimensionReader::new(ScalarDimension::Extra("Blob".to_owned()), &extra).is_none());
        let intensity = DimensionReader::new(ScalarDimension::INTENSITY, &[]).unwrap();
        assert_eq!(intensity.fields(), Fields::INTENSITY);
    }

    #[test]
    fn estimate_range_should_leave_out_a_long_tail() {
        // Intensity: most returns 500 to 1499, 1 % saturated at 65535.
        let mut values: Vec<f64> = (0..990).map(|i| f64::from(500 + i % 1000)).collect();
        values.extend([65_535.0; 10]);
        let range = estimate_range(values).unwrap();
        assert_eq!(range.extent, [500.0, 65_535.0]);
        let [low, high] = range.auto;
        assert!((500.0..=530.0).contains(&low), "{low}");
        assert!((1450.0..=1500.0).contains(&high), "{high}");
    }

    #[test]
    fn estimate_range_should_use_the_whole_extent_for_a_few_values() {
        let values = [1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 1.0, 1.0, 1.0, 1.0].repeat(20);
        let range = estimate_range(values).unwrap();
        assert_eq!(range.auto, [1.0, 3.0]);
    }

    #[test]
    fn estimate_range_should_centre_a_single_value_and_skip_nan() {
        let range = estimate_range(vec![0.0, f64::NAN, 0.0]).unwrap();
        assert_eq!(range.auto, [-0.5, 0.5]);
        assert_eq!(range.extent, [0.0, 0.0]);
        assert_eq!(estimate_range(vec![f64::NAN]), None);
        assert_eq!(estimate_range(Vec::new()), None);
    }

    #[test]
    fn estimate_range_should_not_depend_on_order() {
        let values: Vec<f64> = (0..5000).map(|i| f64::from((i * 7919) % 5000)).collect();
        let mut reversed = values.clone();
        reversed.reverse();
        assert_eq!(estimate_range(values), estimate_range(reversed));
    }

    #[test]
    fn samples_should_keep_one_sample_per_node_of_the_dimension_sampled() {
        let mut samples = DimensionSamples::default();
        let intensity = NodeScalar::new(ScalarDimension::INTENSITY, &[1.0; 1000]);
        samples.record(VoxelKey::ROOT, &intensity);
        assert_eq!(samples.values().count(), 0, "nothing sampled yet");
        samples.sample(Some(&ScalarDimension::INTENSITY));
        samples.record(VoxelKey::ROOT, &intensity);
        let sampled = samples.values().count();
        assert!((200..=SAMPLES_PER_NODE).contains(&sampled), "{sampled}");
        // Loaded again: replaced, not added.
        samples.record(VoxelKey::ROOT, &intensity);
        assert_eq!(samples.values().count(), sampled);
        let other = NodeScalar::new(standard(StandardDimension::UserData), &[2.0; 10]);
        samples.record(VoxelKey::ROOT, &other);
        assert!(samples.values().all(|value| value == 1.0));
        let version = samples.version();
        samples.sample(Some(&standard(StandardDimension::UserData)));
        assert_eq!(samples.values().count(), 0);
        assert_ne!(samples.version(), version);
    }
}
