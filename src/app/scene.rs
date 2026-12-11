//! Drawing the 3D views: what each needs for a frame, the space it takes up,
//! and Explore mode's view of the whole cloud.

use eframe::egui;

use crate::camera::OrbitCamera;
use crate::classification::ClassMask;
use crate::cloud::{LayerId, PerCloud};
use crate::difference::DifferenceStyle;
use crate::filter::PointFilter;
use crate::gizmo;
use crate::grid::GridStyle;
use crate::heights::HeightKind;
use crate::lod;
use crate::renderer::{
    AdaptiveSize, DimensionStyle, EdlSettings, PointColor, PointRenderer, PointStyle, Viewport,
};
use crate::subcloud::{Footprint, Subcloud};
use crate::theme::Theme;

use super::camera_input::camera_controls;
use super::clouds::{Clouds, CloudsMut};
use super::commands::Command;
use super::hover;
use super::measure_tool::{MeasureTool, MeasureView};
use super::rasters;
use super::session::Views;
use super::settings::{
    DiagnosticsSettings, GridSettings, MapStyleSettings, PointSizeMode, ViewSettings,
};
use super::subcloud_tool::SubcloudTool;
use super::survey::Survey;
use super::survey_overlay;
use super::tool_strip::{StripTools, tool_strip};

/// Gap between the 3D view's edges and the gizmo, in logical pixels.
pub(crate) const OVERLAY_MARGIN: f32 = 10.0;

/// Where each image is rendered.
pub(crate) struct Viewports {
    /// The 3D view, in either mode.
    pub(crate) main: Viewport,
    /// The subcloud map.
    pub(crate) map: Viewport,
}

/// What every 3D view needs from the app, borrowed for one frame.
pub(crate) struct Scene<'a> {
    pub(crate) renderer: &'a mut PointRenderer,
    pub(crate) viewports: &'a mut Viewports,
    /// The open clouds, and which are shown. Every view draws the ones shown.
    pub(crate) clouds: CloudsMut<'a>,
    pub(crate) settings: &'a ViewSettings,
    /// How the subcloud map draws its points.
    pub(crate) map_style: &'a MapStyleSettings,
    pub(crate) diagnostics: &'a DiagnosticsSettings,
    /// The view of the image being saved, if any, whose nodes load too.
    pub(crate) export_view: Option<&'a lod::View>,
    /// Width / height of the image Save image will make, when it isn't the
    /// view's own. The view frames it.
    pub(crate) image_aspect: Option<f32>,
    pub(crate) theme: &'a Theme,
    /// The survey points drawn over the view, whose selection a click
    /// changes.
    pub(crate) survey: &'a mut Survey,
    /// The dimension being coloured by and its range, if any.
    pub(crate) dimension: Option<&'a DimensionStyle>,
}

/// Point style from the settings, colouring by `dimension` if given. Sizes
/// are set in logical pixels, so they're scaled to physical pixels like the
/// render target.
pub(crate) fn point_style(
    settings: &ViewSettings,
    clouds: Clouds<'_>,
    dimension: Option<&DimensionStyle>,
    pixels_per_point: f32,
    clip: Option<Footprint>,
    theme: &Theme,
) -> PointStyle {
    let adaptive = &settings.adaptive_size;
    PointStyle {
        size_px: settings.point_size * pixels_per_point,
        adaptive: (settings.point_size_mode == PointSizeMode::Adaptive).then(|| AdaptiveSize {
            fill: adaptive.fill,
            min_px: adaptive.min_px * pixels_per_point,
            max_px: adaptive.max_px * pixels_per_point,
            target_spacing_px: settings.lod_for_view(pixels_per_point).target_spacing_px,
        }),
        color: clouds.point_colors(settings.color_mode, dimension.map(|style| &style.dimension)),
        height: clouds.heights(),
        edl: settings.edl_enabled.then_some(EdlSettings {
            radius_px: settings.edl.radius_px * pixels_per_point,
            ..settings.edl
        }),
        clip,
        background: theme.viewport_background(),
        difference: clouds.difference(settings, pixels_per_point, theme),
        classes: settings.class_filter(),
        dimension: dimension.cloned(),
        grid: grid_style(&settings.grid, clouds, theme),
        filters: settings.filters.clone(),
        clouds: clouds.drawn_ids(),
    }
}

/// The grid `settings` ask for, in `theme`'s colours, on whole metres of the
/// primary cloud's coordinates (which both clouds are drawn in); `None` if
/// it's off.
fn grid_style(settings: &GridSettings, clouds: Clouds<'_>, theme: &Theme) -> Option<GridStyle> {
    let [minor_color, major_color] = theme.grid_colors();
    settings.enabled.then_some(GridStyle {
        minor: settings.minor,
        major: settings.major,
        minor_color,
        major_color,
        strength: settings.strength,
        origin: clouds.a.info.origin,
    })
}

/// How the subcloud map colours its points: as the 3D view does.
pub(crate) struct MapColors {
    pub(crate) color: PerCloud<PointColor>,
    pub(crate) height: PerCloud<HeightKind>,
    pub(crate) difference: Option<DifferenceStyle>,
    pub(crate) classes: ClassMask,
    pub(crate) dimension: Option<DimensionStyle>,
    pub(crate) filters: Vec<PointFilter>,
    /// The clouds drawn as A and B.
    pub(crate) clouds: PerCloud<LayerId>,
}

/// Point style for the subcloud map: its own size and shading from `map`,
/// whatever the 3D view's are, coloured like the 3D view (`colors`: by
/// `color`, or `difference` if set, drawing the same `classes` and only the
/// points that pass the same `filters`). Nothing is
/// clipped: the map shows the whole cloud around the subcloud.
pub(crate) fn map_point_style(
    map: &MapStyleSettings,
    colors: MapColors,
    pixels_per_point: f32,
    theme: &Theme,
) -> PointStyle {
    let MapColors {
        color,
        height,
        difference,
        classes,
        dimension,
        filters,
        clouds,
    } = colors;
    PointStyle {
        size_px: map.point_size * pixels_per_point,
        // Always a fixed size: the map is a small overview.
        adaptive: None,
        color,
        height,
        edl: map.edl_enabled.then_some(EdlSettings {
            radius_px: map.edl.radius_px * pixels_per_point,
            ..map.edl
        }),
        clip: None,
        background: theme.viewport_background(),
        difference,
        classes,
        dimension,
        // A small overview with the subcloud drawn over it: no grid.
        grid: None,
        filters,
        clouds,
    }
}

impl Scene<'_> {
    /// The subcloud map's point style (see [`map_point_style`]).
    pub(crate) fn map_style(&self, pixels_per_point: f32) -> PointStyle {
        let clouds = self.clouds.as_ref();
        let colors = MapColors {
            color: clouds.point_colors(
                self.settings.color_mode,
                self.dimension.map(|style| &style.dimension),
            ),
            height: clouds.heights(),
            difference: clouds.difference(self.settings, pixels_per_point, self.theme),
            classes: self.settings.class_filter(),
            dimension: self.dimension.cloned(),
            filters: self.settings.filters.clone(),
            clouds: clouds.drawn_ids(),
        };
        map_point_style(self.map_style, colors, pixels_per_point, self.theme)
    }

    pub(crate) fn style(&self, pixels_per_point: f32, clip: Option<Footprint>) -> PointStyle {
        point_style(
            self.settings,
            self.clouds.as_ref(),
            self.dimension,
            pixels_per_point,
            clip,
            self.theme,
        )
    }

    /// Draws the shown clouds' selected nodes (and debug bounds, and survey
    /// points the clouds may hide) into the main viewport.
    pub(crate) fn render_main(
        &mut self,
        area: &ViewArea,
        camera: &OrbitCamera,
        clip: Option<Footprint>,
    ) -> egui::TextureId {
        survey_overlay::prepare(self, area, camera, clip.as_ref());
        let clouds = self.clouds.as_ref();
        let lines = if self.diagnostics.show_bounds {
            clouds.bounds_lines(self.renderer, self.diagnostics.show_loaded_bounds)
        } else {
            Vec::new()
        };
        let visible = clouds.ids(|session| &session.selection.keys);
        let style = self.style(area.pixels_per_point, clip);
        let (origin, low) = (clouds.a.info.origin, clouds.bounds().0.z);
        rasters::prepare_view(
            self.renderer,
            &mut self.viewports.main,
            self.clouds.layers,
            origin,
            rasters::default_sheet_z(Some(low), origin),
            camera,
            area.size_px,
            clip,
        );
        self.renderer.render(
            &mut self.viewports.main,
            area.size_px,
            camera,
            &style,
            &visible,
            &lines,
        )
    }

    /// Draws the shown clouds' map nodes into the map's viewport, with
    /// `camera` looking down from above.
    pub(crate) fn render_map(
        &mut self,
        size_px: [u32; 2],
        camera: &OrbitCamera,
        pixels_per_point: f32,
    ) -> egui::TextureId {
        let style = self.map_style(pixels_per_point);
        let visible = self
            .clouds
            .as_ref()
            .ids(|session| &session.map_selection.keys);
        self.renderer.render(
            &mut self.viewports.map,
            size_px,
            camera,
            &style,
            &visible,
            &[],
        )
    }
}

/// The space a 3D view takes up this frame.
pub(crate) struct ViewArea {
    pub(crate) rect: egui::Rect,
    pub(crate) response: egui::Response,
    /// Render at physical pixel resolution so points stay crisp on high-DPI screens.
    pub(crate) size_px: [u32; 2],
    pub(crate) pixels_per_point: f32,
    /// The bottom layer, reserved for the 3D image. It can only be rendered
    /// once the gizmo has had its say about the camera, but has to be
    /// painted under the gizmo.
    pub(crate) image_slot: egui::layers::ShapeIdx,
    /// Above the image and below the gizmo: the Save image frame.
    pub(crate) frame_slot: egui::layers::ShapeIdx,
    /// Above the frame and below the gizmo: the survey points' markers.
    pub(crate) overlay_slot: egui::layers::ShapeIdx,
}

impl ViewArea {
    pub(crate) fn allocate(ui: &mut egui::Ui) -> Self {
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        // Named for screen readers and UI tests.
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, "3D view"));
        let pixels_per_point = ui.ctx().pixels_per_point();
        Self {
            rect,
            response,
            size_px: [rect.width(), rect.height()]
                .map(|side| (side * pixels_per_point).round() as u32),
            pixels_per_point,
            image_slot: ui.painter().add(egui::Shape::Noop),
            frame_slot: ui.painter().add(egui::Shape::Noop),
            overlay_slot: ui.painter().add(egui::Shape::Noop),
        }
    }

    /// Paints the 3D image with a panel's rounded corners, and if
    /// `image_aspect` is given, darkens what's outside an image of that shape.
    pub(crate) fn paint(
        &self,
        ui: &egui::Ui,
        texture_id: egui::TextureId,
        image_aspect: Option<f32>,
        theme: &Theme,
    ) {
        let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let painter = ui.painter();
        let image = egui::epaint::RectShape::filled(
            self.rect,
            theme.shape.panel_radius,
            egui::Color32::WHITE,
        )
        .with_texture(texture_id, full_uv);
        painter.set(self.image_slot, image);
        let Some(aspect) = image_aspect else { return };
        let view = self.rect;
        let frame = image_frame(view, aspect);
        let shade = egui::Color32::from_black_alpha(179);
        // Two of these are empty: the frame touches either the sides or the
        // top and bottom.
        let outside = [
            egui::Rect::from_x_y_ranges(view.x_range(), view.top()..=frame.top()),
            egui::Rect::from_x_y_ranges(view.x_range(), frame.bottom()..=view.bottom()),
            egui::Rect::from_x_y_ranges(view.left()..=frame.left(), frame.y_range()),
            egui::Rect::from_x_y_ranges(frame.right()..=view.right(), frame.y_range()),
        ];
        let mut shapes: Vec<egui::Shape> = outside
            .into_iter()
            .map(|rect| egui::Shape::rect_filled(rect, 0.0, shade))
            .collect();
        shapes.push(egui::Shape::rect_stroke(
            frame,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(96)),
            egui::StrokeKind::Inside,
        ));
        painter.set(self.frame_slot, egui::Shape::Vec(shapes));
    }
}

/// Explore mode: the whole cloud in one 3D view, with the survey points and
/// the subcloud tools floating over it. With a tool picked, dragging draws a subcloud instead
/// of orbiting; returns it once the drag ends. The tools' buttons push
/// their commands to `commands`.
pub(crate) fn explore_view(
    ui: &mut egui::Ui,
    scene: &mut Scene<'_>,
    camera: &mut OrbitCamera,
    tool: &mut SubcloudTool,
    measure: &mut MeasureTool,
    commands: &mut Vec<Command>,
) -> Option<Subcloud> {
    let area = ViewArea::allocate(ui);
    let drawing = tool.is_active();
    let drawn = tool.interact(ui, &area, camera, scene.clouds.as_ref().ground());
    let picked = scene.viewports.main.pick();
    let input = camera_controls(ui, &area.response, camera, !drawing, picked);
    // While measuring, a double-click finishes a measurement.
    if input.reset && !measure.is_on() {
        let (min, max) = scene.clouds.as_ref().bounds();
        camera.frame_bounds(min, max);
    }
    // A touchpad pinch zooms like scrolling. (So does Ctrl+scroll, which
    // egui reports the same way.)
    match input.under_pointer {
        Some(point) => camera.zoom_towards(point, input.pinch_px),
        None => camera.zoom(input.pinch_px),
    }
    show_gizmo(ui, area.rect, camera, scene);
    hover::request_pick(ui, &area, &mut scene.viewports.main);
    let origin = scene.clouds.as_ref().a.info.origin;
    measure.interact(ui, &measure_view(&area, camera, scene, origin));
    let measuring = measure.is_on();

    let view = lod::View::new(camera, area.size_px);
    let views = Views {
        main: &view,
        map: None,
        export: scene.export_view,
    };
    let lod = scene.settings.lod_for_view(area.pixels_per_point);
    scene.clouds.update(scene.renderer, views, &lod);
    let texture_id = scene.render_main(&area, camera, None);
    area.paint(ui, texture_id, scene.image_aspect, scene.theme);
    let on_marker = survey_overlay::show(ui, &area, camera, scene, None, !drawing && !measuring);
    tool.paint(ui, &area, camera, scene.theme);
    measure.paint(ui, &measure_view(&area, camera, scene, origin), scene.theme);
    let tools = StripTools {
        subcloud_tools: true,
        picked: tool.picked(),
        measuring,
    };
    tool_strip(ui, scene.theme, area.rect, tools, commands);
    // Not while drawing a subcloud or measuring, whose tools show where the
    // pointer is.
    hover::show_card(ui, &area, camera, scene, on_marker || drawing || measuring);
    drawn
}

/// What the measure tool needs of the 3D view in `area`, seen by `camera`.
pub(crate) fn measure_view<'a>(
    area: &'a ViewArea,
    camera: &'a OrbitCamera,
    scene: &'a Scene<'_>,
    origin: [f64; 3],
) -> MeasureView<'a> {
    MeasureView {
        area,
        camera,
        viewport: &scene.viewports.main,
        origin,
    }
}

pub(crate) fn show_gizmo(
    ui: &mut egui::Ui,
    view_rect: egui::Rect,
    camera: &mut OrbitCamera,
    scene: &Scene<'_>,
) {
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            view_rect.right() - OVERLAY_MARGIN - gizmo::SIZE,
            view_rect.top() + OVERLAY_MARGIN,
        ),
        egui::Vec2::splat(gizmo::SIZE),
    );
    let colors = scene.theme.axis_colors();
    gizmo::show(ui, rect, camera, colors, scene.clouds.as_ref().a.info.crs);
}

/// The part of a view of `rect` that an image of `aspect` (width / height)
/// shows, centred: the biggest rectangle of that shape that fits.
pub(crate) fn image_frame(rect: egui::Rect, aspect: f32) -> egui::Rect {
    let size = if aspect > rect.aspect_ratio() {
        egui::vec2(rect.width(), rect.width() / aspect)
    } else {
        egui::vec2(rect.height() * aspect, rect.height())
    };
    egui::Rect::from_center_size(rect.center(), size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::settings::Settings;

    /// The map's style for `settings`, as the app builds it.
    fn map_style(settings: &Settings) -> PointStyle {
        let colors = MapColors {
            color: PerCloud::both(PointColor::Classification),
            height: PerCloud::both(HeightKind::Elevation),
            difference: None,
            classes: ClassMask::ALL,
            dimension: None,
            filters: Vec::new(),
            clouds: PerCloud::both(LayerId(0)),
        };
        map_point_style(&settings.map, colors, 2.0, &Theme::default())
    }

    #[test]
    fn map_style_should_ignore_the_3d_views_point_size_and_shading() {
        let before = Settings::default();
        let mut after = before.clone();
        after.view.point_size = 9.0;
        after.view.edl_enabled = !after.view.edl_enabled;
        after.view.edl.strength = 3.0;
        let (before, after) = (map_style(&before), map_style(&after));
        assert_eq!(before.size_px, after.size_px);
        assert_eq!(before.edl, after.edl);
    }

    #[test]
    fn map_style_should_use_the_map_settings_in_physical_pixels() {
        let settings = Settings::default();
        let style = map_style(&settings);
        assert_eq!(style.size_px, settings.map.point_size * 2.0);
        assert_eq!(style.clip, None);
    }

    #[test]
    fn image_frame_should_fill_the_width_for_a_wide_image() {
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let frame = image_frame(view, 2.0);
        assert_eq!(
            frame,
            egui::Rect::from_min_max(egui::pos2(0.0, 100.0), egui::pos2(800.0, 500.0))
        );
    }
}
