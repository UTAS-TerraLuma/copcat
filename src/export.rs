//! Rendering a view to a PNG: the `copcat render` command, which runs without
//! a window, and the PNG writing the viewer's Save image shares with it.

use std::collections::HashSet;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use clap::{Args, ValueEnum};
use copc_streaming::VoxelKey;
use eframe::egui;
use eframe::egui_wgpu::wgpu;
use glam::Vec3;

use crate::camera::{OrbitCamera, Projection, ViewPreset};
use crate::classification::ClassMask;
use crate::cloud::{CloudInfo, LayerId, NodeId, PerCloud};
use crate::difference::DifferenceStyle;
use crate::dimensions::{self, DimensionSamples, ScalarDimension};
use crate::filter::{self, FilterDimension, MAX_FILTERS, PointFilter};
use crate::format::{file_name, format_count};
use crate::grid::{self, GridStyle};
use crate::heights::{HeightKind, HeightSettings, HeightSource, SourceSetting};
use crate::loader::{Decode, Event, Loader, OpenedCloud};
use crate::lod::{self, LodSettings, Octree};
use crate::raster::Raster;
use crate::raster_render::{RasterLayerDraw, Sheet, default_sheet_z};
use crate::raster_stream::{RasterKind, TileLoader};
use crate::raster_tiles::TileKey;
use crate::renderer::{
    AdaptiveSize, DEFAULT_FILL, DEFAULT_MAX_POINT_PX, DEFAULT_MIN_POINT_PX, DimensionStyle,
    EdlSettings, Image, PointColor, PointRenderer, PointStyle, Viewport, uses_16_bit_color,
};
use crate::theme::Theme;

/// `copcat render`'s arguments. The viewer's Copy as command writes them too,
/// with `command_line`.
#[derive(Args, Debug)]
pub struct RenderArgs {
    /// A COPC file path or URL. Optional with --raster: rasters alone are
    /// drawn from straight above unless the camera options say otherwise.
    #[arg(required_unless_present = "raster")]
    pub source: Option<String>,
    /// A second COPC file path or URL to draw with the first, in its
    /// coordinates, as the viewer's comparison does. The camera still frames
    /// the first.
    #[arg(long, value_name = "SOURCE", requires = "source")]
    pub compare: Option<String>,
    /// A GeoTIFF or COG path or URL to draw with the cloud, as the viewer's
    /// raster layers are: an image (an orthomosaic) flat just below the
    /// cloud, heights (a DSM) as a surface coloured by height. Repeat it for
    /// more; later ones are drawn over earlier ones.
    #[arg(long, value_name = "SOURCE")]
    pub raster: Vec<String>,
    /// Where to save the PNG.
    #[arg(short, long)]
    pub output: PathBuf,
    /// Image width in pixels.
    #[arg(long, default_value_t = 1920)]
    pub width: u32,
    /// Image height in pixels.
    #[arg(long, default_value_t = 1080)]
    pub height: u32,
    #[command(flatten)]
    pub camera: CameraArgs,
    #[command(flatten)]
    pub style: StyleArgs,
    #[command(flatten)]
    pub heights: HeightSettings,
}

/// Where the camera is. Without any of these, it looks at the whole cloud
/// from the south, as the viewer does when it opens a file.
#[derive(Args, Debug)]
#[command(next_help_heading = "Camera")]
pub struct CameraArgs {
    /// Look along an axis, like the viewer's view buttons. Switches to
    /// orthographic unless --projection says otherwise. Applied before the
    /// options below.
    #[arg(long, value_enum)]
    pub view: Option<ViewArg>,
    /// The point the camera looks at, as X,Y,Z in the file's coordinates.
    /// Defaults to the centre of the cloud.
    #[arg(long, value_name = "X,Y,Z", value_parser = parse_xyz, allow_hyphen_values = true)]
    pub target: Option<[f64; 3]>,
    /// Metres from the eye to the target. In orthographic it sets the zoom
    /// instead: the image is 0.83 × this many metres tall.
    #[arg(long, value_name = "METRES")]
    pub distance: Option<f32>,
    /// Which side of the target the eye is on, in degrees anticlockwise from
    /// east: 0 is east of it looking west, -90 south of it looking north.
    #[arg(long, value_name = "DEGREES", allow_hyphen_values = true)]
    pub yaw: Option<f32>,
    /// How far above the target the eye is, in degrees: 0 is level, 90 looks
    /// straight down.
    #[arg(long, value_name = "DEGREES", allow_hyphen_values = true)]
    pub pitch: Option<f32>,
    #[arg(long, value_enum)]
    pub projection: Option<ProjectionArg>,
    /// How much the image shows top to bottom, in degrees. In orthographic
    /// it scales the zoom, like --distance. Defaults to 45.
    #[arg(long, value_name = "DEGREES")]
    pub fov: Option<f32>,
}

/// How the points look, matching the viewer's settings.
#[derive(Args, Debug)]
#[command(next_help_heading = "Style")]
pub struct StyleArgs {
    /// Colour by the file's RGB (if it has any, else height), by height, by
    /// LAS classification, by a dimension (see --dimension), or, with
    /// --compare, by where the two clouds differ on screen: grey where both
    /// draw a point, orange where only the first does and blue where only
    /// the second does.
    #[arg(long, value_enum, default_value_t = ColorArg::Rgb)]
    pub color: ColorArg,
    /// With --color dimension: the dimension to colour by: intensity,
    /// return-number, number-of-returns, scan-angle, user-data,
    /// point-source-id, gps-time, nir (format 8), or the name of an extra
    /// bytes dimension the file has, such as Confidence. Defaults to
    /// intensity. A cloud without it is drawn grey.
    #[arg(long, value_name = "NAME")]
    pub dimension: Option<String>,
    /// With --color dimension: the values at the ends of the colour ramp,
    /// dark blue to yellow, such as `--dimension-range 0,4000`. Defaults to
    /// the 2nd to 98th percentile of the values loaded (or all of them, if
    /// there are only a few different values).
    #[arg(long, value_name = "MIN,MAX", value_parser = parse_range, allow_hyphen_values = true)]
    pub dimension_range: Option<[f64; 2]>,
    /// Draw only the points whose value of a dimension compares so with a
    /// number, whatever --color is, such as `--filter "confidence > 0.5"`
    /// or `--filter "classification != 7"`: a dimension (classification,
    /// or any --dimension takes), a comparison (>, >=, <, <=, =, != or gt,
    /// ge, lt, le, eq, ne) and a number. Repeat it, up to 4 times, to draw
    /// only points that pass every one. A cloud without the dimension isn't
    /// filtered by it.
    #[arg(long, value_name = "EXPRESSION", allow_hyphen_values = true)]
    pub filter: Vec<String>,
    /// With --color difference: how far apart on screen, in pixels, the two
    /// clouds' points may be and still count as both.
    #[arg(long, value_name = "PIXELS", default_value_t = 2.0)]
    pub difference_tolerance: f32,
    /// With --color difference: also require matched points to be within
    /// this many metres of each other along the view direction. Without it,
    /// any point within --difference-tolerance pixels counts, even one far
    /// behind.
    #[arg(long, value_name = "METRES")]
    pub difference_depth: Option<f32>,
    /// With --color classification: don't draw points of these LAS classes,
    /// such as `--hide-class 7,18` for noise. Comma-separated or repeated.
    #[arg(long, value_name = "CLASSES", value_delimiter = ',')]
    pub hide_class: Vec<u8>,
    /// Which height to draw points at. Defaults to the one in Z. --target's
    /// Z is in this height too.
    #[arg(long, value_enum)]
    pub z: Option<HeightKind>,
    /// Size points by how far apart they are on screen (adaptive), or all
    /// the same (fixed, at --point-size). Defaults to adaptive, or to fixed
    /// when --point-size is given.
    #[arg(long, value_enum)]
    pub point_size_mode: Option<PointSizeArg>,
    /// Fixed point diameter in pixels. Defaults to 2.
    #[arg(long, value_name = "PIXELS")]
    pub point_size: Option<f32>,
    /// Adaptive point diameter as a multiple of the points' spacing on screen.
    #[arg(long, default_value_t = DEFAULT_FILL)]
    pub fill: f32,
    /// The smallest adaptive point diameter, in pixels.
    #[arg(long, value_name = "PIXELS", default_value_t = DEFAULT_MIN_POINT_PX)]
    pub min_point_size: f32,
    /// The largest adaptive point diameter, in pixels.
    #[arg(long, value_name = "PIXELS", default_value_t = DEFAULT_MAX_POINT_PX)]
    pub max_point_size: f32,
    /// Turn off eye-dome lighting, the shading that shows depth.
    #[arg(long)]
    pub no_edl: bool,
    #[arg(long, default_value_t = EdlSettings::default().strength)]
    pub edl_strength: f32,
    #[arg(long, value_name = "PIXELS", default_value_t = EdlSettings::default().radius_px)]
    pub edl_radius: f32,
    /// The most points to draw.
    #[arg(long, default_value_t = LodSettings::default().point_budget)]
    pub point_budget: u64,
    /// Load detail until points are at most this many pixels apart (or the
    /// point budget runs out). Lower is more detail. Adaptive sizes load no
    /// finer than 2 × --min-point-size / --fill.
    #[arg(long, value_name = "PIXELS", default_value_t = LodSettings::default().target_spacing_px)]
    pub target_spacing: f32,
    /// In an orthographic view, draw a grid behind the points, as the
    /// viewer does: light lines every --grid-minor metres and slightly
    /// stronger ones every --grid-major metres, on whole multiples of those
    /// in the file's coordinates. Facing the camera in a level or top view,
    /// flat at the target's height in a tilted one. Lines too close together
    /// to see fade out.
    #[arg(long)]
    pub grid: bool,
    #[arg(long, value_name = "METRES", default_value_t = grid::DEFAULT_MINOR)]
    pub grid_minor: f32,
    #[arg(long, value_name = "METRES", default_value_t = grid::DEFAULT_MAJOR)]
    pub grid_major: f32,
    /// How strongly the grid's lines are drawn: 1 is the viewer's default.
    #[arg(long, default_value_t = grid::DEFAULT_STRENGTH)]
    pub grid_strength: f32,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ViewArg {
    Top,
    Bottom,
    Front,
    Back,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ProjectionArg {
    Perspective,
    Orthographic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PointSizeArg {
    Adaptive,
    Fixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ColorArg {
    Rgb,
    Height,
    Classification,
    Dimension,
    Difference,
}

impl From<ViewArg> for ViewPreset {
    fn from(view: ViewArg) -> Self {
        match view {
            ViewArg::Top => Self::Top,
            ViewArg::Bottom => Self::Bottom,
            ViewArg::Front => Self::Front,
            ViewArg::Back => Self::Back,
            ViewArg::Left => Self::Left,
            ViewArg::Right => Self::Right,
        }
    }
}

impl From<Projection> for ProjectionArg {
    fn from(projection: Projection) -> Self {
        match projection {
            Projection::Perspective => Self::Perspective,
            Projection::Orthographic => Self::Orthographic,
        }
    }
}

impl From<ProjectionArg> for Projection {
    fn from(projection: ProjectionArg) -> Self {
        match projection {
            ProjectionArg::Perspective => Self::Perspective,
            ProjectionArg::Orthographic => Self::Orthographic,
        }
    }
}

impl CameraArgs {
    /// These exact settings for `camera`, with its target given in the
    /// coordinates of a file whose octree centre is `origin`.
    pub fn from_camera(camera: &OrbitCamera, origin: [f64; 3]) -> Self {
        let local = camera.target.to_array();
        Self {
            view: None,
            target: Some(std::array::from_fn(|i| f64::from(local[i]) + origin[i])),
            distance: Some(camera.distance),
            yaw: Some(camera.yaw.to_degrees()),
            pitch: Some(camera.pitch.to_degrees()),
            projection: Some(camera.projection().into()),
            fov: Some(camera.fov_y.to_degrees()),
        }
    }

    /// The camera these describe, for a cloud with these local `bounds`
    /// whose octree centre is `origin`.
    pub fn camera(&self, (min, max): (glam::Vec3, glam::Vec3), origin: [f64; 3]) -> OrbitCamera {
        let mut camera = OrbitCamera::default();
        // First, so the default distance fits the cloud in this view.
        if let Some(fov) = self.fov {
            camera.fov_y = fov.clamp(0.1, 179.0).to_radians();
        }
        // Also sets the clip planes to fit the cloud, which nothing else here does.
        camera.frame_bounds(min, max);
        if let Some(view) = self.view {
            camera.set_view(view.into());
        }
        if let Some(target) = self.target {
            camera.target = glam::Vec3::from_array(crate::cloud::to_local(target, origin));
        }
        if let Some(distance) = self.distance {
            camera.distance = distance.max(1e-3);
        }
        if let Some(yaw) = self.yaw {
            camera.yaw = yaw.to_radians();
        }
        if let Some(pitch) = self.pitch {
            camera.pitch = pitch.clamp(-90.0, 90.0).to_radians();
        }
        if let Some(projection) = self.projection {
            camera.set_projection(projection.into());
        }
        camera
    }
}

/// The fixed point size when --point-size isn't given.
const DEFAULT_FIXED_POINT_PX: f32 = 2.0;

impl StyleArgs {
    /// The point size mode these ask for: --point-size alone means fixed.
    pub fn size_mode(&self) -> PointSizeArg {
        self.point_size_mode.unwrap_or(match self.point_size {
            Some(_) => PointSizeArg::Fixed,
            None => PointSizeArg::Adaptive,
        })
    }

    /// The level of detail to load: in adaptive mode, no finer than points
    /// can be drawn.
    pub fn lod(&self) -> LodSettings {
        let lod = LodSettings {
            point_budget: self.point_budget,
            target_spacing_px: self.target_spacing,
        };
        match self.size_mode() {
            PointSizeArg::Fixed => lod,
            PointSizeArg::Adaptive => lod.no_finer_than(AdaptiveSize::finest_useful_spacing_px(
                self.fill,
                self.min_point_size,
            )),
        }
    }

    fn adaptive_size(&self) -> Option<AdaptiveSize> {
        (self.size_mode() == PointSizeArg::Adaptive).then(|| AdaptiveSize {
            fill: self.fill,
            min_px: self.min_point_size,
            max_px: self.max_point_size,
            target_spacing_px: self.lod().target_spacing_px,
        })
    }

    /// How to colour a cloud with or without RGB (in 16 bits or 8), and
    /// with or without the dimension coloured by.
    fn point_color(&self, has_rgb: bool, rgb_is_16_bit: bool, has_dimension: bool) -> PointColor {
        match self.color {
            ColorArg::Rgb if has_rgb => PointColor::rgb(rgb_is_16_bit),
            ColorArg::Classification => PointColor::Classification,
            ColorArg::Dimension if has_dimension => PointColor::Dimension,
            ColorArg::Dimension => PointColor::Missing,
            _ => PointColor::Height,
        }
    }

    /// The point style for clouds coloured `color`, drawn at `height`, by
    /// `dimension` if given. `comparing` says whether there are two clouds
    /// to colour by difference. `origin` is the first cloud's, which the
    /// grid's lines are placed in the coordinates of.
    fn point_style(
        &self,
        color: PerCloud<PointColor>,
        height: PerCloud<HeightKind>,
        comparing: bool,
        dimension: Option<DimensionStyle>,
        origin: [f64; 3],
    ) -> PointStyle {
        // The same as the viewer's default theme, so a copied command
        // renders what was on screen.
        let theme = Theme::default();
        PointStyle {
            size_px: self.point_size.unwrap_or(DEFAULT_FIXED_POINT_PX),
            adaptive: self.adaptive_size(),
            color,
            height,
            edl: (!self.no_edl).then_some(EdlSettings {
                strength: self.edl_strength,
                radius_px: self.edl_radius,
            }),
            clip: None,
            background: theme.viewport_background(),
            difference: (comparing && self.color == ColorArg::Difference).then(|| {
                DifferenceStyle {
                    tolerance_px: self.difference_tolerance.max(0.0),
                    depth_tolerance: self.difference_depth,
                    colors: theme.difference_colors(),
                }
            }),
            classes: self.classes(),
            dimension,
            grid: self.grid.then(|| {
                let [minor_color, major_color] = theme.grid_colors();
                GridStyle {
                    minor: self.grid_minor,
                    major: self.grid_major,
                    minor_color,
                    major_color,
                    strength: self.grid_strength,
                    origin,
                }
            }),
            // Read from the files, once they're open: see `find_filters`.
            filters: Vec::new(),
            // Given once the clouds are open.
            clouds: PerCloud::both(LayerId(0)),
        }
    }

    /// The classes to draw: all but --hide-class when colouring by
    /// classification, and every class otherwise, as in the viewer.
    fn classes(&self) -> ClassMask {
        match self.color {
            ColorArg::Classification => ClassMask::hiding(self.hide_class.iter().copied()),
            _ => ClassMask::ALL,
        }
    }
}

impl RenderArgs {
    /// A `copcat render` command that renders the same image.
    pub fn command_line(&self) -> String {
        let quote = |text: &str| format!("\"{text}\"");
        let mut parts = vec!["copcat render".to_owned()];
        parts.extend(self.source.as_deref().map(quote));
        if let Some(compare) = &self.compare {
            parts.push(format!("--compare {}", quote(compare)));
        }
        for raster in &self.raster {
            parts.push(format!("--raster {}", quote(raster)));
        }
        parts.extend([
            format!("-o {}", quote(&self.output.to_string_lossy())),
            format!("--width {} --height {}", self.width, self.height),
        ]);
        let camera = &self.camera;
        if let Some(view) = camera.view {
            parts.push(format!("--view {}", value_name(view)));
        }
        if let Some([x, y, z]) = camera.target {
            parts.push(format!("--target {x:.3},{y:.3},{z:.3}"));
        }
        if let Some(distance) = camera.distance {
            parts.push(format!("--distance {distance:.3}"));
        }
        // `=` so a negative angle isn't read as a flag.
        if let Some(yaw) = camera.yaw {
            parts.push(format!("--yaw={yaw:.2}"));
        }
        if let Some(pitch) = camera.pitch {
            parts.push(format!("--pitch={pitch:.2}"));
        }
        if let Some(projection) = camera.projection {
            parts.push(format!("--projection {}", value_name(projection)));
        }
        if let Some(fov) = camera.fov {
            parts.push(format!("--fov {fov:.4}"));
        }
        let heights = &self.heights;
        for (flag, setting) in [("--elevation", &heights.elevation), ("--hag", &heights.hag)] {
            if *setting != SourceSetting::Auto {
                parts.push(format!("{flag} {}", quote(&setting.to_string())));
            }
        }
        let style = &self.style;
        if let Some(z) = style.z {
            parts.push(format!("--z {}", value_name(z)));
        }
        parts.push(format!("--color {}", value_name(style.color)));
        if style.color == ColorArg::Difference {
            parts.push(format!(
                "--difference-tolerance {:.2}",
                style.difference_tolerance
            ));
            if let Some(depth) = style.difference_depth {
                parts.push(format!("--difference-depth {depth:.3}"));
            }
        }
        if style.color == ColorArg::Classification && !style.hide_class.is_empty() {
            let classes: Vec<String> = style.hide_class.iter().map(u8::to_string).collect();
            parts.push(format!("--hide-class {}", classes.join(",")));
        }
        for filter in &style.filter {
            parts.push(format!("--filter {}", quote(filter)));
        }
        if style.color == ColorArg::Dimension {
            if let Some(dimension) = &style.dimension {
                parts.push(format!("--dimension {}", quote(dimension)));
            }
            if let Some([min, max]) = style.dimension_range {
                // `=` so a negative minimum isn't read as a flag.
                parts.push(format!("--dimension-range={min},{max}"));
            }
        }
        let mode = style.size_mode();
        parts.push(format!("--point-size-mode {}", value_name(mode)));
        match mode {
            PointSizeArg::Fixed => parts.push(format!(
                "--point-size {:.2}",
                style.point_size.unwrap_or(DEFAULT_FIXED_POINT_PX)
            )),
            PointSizeArg::Adaptive => parts.push(format!(
                "--fill {:.2} --min-point-size {:.2} --max-point-size {:.2}",
                style.fill, style.min_point_size, style.max_point_size
            )),
        }
        if style.no_edl {
            parts.push("--no-edl".to_owned());
        } else {
            parts.push(format!(
                "--edl-strength {:.2} --edl-radius {:.2}",
                style.edl_strength, style.edl_radius
            ));
        }
        parts.push(format!(
            "--point-budget {} --target-spacing {:.2}",
            style.point_budget, style.target_spacing
        ));
        if style.grid {
            // Spacings as briefly as they read back: 0.25, not 0.250.
            parts.push(format!(
                "--grid --grid-minor {} --grid-major {} --grid-strength {:.2}",
                style.grid_minor, style.grid_major, style.grid_strength
            ));
        }
        parts.join(" ")
    }
}

/// The name clap parses `value` from.
fn value_name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .expect("no variants are skipped")
        .get_name()
        .to_owned()
}

/// Two numbers, `MIN,MAX`.
fn parse_range(text: &str) -> Result<[f64; 2], String> {
    let expected = "expected two numbers like 0,4000";
    let values: Vec<f64> = text
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{e}: {expected}"))?;
    let range: [f64; 2] = values.try_into().map_err(|_| expected.to_owned())?;
    if range.iter().all(|value| value.is_finite()) && range[0] != range[1] {
        Ok(range)
    } else {
        Err(format!("{expected}, different and finite"))
    }
}

fn parse_xyz(text: &str) -> Result<[f64; 3], String> {
    let values: Vec<f64> = text
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{e}: expected three numbers like 512000.5,5403000,120"))?;
    values
        .try_into()
        .map_err(|_| "expected three numbers like 512000.5,5403000,120".to_owned())
}

impl RenderArgs {
    /// Problems with the arguments that clap can't see.
    fn check(&self) -> Result<(), String> {
        if self.style.color == ColorArg::Difference && self.compare.is_none() {
            return Err(
                "--color difference needs a second cloud to compare with: add --compare <SOURCE>"
                    .to_owned(),
            );
        }
        let style = &self.style;
        if style.filter.len() > MAX_FILTERS {
            return Err(format!(
                "at most {MAX_FILTERS} --filter options apply at once, not {}",
                style.filter.len()
            ));
        }
        for text in &style.filter {
            filter::split(text)?;
        }
        if style.grid
            && !(style.grid_minor > 0.0 && style.grid_major > 0.0 && style.grid_strength >= 0.0)
        {
            return Err(
                "--grid-minor and --grid-major must be more than 0, and --grid-strength 0 or more"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// Opens `args.source` (and `args.compare`, in its coordinates), loads the
/// nodes its view needs at full detail, and saves the image. Blocks until
/// it's written.
pub fn render(args: &RenderArgs) -> Result<(), String> {
    args.check()?;
    let size = [args.width, args.height];
    let (device, queue) = shared_device()?;
    let mut renderer = PointRenderer::headless(device, queue);
    let max = renderer.max_image_size();
    if size.iter().any(|&side| side == 0 || side > max) {
        return Err(format!("width and height must be 1 to {max} on this GPU"));
    }
    let mut rasters = open_rasters(&args.raster, &mut renderer)?;
    let Some(source) = &args.source else {
        return render_rasters(args, renderer, rasters);
    };

    // The loader wakes egui on news; a context with no window ignores that.
    let loader = Loader::spawn(
        source.clone(),
        args.heights.clone(),
        egui::Context::default(),
    );
    let mut a = CloudLoader::open(loader, LayerId(0))?;
    let height = args.style.z.unwrap_or_else(|| a.info.default_height());
    if a.info.heights[height].is_none() {
        return Err(format!("the file has no {}", height.label().to_lowercase()));
    }
    let mut b = match &args.compare {
        Some(source) => {
            let loader = Loader::spawn_in_frame(
                source.clone(),
                args.heights.clone(),
                egui::Context::default(),
                a.info.origin,
            );
            Some(CloudLoader::open(loader, LayerId(1))?)
        }
        None => None,
    };
    let clouds: Vec<&mut CloudLoader> = std::iter::once(&mut a).chain(b.as_mut()).collect();
    let dimension = match args.style.color {
        ColorArg::Dimension => Some(find_dimension(args.style.dimension.as_deref(), &clouds)?),
        _ => None,
    };
    let filters = find_filters(&args.style.filter, &clouds)?;
    decode(dimension.as_ref(), &filters, clouds);
    a.show(height, &mut renderer)?;
    if let Some(b) = &mut b {
        // As the viewer does: B at A's height if it has it.
        let height = if b.info.heights[height].is_some() {
            height
        } else {
            b.info.default_height()
        };
        b.show(height, &mut renderer)?;
    }

    let camera = args.camera.camera(a.octree.bounds(), a.info.origin);
    let view = lod::View::new(&camera, size);
    let clouds: Vec<&mut CloudLoader> = std::iter::once(&mut a).chain(b.as_mut()).collect();
    let lod = args.style.lod().shared_by(clouds.len());
    let mut ids = Vec::new();
    let mut points = 0;
    for cloud in clouds {
        let selection = cloud.load_view(&view, &lod, &mut renderer)?;
        if cloud.failed > 0 {
            eprintln!(
                "copcat: {} nodes failed to load, so the image is missing their points",
                cloud.failed
            );
        }
        ids.extend(selection.keys.iter().map(|key| NodeId::new(cloud.id, *key)));
        points += selection.points;
    }
    let bounds: Vec<(glam::Vec3, glam::Vec3)> = std::iter::once(&a)
        .chain(b.as_ref())
        .map(|cloud| cloud.octree.bounds())
        .collect();
    let z_min = bounds
        .iter()
        .map(|(min, _)| min.z)
        .fold(f32::INFINITY, f32::min);
    let z_max = bounds
        .iter()
        .map(|(_, max)| max.z)
        .fold(f32::NEG_INFINITY, f32::max);
    renderer.set_z_range([z_min, z_max]);
    let dimension = dimension.map(|dimension| {
        let range = args.style.dimension_range.unwrap_or_else(|| {
            let values = std::iter::once(&a)
                .chain(b.as_ref())
                .flat_map(|cloud| cloud.samples.values())
                .collect();
            dimensions::estimate_range(values).map_or([0.0, 1.0], |values| values.auto)
        });
        // To a thousandth of the range: the values are f32s, so more digits
        // would be noise.
        let span = (range[1] - range[0]).abs().max(1e-9);
        let decimals = (3 - span.log10().floor() as i32).max(0) as usize;
        eprintln!(
            "Colouring by {} from {:.decimals$} to {:.decimals$}",
            dimension.label(),
            range[0],
            range[1]
        );
        DimensionStyle { dimension, range }
    });

    let a_color = a.point_color(&args.style);
    let style = PointStyle {
        filters,
        clouds: PerCloud {
            a: a.id,
            b: b.as_ref().map_or(a.id, |b| b.id),
        },
        ..args.style.point_style(
            PerCloud {
                a: a_color,
                b: b.as_ref().map_or(a_color, |b| b.point_color(&args.style)),
            },
            PerCloud {
                a: a.height,
                b: b.as_ref().map_or(a.height, |b| b.height),
            },
            b.is_some(),
            dimension,
            a.info.origin,
        )
    };
    let origin = a.info.origin;
    // Everything's loaded, so the loader threads can stop.
    drop((a, b));
    let mut viewport = renderer.create_viewport();
    let flat_z = default_sheet_z(Some(z_min), origin);
    load_raster_view(
        &mut renderer,
        &mut viewport,
        &mut rasters,
        origin,
        flat_z,
        &camera,
        size,
    );
    let image = renderer.capture(&mut viewport, size, &camera, &style, &ids)?;
    write_png(&args.output, &image)?;
    println!(
        "Saved {} ({} × {}, {} points)",
        args.output.display(),
        image.width,
        image.height,
        format_count(points)
    );
    Ok(())
}

/// The renderer's ids for `render`'s rasters start here, clear of the
/// clouds'.
const FIRST_RASTER_ID: u32 = 100;

/// One raster for `render`: open, with workers reading its tiles.
struct RasterLoad {
    id: LayerId,
    source: String,
    raster: Arc<Raster>,
    kind: RasterKind,
    loader: TileLoader,
    /// Tiles that couldn't be read, not asked for again.
    failed: HashSet<TileKey>,
}

/// Opens each of `sources` and loads its coarsest level, which says how
/// high its heights go and is what's drawn where finer tiles fail.
fn open_rasters(
    sources: &[String],
    renderer: &mut PointRenderer,
) -> Result<Vec<RasterLoad>, String> {
    let mut rasters = Vec::new();
    for (i, source) in sources.iter().enumerate() {
        let raster = Raster::open(source).map_err(|e| format!("couldn't open {source}: {e}"))?;
        let raster = Arc::new(raster);
        let kind = RasterKind::of(raster.info());
        let mut load = RasterLoad {
            id: LayerId(FIRST_RASTER_ID + i as u32),
            source: source.clone(),
            loader: TileLoader::spawn(raster.clone(), kind, || {}),
            raster,
            kind,
            failed: HashSet::new(),
        };
        let levels = &load.raster.info().levels;
        let coarsest = levels.len().saturating_sub(1);
        let tiles = levels.get(coarsest).map_or_else(Vec::new, |level| {
            (0..level.tiles_down())
                .flat_map(|ty| {
                    (0..level.tiles_across()).map(move |tx| TileKey::new(coarsest, tx, ty))
                })
                .collect()
        });
        load.load(tiles, renderer);
        rasters.push(load);
    }
    Ok(rasters)
}

impl RasterLoad {
    /// How it's drawn in the frame at `origin`: heights as a surface, an
    /// image flat at `flat_z`, as the viewer draws a raster by default.
    fn draw(&self, origin: [f64; 3], flat_z: f32) -> RasterLayerDraw<'_> {
        RasterLayerDraw {
            id: self.id,
            info: self.raster.info(),
            kind: self.kind,
            origin,
            sheet: match self.kind {
                RasterKind::Heights => Sheet::Surface,
                RasterKind::Image => Sheet::Flat(flat_z),
            },
            opacity: 1.0,
        }
    }

    /// Loads `keys` (but those that failed before) and waits for each.
    fn load(&mut self, keys: Vec<TileKey>, renderer: &mut PointRenderer) {
        let keys: Vec<TileKey> = keys
            .into_iter()
            .filter(|key| !self.failed.contains(key))
            .collect();
        if keys.is_empty() {
            return;
        }
        self.loader.want(keys);
        while let Some(tile) = self.loader.recv() {
            match tile.result {
                Ok(data) => renderer.insert_raster_tile(self.id, tile.key, &data),
                Err(error) => {
                    eprintln!("copcat: raster tile {:?} failed to load: {error}", tile.key);
                    self.failed.insert(tile.key);
                }
            }
        }
    }

    /// The box it's drawn in, relative to `origin`: its ground, and its
    /// heights' range or `flat_z`.
    fn local_box(&self, origin: [f64; 3], flat_z: f32, renderer: &PointRenderer) -> (Vec3, Vec3) {
        let b = self.raster.info().bounds;
        let local = |[x, y]: [f64; 2]| [(x - origin[0]) as f32, (y - origin[1]) as f32];
        let ([x0, y0], [x1, y1]) = (local(b.min), local(b.max));
        let (z0, z1) =
            renderer
                .raster_height_range(self.id)
                .map_or((flat_z, flat_z), |(low, high)| {
                    let base = origin[2] as f32;
                    (low - base, high - base)
                });
        (Vec3::new(x0, y0, z0), Vec3::new(x1, y1, z1))
    }
}

/// Loads the tiles `camera`'s view of `rasters` needs, choosing them for
/// `viewport` again until none is missing (heights that load can move a
/// surface, and so which tiles it needs).
fn load_raster_view(
    renderer: &mut PointRenderer,
    viewport: &mut Viewport,
    rasters: &mut [RasterLoad],
    origin: [f64; 3],
    flat_z: f32,
    camera: &OrbitCamera,
    size: [u32; 2],
) {
    loop {
        let wants = {
            let draws: Vec<RasterLayerDraw<'_>> = rasters
                .iter()
                .map(|raster| raster.draw(origin, flat_z))
                .collect();
            renderer.prepare_rasters(viewport, &draws, camera, size, None)
        };
        let mut loaded_any = false;
        for (id, missing) in wants.missing {
            let Some(raster) = rasters.iter_mut().find(|raster| raster.id == id) else {
                continue;
            };
            let missing: Vec<TileKey> = missing
                .into_iter()
                .filter(|key| !raster.failed.contains(key))
                .collect();
            if missing.is_empty() {
                continue;
            }
            eprintln!(
                "Loading {} tiles of {}",
                missing.len(),
                file_name(&raster.source)
            );
            raster.load(missing, renderer);
            loaded_any = true;
        }
        if !loaded_any {
            return;
        }
    }
}

/// Renders `rasters` with no cloud, in a frame at the first one's centre:
/// from straight above unless the camera options say otherwise.
fn render_rasters(
    args: &RenderArgs,
    mut renderer: PointRenderer,
    mut rasters: Vec<RasterLoad>,
) -> Result<(), String> {
    let size = [args.width, args.height];
    let first = rasters
        .first()
        .ok_or("nothing to render: give a cloud or --raster")?;
    let b = first.raster.info().bounds;
    let origin = [
        (b.min[0] + b.max[0]) / 2.0,
        (b.min[1] + b.max[1]) / 2.0,
        0.0,
    ];
    let flat_z = default_sheet_z(None, origin);
    let bounds = rasters
        .iter()
        .map(|raster| raster.local_box(origin, flat_z, &renderer))
        .reduce(|(a0, a1), (b0, b1)| (a0.min(b0), a1.max(b1)))
        .expect("there's a raster");
    renderer.set_z_range([bounds.0.z, bounds.1.z]);
    let mut camera = args.camera.camera(bounds, origin);
    let cam = &args.camera;
    if cam.view.is_none() && cam.yaw.is_none() && cam.pitch.is_none() && cam.projection.is_none() {
        camera.set_view(ViewPreset::Top);
    }
    let mut viewport = renderer.create_viewport();
    load_raster_view(
        &mut renderer,
        &mut viewport,
        &mut rasters,
        origin,
        flat_z,
        &camera,
        size,
    );
    let style = PointStyle {
        edl: None,
        ..args.style.point_style(
            PerCloud::both(PointColor::Height),
            PerCloud::both(HeightKind::Elevation),
            false,
            None,
            origin,
        )
    };
    drop(rasters);
    let image = renderer.capture(&mut viewport, size, &camera, &style, &[])?;
    write_png(&args.output, &image)?;
    println!(
        "Saved {} ({} × {}, rasters only)",
        args.output.display(),
        image.width,
        image.height
    );
    Ok(())
}

/// The dimensions any of `clouds` can be coloured by, the first's first.
fn colourable(clouds: &[&mut CloudLoader]) -> Vec<ScalarDimension> {
    let mut available: Vec<ScalarDimension> = Vec::new();
    for dimension in clouds.iter().flat_map(|cloud| &cloud.info.dimensions) {
        if !available.contains(dimension) {
            available.push(dimension.clone());
        }
    }
    available
}

/// Finds the dimension `name` (intensity if `None`) in `clouds`. Errors if
/// none has it.
fn find_dimension(
    name: Option<&str>,
    clouds: &[&mut CloudLoader],
) -> Result<ScalarDimension, String> {
    let available = colourable(clouds);
    match name {
        Some(name) => dimensions::find(name, &available),
        None => dimensions::effective(None, &available)
            .ok_or_else(|| "the file has no dimensions to colour by".to_owned()),
    }
}

/// Reads each of `texts` (see [`filter::parse`]) as a filter of a dimension
/// one of `clouds` has. Errors if none has it.
fn find_filters(texts: &[String], clouds: &[&mut CloudLoader]) -> Result<Vec<PointFilter>, String> {
    let available = filter::filterable(&colourable(clouds));
    let filters = texts
        .iter()
        .map(|text| filter::parse(text, &available))
        .collect::<Result<Vec<_>, _>>()?;
    for filter in &filters {
        eprintln!("Drawing only points where {filter}");
    }
    Ok(filters)
}

/// Asks each of `clouds` to decode `dimension` if it has it, and those of
/// the dimensions `filters` test that it has, warning about what it doesn't
/// have: it's drawn grey while colouring by `dimension`, and not filtered by
/// the others.
fn decode(
    dimension: Option<&ScalarDimension>,
    filters: &[PointFilter],
    clouds: Vec<&mut CloudLoader>,
) {
    let filtered_by = filter::decoded_dimensions(filters);
    for cloud in clouds {
        let name = file_name(&cloud.info.source);
        let has = dimension.filter(|dimension| cloud.info.dimensions.contains(dimension));
        match (dimension, has) {
            (_, Some(dimension)) => cloud.samples.sample(Some(dimension)),
            (Some(dimension), None) => eprintln!(
                "copcat: {name} has no {}, so it's drawn grey",
                dimension.label()
            ),
            (None, None) => {}
        }
        let filterable = filter::filterable(&cloud.info.dimensions);
        let (filters, missing): (Vec<FilterDimension>, Vec<FilterDimension>) = filtered_by
            .iter()
            .cloned()
            .partition(|dimension| filterable.contains(dimension));
        for dimension in missing {
            eprintln!("copcat: {name} has no {dimension}, so it isn't filtered by it");
        }
        cloud.loader.decode(Decode {
            dimension: has.cloned(),
            filters,
        });
    }
}

/// One cloud for `render`: its loader, and the nodes it has put on the GPU,
/// waiting for each batch.
struct CloudLoader {
    loader: Loader,
    /// What the renderer keeps its nodes by.
    id: LayerId,
    info: CloudInfo,
    octree: Octree,
    /// The height it's drawn at.
    height: HeightKind,
    /// Nodes loaded or failed, so they're not asked for again.
    done: HashSet<VoxelKey>,
    failed: usize,
    rgb_is_16_bit: bool,
    /// Values of the dimension coloured by, if it has it.
    samples: DimensionSamples,
}

impl CloudLoader {
    /// Waits for `loader` to open its cloud, to draw as `id`.
    fn open(loader: Loader, id: LayerId) -> Result<Self, String> {
        let OpenedCloud { info, octree } = match loader.recv() {
            Some(Event::Opened(opened)) => *opened,
            Some(Event::Failed(error)) => return Err(error.to_string()),
            Some(_) => return Err("the loader sent nodes before opening the file".to_owned()),
            None => return Err("the loader thread crashed".to_owned()),
        };
        let height = info.default_height();
        Ok(Self {
            loader,
            id,
            info,
            octree,
            height,
            done: HashSet::new(),
            failed: 0,
            rgb_is_16_bit: false,
            samples: DimensionSamples::default(),
        })
    }

    /// Draws the cloud at `height`, which it must have, and gives the
    /// renderer its octree.
    fn show(&mut self, height: HeightKind, renderer: &mut PointRenderer) -> Result<(), String> {
        self.height = height;
        if self.info.heights[height] != Some(HeightSource::Z) {
            // Node bounds come from the heights of nodes loaded so far, so
            // start with the root to know where the cloud is.
            self.octree.show_heights(Some(height));
            self.load(&[VoxelKey::ROOT], renderer)?;
        }
        renderer.set_octree_shape(self.id, self.octree.shape());
        Ok(())
    }

    /// Loads every node `view` needs with `lod`, and returns them.
    fn load_view(
        &mut self,
        view: &lod::View,
        lod: &LodSettings,
        renderer: &mut PointRenderer,
    ) -> Result<lod::Selection, String> {
        // Loading nodes can refine the bounds of their children (when the
        // height isn't Z), which can change the selection, so select again
        // until every node it picks is loaded.
        loop {
            let selection = lod::select_nodes(&self.octree, view, lod);
            let missing: Vec<VoxelKey> = selection
                .keys
                .iter()
                .filter(|key| !self.done.contains(key))
                .copied()
                .collect();
            if missing.is_empty() {
                return Ok(selection);
            }
            eprintln!(
                "Loading {} nodes ({} points selected)",
                missing.len(),
                format_count(selection.points)
            );
            self.load(&missing, renderer)?;
        }
    }

    /// How `style` colours this cloud.
    fn point_color(&self, style: &StyleArgs) -> PointColor {
        // Sampled only if it has the dimension coloured by.
        let has_dimension = self.samples.dimension().is_some();
        style.point_color(self.info.has_rgb, self.rgb_is_16_bit, has_dimension)
    }

    /// Loads `keys` and waits until each has loaded or failed.
    fn load(&mut self, keys: &[VoxelKey], renderer: &mut PointRenderer) -> Result<(), String> {
        self.loader.want(keys.to_vec());
        let mut waiting: HashSet<VoxelKey> = keys.iter().copied().collect();
        while !waiting.is_empty() {
            match self.loader.recv() {
                Some(Event::Node { key, result }) => {
                    waiting.remove(&key);
                    self.done.insert(key);
                    match result {
                        Ok(node) => {
                            let colors = node.colors.as_deref();
                            self.rgb_is_16_bit |= colors.is_some_and(uses_16_bit_color);
                            renderer.insert_node(NodeId::new(self.id, key), &node);
                            if let Some(scalar) = &node.scalar {
                                self.samples.record(key, scalar);
                            }
                            self.octree.record_node_heights(key, &node.points);
                        }
                        Err(error) => {
                            self.failed += 1;
                            eprintln!("copcat: node {key:?} failed to load: {error}");
                        }
                    }
                }
                Some(Event::Fetching(_) | Event::Opened(_)) => {}
                Some(Event::Failed(error)) => return Err(error.to_string()),
                None => return Err("the loader thread crashed".to_owned()),
            }
        }
        Ok(())
    }
}

/// The device every [`render`] in this process draws with, made by the first.
///
/// One device, not one per call: renders on several threads at once (the
/// tests) each making and dropping their own wgpu instance and device
/// deadlock in NVIDIA's Vulkan and OpenGL driver and crash WARP. See
/// docs/known-issues.md.
fn shared_device() -> Result<(wgpu::Device, wgpu::Queue), String> {
    static DEVICE: OnceLock<Result<(wgpu::Device, wgpu::Queue), String>> = OnceLock::new();
    DEVICE.get_or_init(create_device).clone()
}

/// A GPU device with no window, allowing images as big as the GPU can draw.
///
/// `WGPU_ADAPTER_NAME` picks the first adapter whose name contains it (any
/// case), so tests can render on a software rasterizer such as WARP
/// ("Microsoft Basic Render Driver") or lavapipe ("llvmpipe").
fn create_device() -> Result<(wgpu::Device, wgpu::Queue), String> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = match std::env::var("WGPU_ADAPTER_NAME") {
        Ok(wanted) => {
            let wanted = wanted.to_lowercase();
            let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
            adapters
                .into_iter()
                .find(|adapter| adapter.get_info().name.to_lowercase().contains(&wanted))
                .ok_or_else(|| format!("couldn't find a GPU named like {wanted:?}"))?
        }
        Err(_) => pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| format!("couldn't find a GPU: {e}"))?,
    };
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("copcat render"),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .map_err(|e| format!("couldn't start the GPU: {e}"))
}

/// Saves `image` as an 8-bit RGB PNG. The renderer's alpha is always opaque,
/// so it's dropped.
pub fn write_png(path: &Path, image: &Image) -> Result<(), String> {
    let error = |e: &dyn std::fmt::Display| format!("couldn't write {}: {e}", path.display());
    let file = File::create(path).map_err(|e| error(&e))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let rgb: Vec<u8> = image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect();
    let mut writer = encoder.write_header().map_err(|e| error(&e))?;
    writer.write_image_data(&rgb).map_err(|e| error(&e))?;
    writer.finish().map_err(|e| error(&e))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        render: RenderArgs,
    }

    #[test]
    fn command_line_should_parse_back_to_the_same_camera() {
        let args = RenderArgs {
            source: Some("C:\\data\\site 1.copc.laz".to_owned()),
            compare: Some("https://example.com/site 1 (2026).copc.laz".to_owned()),
            raster: vec![
                "C:\\data\\ortho 1.tif".to_owned(),
                "https://example.com/dsm.tif".to_owned(),
            ],
            output: PathBuf::from("out.png"),
            width: 800,
            height: 600,
            camera: CameraArgs {
                view: None,
                target: Some([512_000.25, -5_403_000.5, 120.0]),
                distance: Some(42.5),
                yaw: Some(-90.0),
                pitch: Some(-12.5),
                projection: Some(ProjectionArg::Orthographic),
                fov: Some(22.5),
            },
            style: StyleArgs {
                color: ColorArg::Difference,
                dimension: Some("Confidence".to_owned()),
                dimension_range: Some([-0.5, 1.0]),
                filter: vec![
                    "Point confidence >= -0.5".to_owned(),
                    "class != 7".to_owned(),
                ],
                difference_tolerance: 3.5,
                difference_depth: Some(0.25),
                hide_class: vec![7, 18],
                z: Some(HeightKind::AboveGround),
                point_size_mode: Some(PointSizeArg::Adaptive),
                point_size: Some(3.0),
                fill: 1.25,
                min_point_size: 1.5,
                max_point_size: 12.0,
                no_edl: true,
                edl_strength: 1.0,
                edl_radius: 1.4,
                point_budget: 1_000_000,
                target_spacing: 1.5,
                grid: true,
                grid_minor: 0.25,
                grid_major: 5.0,
                grid_strength: 1.5,
            },
            heights: HeightSettings {
                elevation: SourceSetting::From(HeightSource::Extra("Z orig".to_owned())),
                hag: SourceSetting::From(HeightSource::Z),
            },
        };
        let line = args.command_line();
        // A shell would strip the quotes; split on them the same way.
        let words = line
            .split('"')
            .enumerate()
            .flat_map(|(i, part)| {
                if i % 2 == 1 {
                    vec![part.to_owned()]
                } else {
                    part.split_whitespace().map(str::to_owned).collect()
                }
            })
            .skip(2); // "copcat", "render"
        let parsed = Cli::try_parse_from(std::iter::once("copcat".to_owned()).chain(words))
            .unwrap()
            .render;

        assert_eq!(parsed.source, args.source);
        assert_eq!(parsed.compare, args.compare);
        assert_eq!(parsed.raster, args.raster);
        assert_eq!(parsed.style.difference_tolerance, 3.5);
        assert_eq!(parsed.style.difference_depth, Some(0.25));
        assert_eq!(parsed.camera.target, args.camera.target);
        assert_eq!(parsed.camera.pitch, Some(-12.5));
        assert_eq!(parsed.camera.fov, Some(22.5));
        assert_eq!(parsed.camera.projection, Some(ProjectionArg::Orthographic));
        assert!(parsed.style.no_edl && parsed.style.color == ColorArg::Difference);
        assert_eq!(parsed.style.z, Some(HeightKind::AboveGround));
        assert_eq!(parsed.style.size_mode(), PointSizeArg::Adaptive);
        assert_eq!(
            (
                parsed.style.fill,
                parsed.style.min_point_size,
                parsed.style.max_point_size
            ),
            (1.25, 1.5, 12.0)
        );
        assert_eq!(parsed.style.lod(), args.style.lod());
        assert_eq!(parsed.style.filter, args.style.filter);
        assert_eq!(parsed.heights, args.heights);
        assert!(parsed.style.grid);
        assert_eq!(
            (
                parsed.style.grid_minor,
                parsed.style.grid_major,
                parsed.style.grid_strength
            ),
            (0.25, 5.0, 1.5)
        );
    }

    #[test]
    fn the_grid_should_be_off_unless_asked_for() {
        let style = parse(&[]);
        assert!(!style.grid);
        let colors = PerCloud::both(PointColor::Height);
        let heights = PerCloud::both(HeightKind::Elevation);
        assert_eq!(
            style
                .point_style(colors, heights, false, None, [0.0; 3])
                .grid,
            None
        );
        let argv = ["copcat", "in.copc.laz", "-o", "out.png"];
        let line = Cli::try_parse_from(argv).unwrap().render.command_line();
        assert!(!line.contains("--grid"), "{line}");

        let origin = [500_000.0, 5_400_000.0, 100.0];
        let on = parse(&["--grid", "--grid-major", "20"]);
        let grid = on
            .point_style(colors, heights, false, None, origin)
            .grid
            .expect("a grid");
        assert_eq!((grid.minor, grid.major, grid.strength), (1.0, 20.0, 1.0));
        assert_eq!(grid.origin, origin);
        assert_eq!(
            [grid.minor_color, grid.major_color],
            Theme::default().grid_colors()
        );
    }

    #[test]
    fn grid_spacings_should_be_positive() {
        let argv = ["copcat", "in.copc.laz", "-o", "out.png", "--grid"];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        assert_eq!(args.check(), Ok(()));
        args.style.grid_minor = 0.0;
        assert!(args.check().unwrap_err().contains("--grid-minor"));
        // Without --grid they aren't used.
        args.style.grid = false;
        assert_eq!(args.check(), Ok(()));
    }

    fn parse(flags: &[&str]) -> StyleArgs {
        let argv = ["copcat", "in.copc.laz", "-o", "out.png"];
        Cli::try_parse_from(argv.iter().chain(flags))
            .unwrap()
            .render
            .style
    }

    #[test]
    fn size_mode_should_default_to_adaptive_unless_a_point_size_is_given() {
        assert_eq!(parse(&[]).size_mode(), PointSizeArg::Adaptive);
        // Commands written before adaptive sizes keep their fixed size.
        assert_eq!(
            parse(&["--point-size", "3"]).size_mode(),
            PointSizeArg::Fixed
        );
        let explicit = parse(&["--point-size", "3", "--point-size-mode", "adaptive"]);
        assert_eq!(explicit.size_mode(), PointSizeArg::Adaptive);
    }

    #[test]
    fn lod_should_load_no_finer_than_adaptive_points_can_show() {
        // 2 × 3 px / 1.5 = 4 px: closer than that, points would be drawn
        // bigger than their spacing.
        let flags = ["--min-point-size", "3", "--target-spacing", "2"];
        assert_eq!(parse(&flags).lod().target_spacing_px, 4.0);
        let fixed = [&flags[..], &["--point-size-mode", "fixed"]].concat();
        assert_eq!(parse(&fixed).lod().target_spacing_px, 2.0);
    }

    #[test]
    fn command_line_should_leave_out_difference_flags_for_other_colourings() {
        let argv = ["copcat", "in.copc.laz", "-o", "out.png"];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        args.style.difference_depth = Some(0.5);
        let line = args.command_line();
        assert!(!line.contains("--difference"), "{line}");
        assert!(!line.contains("--compare"), "{line}");
    }

    #[test]
    fn difference_should_need_a_second_cloud() {
        let argv = [
            "copcat",
            "in.copc.laz",
            "-o",
            "out.png",
            "--color",
            "difference",
        ];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        let error = args.check().unwrap_err();
        assert!(error.contains("--compare"), "{error}");
        args.compare = Some("other.copc.laz".to_owned());
        assert_eq!(args.check(), Ok(()));
    }

    #[test]
    fn point_style_should_colour_by_difference_only_when_comparing() {
        let style = parse(&["--color", "difference", "--difference-tolerance", "3"]);
        let colors = PerCloud::both(PointColor::Height);
        let heights = PerCloud::both(HeightKind::Elevation);
        let comparing = style
            .point_style(colors, heights, true, None, [0.0; 3])
            .difference;
        assert_eq!(
            comparing.map(|difference| difference.tolerance_px),
            Some(3.0)
        );
        assert_eq!(
            comparing.and_then(|difference| difference.depth_tolerance),
            None
        );
        assert_eq!(
            style
                .point_style(colors, heights, false, None, [0.0; 3])
                .difference,
            None
        );
        let height = parse(&["--color", "height"]);
        assert_eq!(
            height
                .point_style(colors, heights, true, None, [0.0; 3])
                .difference,
            None
        );
    }

    #[test]
    fn hide_class_should_hide_classes_only_when_colouring_by_class() {
        let colors = PerCloud::both(PointColor::Classification);
        let heights = PerCloud::both(HeightKind::Elevation);
        let class = parse(&[
            "--color",
            "classification",
            "--hide-class",
            "2,7",
            "--hide-class",
            "18",
        ]);
        assert_eq!(class.hide_class, [2, 7, 18]);
        assert_eq!(
            class
                .point_style(colors, heights, false, None, [0.0; 3])
                .classes,
            ClassMask::hiding([2, 7, 18])
        );
        let rgb = parse(&["--color", "rgb", "--hide-class", "2"]);
        assert_eq!(
            rgb.point_style(colors, heights, false, None, [0.0; 3])
                .classes,
            ClassMask::ALL
        );
    }

    #[test]
    fn command_line_should_round_trip_hidden_classes_when_colouring_by_class() {
        let argv = [
            "copcat",
            "in.copc.laz",
            "-o",
            "out.png",
            "--color",
            "classification",
        ];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        assert!(!args.command_line().contains("--hide-class"));
        args.style.hide_class = vec![2, 18];
        let line = args.command_line();
        assert!(line.contains("--hide-class 2,18"), "{line}");
        let words = line.replace('"', "");
        let parsed = Cli::try_parse_from(words.split_whitespace().skip(1))
            .unwrap()
            .render;
        assert_eq!(parsed.style.hide_class, [2, 18]);
        args.style.color = ColorArg::Height;
        assert!(!args.command_line().contains("--hide-class"));
    }

    #[test]
    fn command_line_should_round_trip_the_dimension_and_its_range() {
        let argv = [
            "copcat",
            "in.copc.laz",
            "-o",
            "out.png",
            "--color",
            "dimension",
        ];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        assert!(!args.command_line().contains("--dimension"));
        args.style.dimension = Some("Point confidence".to_owned());
        args.style.dimension_range = Some([-0.25, 1.5]);
        let line = args.command_line();
        assert!(
            line.contains("--color dimension --dimension \"Point confidence\"")
                && line.contains("--dimension-range=-0.25,1.5"),
            "{line}"
        );
        // A shell would strip the quotes; split on them the same way.
        let words = line
            .split('"')
            .enumerate()
            .flat_map(|(i, part)| {
                if i % 2 == 1 {
                    vec![part.to_owned()]
                } else {
                    part.split_whitespace().map(str::to_owned).collect()
                }
            })
            .skip(1);
        let parsed = Cli::try_parse_from(words).unwrap().render;
        assert_eq!(parsed.style.color, ColorArg::Dimension);
        assert_eq!(parsed.style.dimension.as_deref(), Some("Point confidence"));
        assert_eq!(parsed.style.dimension_range, Some([-0.25, 1.5]));
        args.style.color = ColorArg::Height;
        assert!(!args.command_line().contains("--dimension"));
    }

    #[test]
    fn dimension_range_should_need_two_different_numbers() {
        assert_eq!(parse_range("0,4000"), Ok([0.0, 4000.0]));
        assert_eq!(parse_range("-1.5, 2"), Ok([-1.5, 2.0]));
        for bad in ["1", "1,2,3", "a,b", "3,3", "0,inf"] {
            assert!(parse_range(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn point_color_should_grey_a_cloud_without_the_dimension() {
        let style = parse(&["--color", "dimension"]);
        assert_eq!(style.point_color(true, false, true), PointColor::Dimension);
        assert_eq!(style.point_color(true, false, false), PointColor::Missing);
        let rgb = parse(&["--color", "rgb", "--dimension", "intensity"]);
        assert_eq!(rgb.point_color(false, false, true), PointColor::Height);
    }

    #[test]
    fn filters_should_be_checked_before_opening_the_file() {
        let argv = ["copcat", "in.copc.laz", "-o", "out.png"];
        let mut args = Cli::try_parse_from(argv).unwrap().render;
        assert!(!args.command_line().contains("--filter"));
        args.style.filter = vec!["confidence > -1".to_owned()];
        assert_eq!(args.check(), Ok(()));
        assert!(args.command_line().contains("--filter \"confidence > -1\""));
        args.style.filter.push("confidence ~ 1".to_owned());
        assert!(args.check().unwrap_err().contains("confidence ~ 1"));
        args.style.filter = vec!["classification != 7".to_owned(); MAX_FILTERS + 1];
        assert!(args.check().unwrap_err().contains("at most 4"));
        // Repeated, and with a negative number.
        let style = parse(&["--filter", "intensity >= 100", "--filter", "scan-angle<-5"]);
        assert_eq!(style.filter, ["intensity >= 100", "scan-angle<-5"]);
    }

    #[test]
    fn a_raster_alone_should_need_no_cloud() {
        let argv = ["copcat", "--raster", "ortho.tif", "-o", "out.png"];
        let args = Cli::try_parse_from(argv).unwrap().render;
        assert_eq!(args.source, None);
        assert_eq!(args.raster, ["ortho.tif"]);
        let line = args.command_line();
        assert!(
            line.starts_with("copcat render --raster \"ortho.tif\""),
            "{line}"
        );
        // Neither a cloud nor a raster.
        assert!(Cli::try_parse_from(["copcat", "-o", "out.png"]).is_err());
        // Nothing to compare a raster with.
        let compare = [
            "copcat",
            "--raster",
            "a.tif",
            "--compare",
            "b.copc.laz",
            "-o",
            "o.png",
        ];
        assert!(Cli::try_parse_from(compare).is_err());
    }

    #[test]
    fn parse_xyz_should_reject_two_numbers() {
        assert!(parse_xyz("1,2").is_err());
    }

    /// The fixture loaded for a top view of `size` pixels (orthographic,
    /// framed on its bounds), with the nodes it draws; `None` (after
    /// printing SKIPPED) without a GPU, unless one is required.
    fn top_view_of_fixture(
        size: [u32; 2],
    ) -> Option<(PointRenderer, OrbitCamera, Vec<NodeId>, [f64; 3])> {
        let (device, queue) = match shared_device() {
            Ok(device) => device,
            Err(error) => {
                let required = std::env::var("COPCAT_REQUIRE_GPU").is_ok_and(|v| !v.is_empty());
                assert!(!required, "COPCAT_REQUIRE_GPU is set: {error}");
                println!("SKIPPED: {error}");
                return None;
            }
        };
        let mut renderer = PointRenderer::headless(device, queue);
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/fixture.copc.laz");
        let loader = Loader::spawn(
            source.to_owned(),
            HeightSettings::default(),
            egui::Context::default(),
        );
        let mut cloud = CloudLoader::open(loader, crate::cloud::LayerId(0)).unwrap();
        cloud.show(HeightKind::Elevation, &mut renderer).unwrap();
        let (min, max) = cloud.octree.bounds();
        renderer.set_z_range([min.z, max.z]);
        let mut camera = OrbitCamera::default();
        camera.frame_bounds(min, max);
        camera.set_view(ViewPreset::Top);
        let view = lod::View::new(&camera, size);
        let selection = cloud
            .load_view(&view, &LodSettings::default(), &mut renderer)
            .unwrap();
        let ids = selection
            .keys
            .iter()
            .map(|key| NodeId::new(crate::cloud::LayerId(0), *key))
            .collect();
        Some((renderer, camera, ids, cloud.info.origin))
    }

    /// The pixel `world` (east, north) is at in a top view of `size`.
    fn pixel_of(
        camera: &OrbitCamera,
        size: [u32; 2],
        origin: [f64; 3],
        world: [f64; 2],
    ) -> [u32; 2] {
        let local = glam::Vec3::new(
            (world[0] - origin[0]) as f32,
            (world[1] - origin[1]) as f32,
            0.0,
        );
        let ndc = camera
            .view_projection(size[0] as f32 / size[1] as f32)
            .project_point3(local);
        [
            ((ndc.x + 1.0) * 0.5 * size[0] as f32) as u32,
            ((1.0 - ndc.y) * 0.5 * size[1] as f32) as u32,
        ]
    }

    #[test]
    fn picking_should_find_the_point_drawn_at_a_pixel_but_not_hidden_ones() {
        let size = [320, 200];
        let Some((mut renderer, camera, ids, origin)) = top_view_of_fixture(size) else {
            return;
        };
        let pick = |renderer: &mut PointRenderer, style: &PointStyle, pixel| {
            let mut viewport = renderer.create_viewport();
            viewport.request_pick(Some(pixel));
            renderer
                .capture(&mut viewport, size, &camera, style, &ids)
                .unwrap();
            renderer.finish_picking(&mut viewport);
            assert!(!viewport.is_picking());
            viewport.pick().cloned().expect("an answer")
        };
        let by_class = |hidden: &[&str]| {
            let mut flags = vec!["--color", "classification"];
            for class in hidden {
                flags.extend(["--hide-class", class]);
            }
            let style = parse(&flags);
            style.point_style(
                PerCloud::both(PointColor::Classification),
                PerCloud::both(HeightKind::Elevation),
                false,
                None,
                origin,
            )
        };

        // On the building's roof, seen from above: a roof point (class 6),
        // high up, whose values come back with it.
        let roof = pixel_of(&camera, size, origin, [500_026.0, 5_400_040.0]);
        let shown = pick(&mut renderer, &by_class(&[]), roof);
        assert_eq!(shown.pixel, roof);
        let hit = shown.hit.expect("the roof is drawn there");
        let point = hit.point.clone().expect("its values");
        assert_eq!(point.class, 6);
        assert!(point.color.is_some(), "the fixture has RGB");
        // Looking straight down, the pixel is on the point's disc, at its
        // height, within its radius (about a metre a pixel here) of it.
        assert!((hit.surface.z - point.position.z).abs() < 0.01, "{hit:?}");
        assert!(hit.surface.truncate().distance(point.position.truncate()) < 3.0);
        let world = crate::pick::to_world(point.position, origin);
        assert!((world[0] - 500_026.0).abs() < 3.0 && (world[1] - 5_400_040.0).abs() < 3.0);

        // With buildings hidden, the ground under the roof, lower down.
        let hidden = pick(&mut renderer, &by_class(&["6"]), roof);
        let ground = hidden.hit.expect("the ground under the roof is drawn");
        let ground_point = ground.point.expect("its values");
        assert_eq!(ground_point.class, 2);
        assert!(ground_point.position.z < point.position.z - 2.0);

        // Past the cloud's edge, nothing.
        let outside = pick(&mut renderer, &by_class(&[]), [0, 0]);
        assert_eq!(outside.hit, None);
    }
}
