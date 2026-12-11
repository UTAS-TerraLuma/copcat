//! Hiding points by the value of one of their dimensions, such as
//! "Confidence > 0.5" or "classification != 7", whatever they're coloured
//! by.
//!
//! Up to [`MAX_FILTERS`] filters apply at once, and a point is drawn only if
//! it passes all of them. Each filter tests a [`FilterDimension`]: the LAS
//! classification, or any dimension points can be coloured by. The values
//! of the dimensions filtered by are decoded into each node (see
//! [`crate::loader`]) as [`FilterColumn`]s, and the GPU drops the points
//! that fail (see `points.wgsl`), so they leave no depth behind for eye-dome
//! lighting, survey markers or the difference colouring either.
//!
//! Only the set of dimensions filtered by decides what's decoded: changing
//! a filter's comparison or value is only a change of uniforms.

use std::fmt;

use crate::dimensions::{self, NodeScalar, ScalarDimension};

/// The most filters that apply at once. The GPU gets each node's values of
/// the dimensions filtered by as one `vec4` per point, so there can't be
/// more than four different dimensions either.
pub const MAX_FILTERS: usize = 4;

/// What a filter tests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FilterDimension {
    /// The LAS classification, which points can be filtered by but not
    /// coloured by as a number (colouring by class has its own palette).
    Classification,
    /// A dimension points can also be coloured by.
    Scalar(ScalarDimension),
}

impl FilterDimension {
    /// What the viewer calls it.
    pub fn label(&self) -> &str {
        match self {
            Self::Classification => "Classification",
            Self::Scalar(dimension) => dimension.label(),
        }
    }

    /// What `copcat render --filter` calls it, which [`find`] reads back.
    pub fn name(&self) -> &str {
        match self {
            Self::Classification => "classification",
            Self::Scalar(dimension) => dimension.name(),
        }
    }
}

impl fmt::Display for FilterDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The dimensions a cloud whose colourable dimensions are `dimensions` (its
/// [`crate::cloud::CloudInfo::dimensions`]) can be filtered by:
/// classification, then those.
pub fn filterable(dimensions: &[ScalarDimension]) -> Vec<FilterDimension> {
    std::iter::once(FilterDimension::Classification)
        .chain(dimensions.iter().cloned().map(FilterDimension::Scalar))
        .collect()
}

/// The dimension of `available` that `text` names: an extra dimension's
/// exact name, or else any dimension's name or label in any case, with or
/// without spaces, dashes and underscores (as [`dimensions::find`] reads
/// them), or `class` for classification.
pub fn find(text: &str, available: &[FilterDimension]) -> Result<FilterDimension, String> {
    let text = text.trim();
    let wanted = normalise(text);
    let classification = (wanted == "class" || wanted == "classification")
        && available.contains(&FilterDimension::Classification);
    if classification {
        return Ok(FilterDimension::Classification);
    }
    let scalars: Vec<ScalarDimension> = available
        .iter()
        .filter_map(|dimension| match dimension {
            FilterDimension::Scalar(scalar) => Some(scalar.clone()),
            FilterDimension::Classification => None,
        })
        .collect();
    dimensions::find(text, &scalars)
        .map(FilterDimension::Scalar)
        .map_err(|_| {
            let names: Vec<&str> = available.iter().map(FilterDimension::name).collect();
            format!(
                "the file has no dimension called {text} to filter by (it has {})",
                names.join(", ")
            )
        })
}

/// Lower case letters and digits only, as [`dimensions::find`] compares.
fn normalise(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// How a filter compares a point's value with its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Comparison {
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
    Equal,
    NotEqual,
}

impl Comparison {
    pub const ALL: [Self; 6] = [
        Self::Greater,
        Self::GreaterOrEqual,
        Self::Less,
        Self::LessOrEqual,
        Self::Equal,
        Self::NotEqual,
    ];

    /// How the command line writes it: `>`, `>=`, `<`, `<=`, `=` or `!=`.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
            Self::Less => "<",
            Self::LessOrEqual => "<=",
            Self::Equal => "=",
            Self::NotEqual => "!=",
        }
    }

    /// How the viewer shows it: `>`, `≥`, `<`, `≤`, `=` or `≠`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Greater => ">",
            Self::GreaterOrEqual => "≥",
            Self::Less => "<",
            Self::LessOrEqual => "≤",
            Self::Equal => "=",
            Self::NotEqual => "≠",
        }
    }

    /// What `points.wgsl` calls it: its place in [`Self::ALL`].
    pub(crate) fn code(self) -> u32 {
        Self::ALL
            .iter()
            .position(|comparison| *comparison == self)
            .expect("every comparison is in ALL") as u32
    }

    /// Whether `value` compares so with `with`. False for NaN, whatever the
    /// comparison.
    pub fn holds(self, value: f64, with: f64) -> bool {
        if value.is_nan() || with.is_nan() {
            return false;
        }
        match self {
            Self::Greater => value > with,
            Self::GreaterOrEqual => value >= with,
            Self::Less => value < with,
            Self::LessOrEqual => value <= with,
            Self::Equal => value == with,
            Self::NotEqual => value != with,
        }
    }

    /// The comparison `text` writes, as a symbol or a word: `>` or `gt`,
    /// `>=`, `≥` or `ge`, `<` or `lt`, `<=`, `≤` or `le`, `=`, `==` or `eq`,
    /// `!=`, `≠` or `ne`.
    fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            ">" | "gt" => Self::Greater,
            ">=" | "≥" | "ge" => Self::GreaterOrEqual,
            "<" | "lt" => Self::Less,
            "<=" | "≤" | "le" => Self::LessOrEqual,
            "=" | "==" | "eq" => Self::Equal,
            "!=" | "≠" | "ne" => Self::NotEqual,
            _ => return None,
        })
    }
}

impl fmt::Display for Comparison {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Draw only the points whose value of `dimension` compares with `value`
/// as `comparison` says, such as "Confidence > 1".
#[derive(Clone, Debug, PartialEq)]
pub struct PointFilter {
    pub dimension: FilterDimension,
    pub comparison: Comparison,
    pub value: f64,
}

impl PointFilter {
    /// Whether a point with `value` is drawn. A NaN value (one that
    /// couldn't be read) never is.
    pub fn keeps(&self, value: f64) -> bool {
        self.comparison.holds(value, self.value)
    }

    /// The filter as `copcat render --filter` takes it, such as
    /// `gps-time >= 1400000000.5`, which [`parse`] reads back.
    pub fn expression(&self) -> String {
        format!(
            "{} {} {}",
            self.dimension.name(),
            self.comparison.symbol(),
            self.value
        )
    }
}

impl fmt::Display for PointFilter {
    /// As the viewer shows it, such as `Confidence ≥ 0.5`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.dimension, self.comparison, self.value)
    }
}

/// What a filter written as text says, before its dimension is looked up in
/// a file: the dimension's name as written, the comparison and the value.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterText {
    pub dimension: String,
    pub comparison: Comparison,
    pub value: f64,
}

/// The characters a comparison written as a symbol is made of.
const SYMBOL_CHARS: [char; 7] = ['<', '>', '=', '!', '≥', '≤', '≠'];

/// Reads a filter written like `confidence > 1`, `classification = 2`,
/// `intensity>=100` or `gps-time ge 1400000000`: a dimension's name, a
/// comparison (see [`Comparison`]'s symbols and words) and a number. The
/// name may have spaces in it; spaces around a symbol are optional.
pub fn split(text: &str) -> Result<FilterText, String> {
    let text = text.trim();
    let usage = || {
        format!(
            "can't read the filter {text:?}: expected a dimension, a comparison \
             (>, >=, <, <=, =, != or gt, ge, lt, le, eq, ne) and a number, such as \
             \"confidence > 0.5\""
        )
    };
    let (name, comparison, value) = match text.find(SYMBOL_CHARS) {
        Some(start) => {
            let rest = &text[start..];
            let end = rest
                .find(|c| !SYMBOL_CHARS.contains(&c))
                .unwrap_or(rest.len());
            (&text[..start], &rest[..end], &rest[end..])
        }
        // Words, so the last two words are the comparison and the value.
        None => {
            let (before, value) = text.rsplit_once(char::is_whitespace).ok_or_else(usage)?;
            let (name, comparison) = before
                .trim_end()
                .rsplit_once(char::is_whitespace)
                .ok_or_else(usage)?;
            (name, comparison, value)
        }
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(usage());
    }
    let comparison = Comparison::parse(comparison.trim()).ok_or_else(usage)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(usage());
    }
    let value: f64 = value.parse().map_err(|_| {
        format!("can't read the filter {text:?}: {value:?} isn't a number to compare {name} with")
    })?;
    if !value.is_finite() {
        return Err(format!(
            "can't read the filter {text:?}: the value must be a finite number"
        ));
    }
    Ok(FilterText {
        dimension: name.to_owned(),
        comparison,
        value,
    })
}

/// Reads a filter written like [`split`] takes, for a file that can be
/// filtered by `available` (see [`filterable`]).
pub fn parse(text: &str, available: &[FilterDimension]) -> Result<PointFilter, String> {
    let written = split(text)?;
    Ok(PointFilter {
        dimension: find(&written.dimension, available)?,
        comparison: written.comparison,
        value: written.value,
    })
}

/// The different dimensions `filters` test, in the order they first appear:
/// what to decode into each node. At most [`MAX_FILTERS`]; filters after the
/// first [`MAX_FILTERS`] are left out, as they are when drawing.
pub fn decoded_dimensions(filters: &[PointFilter]) -> Vec<FilterDimension> {
    let mut decoded: Vec<FilterDimension> = Vec::new();
    for filter in filters.iter().take(MAX_FILTERS) {
        if !decoded.contains(&filter.dimension) {
            decoded.push(filter.dimension.clone());
        }
    }
    decoded
}

/// One node's values of a dimension filtered by, one per point: like a
/// [`NodeScalar`], `offset + values[i]` is point `i`'s value.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterColumn {
    pub dimension: FilterDimension,
    pub offset: f64,
    /// NaN for a value that couldn't be read.
    pub values: Vec<f32>,
}

impl FilterColumn {
    /// A column of a dimension's values.
    pub fn of_scalar(scalar: NodeScalar) -> Self {
        Self {
            dimension: FilterDimension::Scalar(scalar.dimension),
            offset: scalar.offset,
            values: scalar.values,
        }
    }

    /// A column of LAS classes, which are small enough to need no offset.
    pub fn of_classes(classes: &[u32]) -> Self {
        Self {
            dimension: FilterDimension::Classification,
            offset: 0.0,
            values: classes.iter().map(|&class| class as f32).collect(),
        }
    }

    /// Point `i`'s value.
    pub fn value(&self, i: usize) -> f64 {
        self.offset + f64::from(self.values[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dimensions::StandardDimension;

    fn confidence() -> FilterDimension {
        FilterDimension::Scalar(ScalarDimension::Extra("Confidence".to_owned()))
    }

    fn available() -> Vec<FilterDimension> {
        filterable(&[
            ScalarDimension::INTENSITY,
            ScalarDimension::Standard(StandardDimension::GpsTime),
            ScalarDimension::Extra("Confidence".to_owned()),
            ScalarDimension::Extra("Point source_height".to_owned()),
        ])
    }

    #[test]
    fn filterable_should_list_classification_first_then_the_colourable_dimensions() {
        let available = available();
        let names: Vec<&str> = available.iter().map(FilterDimension::name).collect();
        assert_eq!(
            names,
            [
                "classification",
                "intensity",
                "gps-time",
                "Confidence",
                "Point source_height"
            ]
        );
        assert_eq!(filterable(&[]), [FilterDimension::Classification]);
    }

    #[test]
    fn parse_should_read_symbols_with_or_without_spaces_and_words() {
        let available = available();
        let intensity = FilterDimension::Scalar(ScalarDimension::INTENSITY);
        let cases = [
            ("confidence > 1", confidence(), Comparison::Greater, 1.0),
            (
                "classification = 2",
                FilterDimension::Classification,
                Comparison::Equal,
                2.0,
            ),
            (
                "intensity>=100",
                intensity.clone(),
                Comparison::GreaterOrEqual,
                100.0,
            ),
            (
                "Intensity < -5.5",
                intensity.clone(),
                Comparison::Less,
                -5.5,
            ),
            (
                "intensity<=7",
                intensity.clone(),
                Comparison::LessOrEqual,
                7.0,
            ),
            (
                "class == 6",
                FilterDimension::Classification,
                Comparison::Equal,
                6.0,
            ),
            (
                "classification != 7",
                FilterDimension::Classification,
                Comparison::NotEqual,
                7.0,
            ),
            ("confidence gt 0.5", confidence(), Comparison::Greater, 0.5),
            (
                "Confidence GE 0.5",
                confidence(),
                Comparison::GreaterOrEqual,
                0.5,
            ),
            ("intensity lt 10", intensity.clone(), Comparison::Less, 10.0),
            (
                "intensity le 10",
                intensity.clone(),
                Comparison::LessOrEqual,
                10.0,
            ),
            (
                "intensity eq 10",
                intensity.clone(),
                Comparison::Equal,
                10.0,
            ),
            ("intensity  ne  10", intensity, Comparison::NotEqual, 10.0),
            (
                "Confidence ≥ 0.25",
                confidence(),
                Comparison::GreaterOrEqual,
                0.25,
            ),
            (
                "GPS time >= 1400000000.5",
                FilterDimension::Scalar(ScalarDimension::Standard(StandardDimension::GpsTime)),
                Comparison::GreaterOrEqual,
                1_400_000_000.5,
            ),
            // An extra dimension's name with a space and an underscore in it.
            (
                "Point source_height > 2",
                FilterDimension::Scalar(ScalarDimension::Extra("Point source_height".to_owned())),
                Comparison::Greater,
                2.0,
            ),
        ];
        for (text, dimension, comparison, value) in cases {
            assert_eq!(
                parse(text, &available),
                Ok(PointFilter {
                    dimension,
                    comparison,
                    value
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn parse_should_explain_what_it_cant_read() {
        let available = available();
        for bad in [
            "",
            "confidence",
            "> 1",
            "confidence >",
            "confidence ~ 1",
            "confidence 1",
        ] {
            let error = parse(bad, &available).unwrap_err();
            assert!(error.contains("expected a dimension"), "{bad}: {error}");
        }
        let error = parse("confidence > high", &available).unwrap_err();
        assert!(error.contains("isn't a number"), "{error}");
        let error = parse("confidence > inf", &available).unwrap_err();
        assert!(error.contains("finite"), "{error}");
        let error = parse("nir > 1", &available).unwrap_err();
        assert!(
            error.contains("no dimension called nir")
                && error.contains("classification, intensity, gps-time, Confidence"),
            "{error}"
        );
    }

    #[test]
    fn expression_and_display_should_parse_back_to_the_same_filter() {
        let available = available();
        for dimension in &available {
            for comparison in Comparison::ALL {
                let filter = PointFilter {
                    dimension: dimension.clone(),
                    comparison,
                    value: -1_400_000_000.125,
                };
                assert_eq!(parse(&filter.expression(), &available), Ok(filter.clone()));
                assert_eq!(parse(&filter.to_string(), &available), Ok(filter));
            }
        }
        let filter = PointFilter {
            dimension: confidence(),
            comparison: Comparison::GreaterOrEqual,
            value: 1.0,
        };
        assert_eq!(filter.to_string(), "Confidence ≥ 1");
        assert_eq!(filter.expression(), "Confidence >= 1");
    }

    #[test]
    fn keeps_should_compare_with_the_value_and_never_keep_nan() {
        let filter = |comparison| PointFilter {
            dimension: confidence(),
            comparison,
            value: 1.0,
        };
        let kept = |comparison| -> Vec<f64> {
            [0.5, 1.0, 1.5]
                .into_iter()
                .filter(|value| filter(comparison).keeps(*value))
                .collect()
        };
        assert_eq!(kept(Comparison::Greater), [1.5]);
        assert_eq!(kept(Comparison::GreaterOrEqual), [1.0, 1.5]);
        assert_eq!(kept(Comparison::Less), [0.5]);
        assert_eq!(kept(Comparison::LessOrEqual), [0.5, 1.0]);
        assert_eq!(kept(Comparison::Equal), [1.0]);
        assert_eq!(kept(Comparison::NotEqual), [0.5, 1.5]);
        for comparison in Comparison::ALL {
            assert!(!filter(comparison).keeps(f64::NAN), "{comparison:?}");
        }
    }

    #[test]
    fn comparison_codes_should_be_their_place_in_all() {
        let codes: Vec<u32> = Comparison::ALL.iter().map(|c| c.code()).collect();
        assert_eq!(codes, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn decoded_dimensions_should_list_each_dimension_once_and_ignore_values() {
        let filter = |dimension: FilterDimension, value| PointFilter {
            dimension,
            comparison: Comparison::Greater,
            value,
        };
        let filters = [
            filter(confidence(), 0.5),
            filter(FilterDimension::Classification, 2.0),
            filter(confidence(), 0.9),
        ];
        let decoded = decoded_dimensions(&filters);
        assert_eq!(decoded, [confidence(), FilterDimension::Classification]);
        // Another value or comparison is the same set to decode.
        let mut changed = filters.clone();
        changed[0].value = 0.1;
        changed[1].comparison = Comparison::NotEqual;
        assert_eq!(decoded_dimensions(&changed), decoded);
        assert!(decoded_dimensions(&[]).is_empty());
    }

    #[test]
    fn filter_column_should_keep_small_differences_between_big_values() {
        let gps = ScalarDimension::Standard(StandardDimension::GpsTime);
        let scalar = NodeScalar::new(gps.clone(), &[1_400_000_000.125, 1_400_000_000.126]);
        let column = FilterColumn::of_scalar(scalar);
        assert_eq!(column.dimension, FilterDimension::Scalar(gps));
        assert!((column.value(1) - column.value(0) - 0.001).abs() < 1e-5);
        let classes = FilterColumn::of_classes(&[2, 6]);
        assert_eq!((classes.value(0), classes.value(1)), (2.0, 6.0));
    }
}
