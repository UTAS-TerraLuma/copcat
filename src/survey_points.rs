//! Survey points: a few hundred known positions, such as GNSS rover shots or
//! ground control, read from a delimited text file to draw over a cloud.
//!
//! A file is read as a [`Table`] of text: a header row, then rows, split on
//! commas, tabs or semicolons, whichever the file uses. [`ColumnMap::guess`]
//! picks the easting, northing, height and ID columns from the header's
//! names, and [`Table::points`] turns the rows into [`SurveyPoint`]s for a
//! [`SurveyLayer`]. Positions stay in the file's (world) coordinates, as
//! `f64`, so a layer outlives the cloud it was added over; [`to_local`]
//! puts one in a cloud's local coordinates, as the cloud's points are.

use std::path::Path;

use glam::Vec3;

use crate::cloud;

/// The delimiters a file may use, in the order a tie goes.
const DELIMITERS: [u8; 3] = *b",\t;";
/// How many records [`sniff_delimiter`] reads to decide.
const SNIFF_RECORDS: usize = 20;

/// A layer's colour to start with: a vivid magenta, which stands out from
/// both aerial imagery's greens and browns and the dark 3D view.
pub const DEFAULT_COLOR: [u8; 3] = [255, 40, 220];
/// A layer's marker diameter to start with, in logical pixels.
pub const DEFAULT_MARKER_SIZE: f32 = 8.0;

/// A delimited text file read as text: its header and its rows, trimmed.
/// Rows can be shorter or longer than the header.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Which column holds what, as the import dialog edits it. Any can be
/// unset; X, Y and Z must be set, and differ, to make points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColumnMap {
    pub x: Option<usize>,
    pub y: Option<usize>,
    pub z: Option<usize>,
    pub id: Option<usize>,
}

/// Columns to make points from: three different ones for the position, and
/// maybe one for the ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Columns {
    pub x: usize,
    pub y: usize,
    pub z: usize,
    pub id: Option<usize>,
}

/// One known position.
#[derive(Clone, Debug, PartialEq)]
pub struct SurveyPoint {
    /// From the ID column, or the row's number (counting from 1, after the
    /// header) if there isn't one or it's blank.
    pub id: String,
    /// Easting, northing and height, in the file's coordinates.
    pub position: [f64; 3],
    /// Whether it's drawn, as ticked in the table.
    pub visible: bool,
}

/// Points from one file, and how they're drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct SurveyLayer {
    /// The file's name without its extension.
    pub name: String,
    pub points: Vec<SurveyPoint>,
    /// Rows left out because their X, Y or Z isn't a number.
    pub skipped: usize,
    /// sRGB.
    pub color: [u8; 3],
    /// The markers' diameter, in logical pixels.
    pub marker_size: f32,
    /// Whether any of its points are drawn.
    pub visible: bool,
    /// Whether each marker has its ID beside it.
    pub show_labels: bool,
    /// Whether its markers are drawn over the cloud, rather than hidden
    /// where the cloud's points are in front of them.
    pub draw_on_top: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum TableError {
    #[error("could not read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("not a delimited text file: {0}")]
    Csv(#[from] csv::Error),
    #[error("the file is empty")]
    Empty,
    #[error("the file has a header but no rows")]
    NoRows,
}

impl Table {
    /// Reads the file at `path` (see [`Table::parse`]).
    pub fn read(path: &Path) -> Result<Self, TableError> {
        let bytes = std::fs::read(path).map_err(|source| TableError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&String::from_utf8_lossy(&bytes))
    }

    /// Splits `text` into a header and rows, on whichever of comma, tab or
    /// semicolon it uses. Fields can be quoted. Blank lines are skipped.
    pub fn parse(text: &str) -> Result<Self, TableError> {
        // Excel writes a byte order mark at the start of UTF-8 CSV.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut records = reader(text, sniff_delimiter(text)).into_records();
        let header = match records.next() {
            Some(record) => fields(&record?),
            None => return Err(TableError::Empty),
        };
        let rows = records
            .map(|record| record.map(|record| fields(&record)))
            .collect::<Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            return Err(TableError::NoRows);
        }
        Ok(Self { header, rows })
    }

    /// The points in the rows, with how many rows were left out because
    /// their X, Y or Z is missing or isn't a number.
    pub fn points(&self, columns: Columns) -> (Vec<SurveyPoint>, usize) {
        let mut skipped = 0;
        let points = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, fields)| {
                let number = |column: usize| {
                    let value: f64 = fields.get(column)?.parse().ok()?;
                    value.is_finite().then_some(value)
                };
                let position = [number(columns.x), number(columns.y), number(columns.z)];
                let [Some(x), Some(y), Some(z)] = position else {
                    skipped += 1;
                    return None;
                };
                let id = columns
                    .id
                    .and_then(|column| fields.get(column))
                    .filter(|id| !id.is_empty())
                    .cloned()
                    .unwrap_or_else(|| (row + 1).to_string());
                Some(SurveyPoint {
                    id,
                    position: [x, y, z],
                    visible: true,
                })
            })
            .collect();
        (points, skipped)
    }
}

/// A CSV reader over `text` split on `delimiter`, trimming fields and
/// allowing rows of any length.
fn reader(text: &str, delimiter: u8) -> csv::Reader<&[u8]> {
    csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(text.as_bytes())
}

fn fields(record: &csv::StringRecord) -> Vec<String> {
    record.iter().map(str::to_owned).collect()
}

/// The delimiter `text` uses: of comma, tab and semicolon, the one that
/// splits its first lines into the most columns, the same number on every
/// line. Comma if none splits them.
pub fn sniff_delimiter(text: &str) -> u8 {
    let columns = |delimiter: u8| {
        let counts: Vec<usize> = reader(text, delimiter)
            .into_records()
            .take(SNIFF_RECORDS)
            .map_while(Result::ok)
            .map(|record| record.len())
            .collect();
        let first = counts.first().copied().unwrap_or(0);
        // A delimiter that splits lines unevenly is probably inside values,
        // such as decimal commas.
        let even = counts.iter().all(|&count| count == first);
        if even { first } else { 0 }
    };
    let mut best = (DELIMITERS[0], 1);
    for delimiter in DELIMITERS {
        let count = columns(delimiter);
        if count > best.1 {
            best = (delimiter, count);
        }
    }
    best.0
}

/// What a column can be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    X,
    Y,
    Z,
    Id,
}

impl ColumnMap {
    /// Guesses each column from the header's names, ignoring case and
    /// punctuation: X from easting, east, E, X or longitude; Y from
    /// northing, north, N, Y or latitude; Z from a name with height,
    /// elevation, Z or altitude in it, preferring an elevation or
    /// ellipsoid height to a pole or antenna height (which is never
    /// guessed); the ID from id, name, code, point or label. Each column is
    /// guessed for one thing at most.
    pub fn guess(header: &[String]) -> Self {
        let words: Vec<Vec<String>> = header.iter().map(|name| words(name)).collect();
        let mut taken = Vec::new();
        let mut best = |role: Role| {
            let column = words
                .iter()
                .enumerate()
                .filter(|(column, _)| !taken.contains(column))
                .map(|(column, words)| (column, score(role, words)))
                .filter(|&(_, score)| score > 0)
                // The leftmost of equals.
                .max_by_key(|&(column, score)| (score, std::cmp::Reverse(column)))
                .map(|(column, _)| column);
            taken.extend(column);
            column
        };
        let (x, y, z) = (best(Role::X), best(Role::Y), best(Role::Z));
        Self {
            x,
            y,
            z,
            id: best(Role::Id),
        }
    }

    /// The columns to make points from, if X, Y and Z are set and differ.
    pub fn columns(&self) -> Option<Columns> {
        let (x, y, z) = (self.x?, self.y?, self.z?);
        (x != y && y != z && x != z).then_some(Columns {
            x,
            y,
            z,
            id: self.id,
        })
    }
}

/// A header name's words, lowercase: split at anything but letters and
/// digits, and where lowercase meets uppercase ("PointID" is "point id").
fn words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut last_lower = false;
    for c in name.chars() {
        let boundary = !c.is_alphanumeric() || (last_lower && c.is_uppercase());
        if boundary && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        last_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// How well a column named `words` fits `role`: 0 not at all, higher
/// better. A name that is exactly a known name beats one containing it.
fn score(role: Role, words: &[String]) -> u32 {
    let has = |names: &[&str]| words.iter().any(|word| names.contains(&word.as_str()));
    let is = |names: &[&str]| words.len() == 1 && has(names);
    match role {
        Role::X => {
            let names = [
                "x",
                "e",
                "easting",
                "eastings",
                "east",
                "lon",
                "long",
                "longitude",
            ];
            if is(&names) {
                10
            } else if has(&["x", "easting", "eastings", "east", "lon", "longitude"]) {
                5
            } else {
                0
            }
        }
        Role::Y => {
            let names = [
                "y",
                "n",
                "northing",
                "northings",
                "north",
                "lat",
                "latitude",
            ];
            if is(&names) {
                10
            } else if has(&["y", "northing", "northings", "north", "lat", "latitude"]) {
                5
            } else {
                0
            }
        }
        Role::Z => {
            // The height of the pole or antenna above the mark, not of the
            // mark.
            if has(&[
                "pole",
                "antenna",
                "ant",
                "rod",
                "instrument",
                "hi",
                "target",
            ]) {
                return 0;
            }
            let exact = ["z", "h", "height", "elevation", "elev", "alt", "altitude"];
            let datum = [
                "z",
                "elevation",
                "elev",
                "ellipsoid",
                "ellipsoidal",
                "orthometric",
                "altitude",
                "alt",
                "ahd",
                "rl",
            ];
            if is(&exact) {
                10
            } else if has(&datum) {
                8
            } else if has(&["height", "hgt", "ht"]) {
                6
            } else if words
                .iter()
                .any(|word| word.contains("height") || word.contains("elev"))
            {
                4
            } else {
                0
            }
        }
        Role::Id => {
            let names = [
                "id", "name", "code", "label", "point", "pt", "station", "stn",
            ];
            if is(&names) || is(&["pointid", "pointname", "ptid", "fid"]) {
                10
            } else if has(&names) {
                5
            } else {
                0
            }
        }
    }
}

impl SurveyLayer {
    /// A layer named `name`, drawn in the default colour and size, without
    /// labels.
    pub fn new(name: impl Into<String>, points: Vec<SurveyPoint>, skipped: usize) -> Self {
        Self {
            name: name.into(),
            points,
            skipped,
            color: DEFAULT_COLOR,
            marker_size: DEFAULT_MARKER_SIZE,
            visible: true,
            show_labels: false,
            draw_on_top: true,
        }
    }

    /// The layer's name for the file at `path`: its name without the
    /// extension.
    pub fn name_for(path: &Path) -> String {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }
}

/// Where `point` is in the local coordinates of a cloud whose origin is
/// `origin` ([`crate::cloud::CloudInfo::origin`]), exactly as the cloud's
/// own points are put there.
pub fn to_local(point: &SurveyPoint, origin: [f64; 3]) -> Vec3 {
    Vec3::from_array(cloud::to_local(point.position, origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header of a real GNSS rover file.
    const ROVER: &str = "\
transect_point_code,Pole height,mga_zone,easting,northing,ellipsoid_height
base_1,0,55,583214.643,5334058.146,77.98191
sn4_0,1.6,55,583166.783,5334213.891,68.59052
";

    fn header(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn parse_should_read_the_header_and_rows() {
        let table = Table::parse(ROVER).unwrap();
        assert_eq!(table.header.len(), 6);
        assert_eq!(table.header[1], "Pole height");
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1][0], "sn4_0");
    }

    #[test]
    fn guess_should_map_the_rover_header() {
        let table = Table::parse(ROVER).unwrap();
        assert_eq!(
            ColumnMap::guess(&table.header),
            ColumnMap {
                x: Some(3),
                y: Some(4),
                z: Some(5),
                id: Some(0),
            }
        );
    }

    #[test]
    fn guess_should_prefer_an_elevation_to_a_pole_height_whatever_the_order() {
        let map = ColumnMap::guess(&header(&["E", "N", "Elevation (m)", "Antenna Height"]));
        assert_eq!(map.z, Some(2));
        let map = ColumnMap::guess(&header(&["ID", "Pole height", "X", "Y", "Z"]));
        assert_eq!(
            (map.x, map.y, map.z, map.id),
            (Some(2), Some(3), Some(4), Some(0))
        );
    }

    #[test]
    fn guess_should_never_take_a_pole_height_for_z() {
        let map = ColumnMap::guess(&header(&["easting", "northing", "pole_height"]));
        assert_eq!(map.z, None);
        assert_eq!(map.columns(), None);
    }

    #[test]
    fn guess_should_ignore_case_and_punctuation() {
        let map = ColumnMap::guess(&header(&["PointID", "EASTING", "Northing [m]", "Ell. Hgt"]));
        assert_eq!(
            map,
            ColumnMap {
                x: Some(1),
                y: Some(2),
                z: Some(3),
                id: Some(0),
            }
        );
    }

    #[test]
    fn guess_should_not_read_zone_as_z() {
        let map = ColumnMap::guess(&header(&["zone", "x", "y"]));
        assert_eq!(map.z, None);
    }

    #[test]
    fn columns_should_need_three_different_columns() {
        let map = ColumnMap {
            x: Some(0),
            y: Some(1),
            z: Some(1),
            id: None,
        };
        assert_eq!(map.columns(), None);
        let map = ColumnMap { z: Some(2), ..map };
        assert!(map.columns().is_some());
    }

    #[test]
    fn sniff_delimiter_should_find_tabs_and_semicolons() {
        assert_eq!(sniff_delimiter("a\tb\tc\n1\t2\t3\n"), b'\t');
        assert_eq!(sniff_delimiter("a;b;c\n1;2;3\n"), b';');
        assert_eq!(sniff_delimiter("a,b,c\n1,2,3\n"), b',');
    }

    #[test]
    fn sniff_delimiter_should_see_past_decimal_commas() {
        // Semicolons, with commas as decimal points: the commas split the
        // lines unevenly.
        assert_eq!(sniff_delimiter("id;x;y\np1;1,5;2\np2;3;4,25\n"), b';');
    }

    #[test]
    fn parse_should_read_quoted_fields_and_a_byte_order_mark() {
        let table = Table::parse("\u{feff}\"id\",\"x\"\n\"a, b\",\"1.5\"\n").unwrap();
        assert_eq!(table.header, ["id", "x"]);
        assert_eq!(table.rows, [["a, b", "1.5"]]);
    }

    #[test]
    fn parse_should_read_tab_separated_rows() {
        let table = Table::parse("id\tx\ty\tz\np1\t1\t2\t3\n").unwrap();
        assert_eq!(table.rows, [["p1", "1", "2", "3"]]);
    }

    #[test]
    fn parse_should_reject_an_empty_file_and_one_without_rows() {
        assert!(matches!(Table::parse(""), Err(TableError::Empty)));
        assert!(matches!(Table::parse("x,y,z\n"), Err(TableError::NoRows)));
    }

    #[test]
    fn points_should_skip_and_count_rows_without_numbers() {
        let text = "id,x,y,z\n\
                    a,1,2,3\n\
                    b,1,,3\n\
                    c,1,2,high\n\
                    d,1,2\n\
                    e, 4 , 5 , 6 \n";
        let table = Table::parse(text).unwrap();
        let columns = ColumnMap::guess(&table.header).columns().unwrap();
        let (points, skipped) = table.points(columns);
        assert_eq!(skipped, 3);
        let ids: Vec<_> = points.iter().map(|point| point.id.as_str()).collect();
        assert_eq!(ids, ["a", "e"]);
        assert_eq!(points[1].position, [4.0, 5.0, 6.0]);
        assert!(points.iter().all(|point| point.visible));
    }

    #[test]
    fn points_should_number_rows_without_an_id() {
        let table = Table::parse("x,y,z,name\n1,2,3,\n4,5,6,top\n").unwrap();
        let columns = Columns {
            x: 0,
            y: 1,
            z: 2,
            id: None,
        };
        let (points, _) = table.points(columns);
        assert_eq!(points[0].id, "1");
        assert_eq!(points[1].id, "2");
        // A blank ID is numbered too.
        let (points, _) = table.points(Columns {
            id: Some(3),
            ..columns
        });
        assert_eq!(points[0].id, "1");
        assert_eq!(points[1].id, "top");
    }

    #[test]
    fn points_should_keep_full_precision_in_world_coordinates() {
        let table = Table::parse(ROVER).unwrap();
        let columns = ColumnMap::guess(&table.header).columns().unwrap();
        let (points, skipped) = table.points(columns);
        assert_eq!(skipped, 0);
        assert_eq!(points[0].id, "base_1");
        assert_eq!(points[0].position, [583_214.643, 5_334_058.146, 77.98191]);
    }

    #[test]
    fn to_local_should_subtract_the_origin_as_the_cloud_does() {
        let point = SurveyPoint {
            id: "p".to_owned(),
            position: [583_214.643, 5_334_058.146, 77.981],
            visible: true,
        };
        let origin = [583_200.0, 5_334_000.0, 70.0];
        let local = to_local(&point, origin);
        assert_eq!(
            local.to_array(),
            cloud::to_local(point.position, origin),
            "the same conversion as the cloud's points"
        );
        assert!(
            (local - Vec3::new(14.643, 58.146, 7.981))
                .abs()
                .max_element()
                < 1e-4
        );
    }

    #[test]
    fn name_for_should_drop_the_extension() {
        let path = Path::new("data").join("site_rover.csv");
        assert_eq!(SurveyLayer::name_for(&path), "site_rover");
    }
}
