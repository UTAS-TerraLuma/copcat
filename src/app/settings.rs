//! What the user can tweak, as plain data with defaults, gathered in
//! [`Settings`]. Nothing here knows about egui or the open cloud, so it can
//! be saved and loaded as it is.
//!
//! [`LodSettings`] and [`EdlSettings`] are defined beside the code that uses
//! them (the command line shares them) and re-exported here.

use crate::classification::ClassMask;
use crate::dimensions::ScalarDimension;
use crate::filter::PointFilter;
use crate::grid;
pub(crate) use crate::lod::LodSettings;
use crate::renderer::AdaptiveSize;
pub(crate) use crate::renderer::EdlSettings;
use crate::renderer::{DEFAULT_FILL, DEFAULT_MAX_POINT_PX, DEFAULT_MIN_POINT_PX};

/// Every user setting the viewer has.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Settings {
    pub(crate) view: ViewSettings,
    pub(crate) map: MapStyleSettings,
    pub(crate) export: ExportSettings,
    pub(crate) diagnostics: DiagnosticsSettings,
}

/// How the points are drawn and how much detail is loaded.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ViewSettings {
    /// Size points by their spacing on screen, or all the same.
    pub(crate) point_size_mode: PointSizeMode,
    /// In Adaptive mode: how big points are drawn for their spacing.
    pub(crate) adaptive_size: AdaptiveSizeSettings,
    /// In Fixed mode: point diameter in logical pixels (scaled by the
    /// display's DPI when drawn).
    pub(crate) point_size: f32,
    /// Preferred colouring. RGB falls back to height for files without
    /// colour, and Difference without two clouds shown.
    pub(crate) color_mode: ColorMode,
    /// The classes drawn while colouring by classification; the rest are
    /// hidden. Kept while another colour mode draws every class. For this
    /// session only: not read from or saved to the settings files.
    pub(crate) shown_classes: ClassMask,
    /// The dimension to colour by while colouring by dimension; `None`, or
    /// one the clouds don't have, for intensity (see
    /// [`crate::dimensions::effective`]). For this session only.
    pub(crate) dimension: Option<ScalarDimension>,
    /// The values at the ends of the dimension's colour ramp, as set by
    /// hand; `None` to choose them from the values loaded. Reset when
    /// another dimension is chosen. For this session only.
    pub(crate) dimension_range: Option<[f64; 2]>,
    /// Only points that pass all of these are drawn, whatever the colour
    /// mode, in every view (see [`crate::renderer::PointStyle::filters`]).
    /// At most [`crate::filter::MAX_FILTERS`]. For this session only.
    pub(crate) filters: Vec<PointFilter>,
    /// How the Difference colouring matches the clouds' points.
    pub(crate) difference: DifferenceSettings,
    pub(crate) edl_enabled: bool,
    pub(crate) edl: EdlSettings,
    pub(crate) lod: LodSettings,
    /// The grid behind the points in orthographic views.
    pub(crate) grid: GridSettings,
    /// Show a card of the point under the pointer in the 3D view. For this
    /// session only.
    pub(crate) hover_info: bool,
}

impl Default for ViewSettings {
    fn default() -> Self {
        Self {
            point_size_mode: PointSizeMode::default(),
            adaptive_size: AdaptiveSizeSettings::default(),
            point_size: 2.0,
            color_mode: ColorMode::default(),
            shown_classes: ClassMask::ALL,
            dimension: None,
            dimension_range: None,
            filters: Vec::new(),
            difference: DifferenceSettings::default(),
            edl_enabled: true,
            edl: EdlSettings::default(),
            lod: LodSettings::default(),
            grid: GridSettings::default(),
            hover_info: true,
        }
    }
}

/// The grid drawn behind the points in orthographic views, as a scale
/// reference (see [`crate::grid`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GridSettings {
    pub(crate) enabled: bool,
    /// Metres between the light lines.
    pub(crate) minor: f32,
    /// Metres between the slightly stronger lines.
    pub(crate) major: f32,
    /// Multiplies how strongly both are drawn.
    pub(crate) strength: f32,
}

impl Default for GridSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            minor: grid::DEFAULT_MINOR,
            major: grid::DEFAULT_MAJOR,
            strength: grid::DEFAULT_STRENGTH,
        }
    }
}

impl ViewSettings {
    /// The classes to draw: [`Self::shown_classes`] while colouring by
    /// classification, and every class otherwise.
    pub(crate) fn class_filter(&self) -> ClassMask {
        if self.color_mode == ColorMode::Classification {
            self.shown_classes
        } else {
            ClassMask::ALL
        }
    }

    /// Colours by `dimension` from now on, choosing its range from its
    /// values unless it's the one already chosen.
    pub(crate) fn choose_dimension(&mut self, dimension: ScalarDimension) {
        if self.dimension.as_ref() != Some(&dimension) {
            self.dimension = Some(dimension);
            self.dimension_range = None;
        }
    }

    /// The level of detail to load for a view at `pixels_per_point`. In
    /// Adaptive mode, no finer than points can be drawn: the smallest size
    /// sets how close together they're worth loading.
    pub(crate) fn lod_for_view(&self, pixels_per_point: f32) -> LodSettings {
        match self.point_size_mode {
            PointSizeMode::Fixed => self.lod,
            PointSizeMode::Adaptive => {
                let size = &self.adaptive_size;
                self.lod
                    .no_finer_than(AdaptiveSize::finest_useful_spacing_px(
                        size.fill,
                        size.min_px * pixels_per_point,
                    ))
            }
        }
    }
}

/// How big points are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum PointSizeMode {
    /// By how far apart they are on screen, so the surface looks filled
    /// close up and far away.
    Adaptive,
    /// All the same size in pixels.
    #[default]
    Fixed,
}

impl PointSizeMode {
    pub(crate) const ALL: [Self; 2] = [Self::Fixed, Self::Adaptive];

    /// A short name, for the drop-down.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Adaptive => "Adaptive",
            Self::Fixed => "Fixed",
        }
    }
}

/// Adaptive point sizes, in logical pixels (scaled by the display's DPI
/// when drawn). See [`AdaptiveSize`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AdaptiveSizeSettings {
    /// Diameter as a multiple of the points' spacing on screen.
    pub(crate) fill: f32,
    pub(crate) min_px: f32,
    pub(crate) max_px: f32,
}

impl Default for AdaptiveSizeSettings {
    fn default() -> Self {
        Self {
            fill: DEFAULT_FILL,
            min_px: DEFAULT_MIN_POINT_PX,
            max_px: DEFAULT_MAX_POINT_PX,
        }
    }
}

/// How the Difference colouring decides that both clouds draw a point: see
/// [`crate::difference`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DifferenceSettings {
    /// How far apart on screen the clouds' points may be, in logical pixels
    /// (scaled by the display's DPI when drawn).
    pub(crate) tolerance_px: f32,
    /// Also require the points to be within `depth_tolerance` of each other
    /// along the view direction. On by default: without it, a point matches
    /// whatever the other cloud draws behind it, so a tree that's gone still
    /// counts as in both where the ground shows through.
    pub(crate) depth_enabled: bool,
    /// In metres. Kept while `depth_enabled` is off.
    pub(crate) depth_tolerance: f32,
}

impl Default for DifferenceSettings {
    fn default() -> Self {
        Self {
            tolerance_px: 2.0,
            depth_enabled: true,
            depth_tolerance: 0.5,
        }
    }
}

impl DifferenceSettings {
    /// The renderer's style at `pixels_per_point`, in `colors`.
    pub(crate) fn style(
        &self,
        pixels_per_point: f32,
        colors: crate::difference::DifferenceColors,
    ) -> crate::difference::DifferenceStyle {
        crate::difference::DifferenceStyle {
            tolerance_px: self.tolerance_px * pixels_per_point,
            depth_tolerance: self.depth_enabled.then_some(self.depth_tolerance),
            colors,
        }
    }
}

/// How points are drawn on the subcloud map: a small top-down overview, so
/// its own small points and light shading rather than the 3D view's. The
/// colouring follows the 3D view's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MapStyleSettings {
    /// Point diameter in logical pixels.
    pub(crate) point_size: f32,
    pub(crate) edl_enabled: bool,
    pub(crate) edl: EdlSettings,
}

impl Default for MapStyleSettings {
    fn default() -> Self {
        Self {
            point_size: 1.5,
            edl_enabled: true,
            // Enough to pick out roofs and tree crowns from above.
            edl: EdlSettings {
                strength: 0.5,
                radius_px: 1.0,
            },
        }
    }
}

/// How points are coloured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ColorMode {
    Height,
    /// The file's RGB, or height for files without colour.
    #[default]
    Rgb,
    /// By LAS classification.
    Classification,
    /// By the value of a dimension, such as intensity or an extra bytes
    /// dimension: [`ViewSettings::dimension`].
    Dimension,
    /// By whether both clouds draw a point there, or only one does, when
    /// comparing two clouds. Height otherwise.
    Difference,
}

impl ColorMode {
    pub(crate) const ALL: [Self; 5] = [
        Self::Height,
        Self::Rgb,
        Self::Classification,
        Self::Dimension,
        Self::Difference,
    ];

    /// A short name, for the drop-down.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Height => "Height",
            Self::Rgb => "RGB",
            Self::Classification => "Class",
            Self::Dimension => "Dimension",
            Self::Difference => "Difference",
        }
    }
}

/// The Save image section's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExportSettings {
    /// Keep `size` the same as the 3D view's. Otherwise the view shows a
    /// frame around what will be in the image.
    pub(crate) match_view: bool,
    /// Width and height in pixels.
    pub(crate) size: [u32; 2],
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            match_view: true,
            size: [1920, 1080],
        }
    }
}

/// The Diagnostics section, for seeing how streaming is going.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiagnosticsSettings {
    /// Show the Diagnostics section in the settings panel.
    pub(crate) visible: bool,
    /// Draw the octree cube of each node that's wanted or being downloaded.
    pub(crate) show_bounds: bool,
    /// Also draw the cubes of nodes that are already loaded.
    pub(crate) show_loaded_bounds: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_should_colour_by_rgb_with_eye_dome_lighting() {
        let view = Settings::default().view;
        assert_eq!(view.color_mode, ColorMode::Rgb);
        assert!(view.edl_enabled);
    }

    #[test]
    fn class_filter_should_hide_classes_only_while_colouring_by_class() {
        let mut view = ViewSettings {
            shown_classes: ClassMask::hiding([2]),
            ..ViewSettings::default()
        };
        for mode in ColorMode::ALL {
            view.color_mode = mode;
            let expected = if mode == ColorMode::Classification {
                ClassMask::hiding([2])
            } else {
                ClassMask::ALL
            };
            assert_eq!(view.class_filter(), expected, "{mode:?}");
        }
        assert_eq!(view.shown_classes, ClassMask::hiding([2]), "kept");
    }

    #[test]
    fn default_grid_should_be_on_with_metre_and_ten_metre_lines() {
        assert_eq!(
            Settings::default().view.grid,
            GridSettings {
                enabled: true,
                minor: 1.0,
                major: 10.0,
                strength: 1.0,
            }
        );
    }

    #[test]
    fn default_settings_should_hide_diagnostics() {
        assert_eq!(
            Settings::default().diagnostics,
            DiagnosticsSettings {
                visible: false,
                show_bounds: false,
                show_loaded_bounds: false,
            }
        );
    }

    #[test]
    fn default_export_should_match_the_view() {
        assert!(Settings::default().export.match_view);
    }

    #[test]
    fn default_settings_should_draw_points_at_a_fixed_size() {
        assert_eq!(
            Settings::default().view.point_size_mode,
            PointSizeMode::Fixed
        );
    }

    #[test]
    fn lod_for_view_should_load_no_finer_than_the_smallest_point_in_adaptive_mode() {
        let mut view = ViewSettings {
            point_size_mode: PointSizeMode::Adaptive,
            ..ViewSettings::default()
        };
        view.lod.target_spacing_px = 1.0;
        view.adaptive_size.min_px = 1.5;
        view.adaptive_size.fill = 1.5;
        // 2 × 1.5 logical px × 2 px per point / 1.5.
        assert_eq!(view.lod_for_view(2.0).target_spacing_px, 4.0);
        view.point_size_mode = PointSizeMode::Fixed;
        assert_eq!(view.lod_for_view(2.0), view.lod);
    }

    #[test]
    fn difference_style_should_scale_the_tolerance_and_drop_the_depth_when_off() {
        let mut difference = DifferenceSettings::default();
        let colors = crate::theme::Theme::default().difference_colors();
        let style = difference.style(2.0, colors);
        assert_eq!(style.tolerance_px, 4.0);
        assert_eq!(style.depth_tolerance, Some(0.5));
        difference.depth_enabled = false;
        assert_eq!(difference.style(1.0, colors).depth_tolerance, None);
    }

    #[test]
    fn choosing_another_dimension_should_go_back_to_an_automatic_range() {
        let mut view = ViewSettings::default();
        view.choose_dimension(ScalarDimension::INTENSITY);
        view.dimension_range = Some([0.0, 100.0]);
        // Choosing it again keeps the range set by hand.
        view.choose_dimension(ScalarDimension::INTENSITY);
        assert_eq!(view.dimension_range, Some([0.0, 100.0]));
        let confidence = ScalarDimension::Extra("Confidence".to_owned());
        view.choose_dimension(confidence.clone());
        assert_eq!(view.dimension, Some(confidence));
        assert_eq!(view.dimension_range, None);
    }

    #[test]
    fn color_mode_labels_should_be_unique() {
        let labels: std::collections::HashSet<_> =
            ColorMode::ALL.iter().map(|mode| mode.label()).collect();
        assert_eq!(labels.len(), ColorMode::ALL.len());
    }
}
