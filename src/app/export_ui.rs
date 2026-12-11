//! The Save image section: its settings, the image waiting for its detail to
//! load, writing the PNG, and Copy as command.

use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use eframe::egui;

use crate::camera::OrbitCamera;
use crate::dimensions::ScalarDimension;
use crate::export::{self, CameraArgs, ColorArg, PointSizeArg, RenderArgs, StyleArgs};
use crate::filter::{MAX_FILTERS, PointFilter};
use crate::heights::HeightSettings;
use crate::lod;
use crate::renderer::Viewport;
use crate::subcloud::Footprint;

use super::commands::{Command, Keymap};
use super::panels::{NumberField, prop_control, prop_row};
use super::rasters;
use super::scene::point_style;
use super::session::Session;
use super::settings::{ColorMode, ExportSettings, PointSizeMode, ViewSettings};
use super::{Mode, ViewerApp};

/// The image being saved. Its size is in [`ExportSettings`].
#[derive(Default)]
pub(crate) struct ImageExport {
    /// Waiting for the nodes it needs to load.
    pub(crate) job: Option<ExportJob>,
    /// Writing the PNG, which can take a few seconds for a big image, off the
    /// UI thread. Gives the path written.
    pub(crate) writing: Option<JoinHandle<Result<PathBuf, String>>>,
    /// What the last click did, to show under the buttons.
    pub(crate) status: Option<Result<String, String>>,
    /// The job's own viewport, which chooses the raster tiles it needs
    /// while it waits, and draws it. Dropped afterwards, so the big target
    /// doesn't stay in GPU memory.
    pub(crate) viewport: Option<Viewport>,
}

impl ImageExport {
    /// Waiting for detail, or writing the PNG: another can't start yet.
    pub(crate) fn is_busy(&self) -> bool {
        self.job.is_some() || self.writing.is_some()
    }
}

/// An image to render once the detail for it has loaded. The view is copied
/// when Save is clicked, so moving the camera meanwhile doesn't change it.
pub(crate) struct ExportJob {
    pub(crate) path: PathBuf,
    pub(crate) size: [u32; 2],
    pub(crate) camera: OrbitCamera,
    /// The subcloud's outline, in Subcloud mode.
    pub(crate) clip: Option<Footprint>,
    /// Scales point sizes as on screen, which sets them in logical pixels.
    pub(crate) pixels_per_point: f32,
}

impl ExportJob {
    pub(crate) fn view(&self) -> lod::View {
        let view = lod::View::new(&self.camera, self.size);
        match self.clip {
            Some(footprint) => view.clipped_to(footprint),
            None => view,
        }
    }
}

impl ViewerApp {
    /// Asks where to save the 3D view as a PNG, then waits for its detail to
    /// load. Blocks until the dialog closes, which is fine: nothing else can
    /// be clicked meanwhile anyway.
    pub(crate) fn save_image(&mut self, ctx: &egui::Context) {
        if self.layers.current_session().is_none() {
            return;
        }
        let path = rfd::FileDialog::new()
            .add_filter("PNG image", &["png"])
            .set_file_name("copcat.png")
            .save_file();
        let Some(mut path) = path else { return };
        if path.extension().is_none() {
            path.set_extension("png");
        }
        let size = self.settings.export.size;
        let view_size_px = self.view_size_px;
        let clip = self.clip();
        let camera = framed_camera(self.active_camera(), view_size_px, size);
        self.export.job = Some(ExportJob {
            path,
            size,
            camera,
            clip,
            pixels_per_point: ctx.pixels_per_point(),
        });
        self.export.status = None;
    }

    /// Copies a `copcat render` command for the 3D view to the clipboard.
    pub(crate) fn copy_render_command(&mut self, ctx: &egui::Context) {
        let size = self.settings.export.size;
        let view_size_px = self.view_size_px;
        let camera = framed_camera(self.active_camera(), view_size_px, size);
        let (Some(clouds), Some(current)) = (self.clouds(), self.layers.current_cloud()) else {
            return;
        };
        // Only what's on screen: B if it's shown with A.
        let compare = clouds.b.filter(|_| clouds.visible.b);
        let dimension = self.dimension.style.as_ref().map(|style| &style.dimension);
        // As the command draws them: its own way, whatever each one's
        // opacity, height or Draw flat.
        let rasters = self
            .layers
            .iter()
            .filter_map(|layer| layer.raster())
            .filter(|raster| raster.options.shown && raster.open().is_some())
            .map(|raster| raster.source.clone())
            .collect();
        let mut args = render_args(
            ShownClouds {
                session: clouds.a,
                compare,
            },
            &self.settings.view,
            dimension,
            &current.heights,
            &camera,
            size,
            ctx.pixels_per_point(),
        );
        args.raster = rasters;
        ctx.copy_text(args.command_line());
        self.export.status = Some(Ok("Copied a copcat render command".to_owned()));
    }

    /// Chooses the raster tiles the image being saved needs, in its own
    /// viewport, asking for those missing. Returns whether they've all
    /// loaded (or failed), or there's no image waiting.
    fn prepare_export_rasters(&mut self) -> bool {
        let Some(job) = &self.export.job else {
            self.export.viewport = None;
            return true;
        };
        let (Some(origin), Some(low)) = (
            self.layers.frame(),
            self.clouds().map(|clouds| clouds.bounds().0.z),
        ) else {
            return true;
        };
        let viewport = self
            .export
            .viewport
            .get_or_insert_with(|| self.renderer.create_viewport());
        rasters::prepare_view(
            &mut self.renderer,
            viewport,
            self.layers.list_mut(),
            origin,
            rasters::default_sheet_z(Some(low), origin),
            &job.camera,
            job.size,
            job.clip,
        )
    }

    /// The subcloud's outline, in Subcloud mode.
    fn clip(&self) -> Option<Footprint> {
        match (self.mode, &self.subcloud) {
            (Mode::Subcloud, Some(subcloud_mode)) => Some(subcloud_mode.subcloud.footprint()),
            _ => None,
        }
    }

    /// Renders the image being saved once its nodes have loaded, and
    /// reports when the PNG has been written. It shows the clouds shown.
    pub(crate) fn finish_export(&mut self, ctx: &egui::Context) {
        let rasters_loaded = self.prepare_export_rasters();
        let export = &mut self.export;
        if let Some(mut clouds) = self.layers.clouds_mut()
            && let Some((done, total)) = clouds.as_ref().export_progress(&self.renderer)
            && done == total
            && rasters_loaded
            && let Some(job) = export.job.take()
        {
            let style = point_style(
                &self.settings.view,
                clouds.as_ref(),
                self.dimension.style.as_ref(),
                job.pixels_per_point,
                job.clip,
                &self.theme,
            );
            let ids = clouds.take_export_ids();
            let mut viewport = export
                .viewport
                .take()
                .unwrap_or_else(|| self.renderer.create_viewport());
            match self
                .renderer
                .capture(&mut viewport, job.size, &job.camera, &style, &ids)
            {
                Ok(image) => {
                    let path = job.path;
                    export.writing = Some(thread::spawn(move || {
                        export::write_png(&path, &image).map(|()| path)
                    }));
                }
                Err(error) => export.status = Some(Err(error)),
            }
        }

        match &export.writing {
            Some(writing) if writing.is_finished() => {
                let result = export
                    .writing
                    .take()
                    .and_then(|writing| writing.join().ok())
                    .unwrap_or_else(|| Err("the PNG writer crashed".to_owned()));
                export.status = Some(result.map(|path| format!("Saved {}", path.display())));
            }
            // Nothing else wakes egui when the thread finishes.
            Some(_) => ctx.request_repaint_after(Duration::from_millis(100)),
            None => {}
        }
    }
}

/// What the Save image section shows, beyond its own settings.
pub(crate) struct ExportContext {
    /// The biggest side the GPU can draw.
    pub(crate) max_size: u32,
    /// Nodes loaded of those the image needs, while one is waiting.
    pub(crate) progress: Option<(usize, usize)>,
    pub(crate) in_subcloud: bool,
    /// Whether Copy as command can write a command for what's shown: not
    /// while A is hidden, since the command always draws it.
    pub(crate) can_copy: bool,
}

/// The Save image section's contents. Its buttons ask for commands.
pub(crate) fn export_ui(
    ui: &mut egui::Ui,
    export: &ImageExport,
    settings: &mut ExportSettings,
    context: ExportContext,
    keymap: &Keymap,
    commands: &mut Vec<Command>,
) {
    ui.add_enabled_ui(!settings.match_view, |ui| {
        for (side, label) in settings.size.iter_mut().zip(["Width", "Height"]) {
            prop_row(ui, label, |ui| {
                ui.add(
                    NumberField::new(side, 1..=context.max_size, label)
                        .step(1.0)
                        .precision(1.0)
                        .logarithmic()
                        .formatter(|value| format!("{value:.0} px"))
                        .parser(|text| text.trim().trim_end_matches("px").trim().parse().ok()),
                )
            });
        }
    });
    prop_control(ui, "match_view", |ui| {
        ui.checkbox(&mut settings.match_view, "Match view")
            .on_hover_text(
                "Save the 3D view as it is on screen, at its size in physical pixels. \
                 Untick to choose a size: the view then darkens what will be outside \
                 the image.",
            );
    });

    // Two buttons sharing the box's width, as Blender lays out operators.
    ui.columns(2, |columns| {
        let ui = &mut columns[0];
        let full_width = |ui: &egui::Ui| egui::vec2(ui.available_width(), 0.0);
        let save_hint = with_shortcut(
            ui,
            keymap,
            &Command::SaveImage,
            "Render the 3D view at this size, once the detail for it has loaded. A \
             bigger image than the view gets more detail, not stretched pixels.",
        );
        let save = ui
            .add_enabled(
                !export.is_busy(),
                egui::Button::new("Save PNG…").min_size(full_width(ui)),
            )
            .on_hover_text(save_hint);
        if save.clicked() {
            commands.push(Command::SaveImage);
        }
        let ui = &mut columns[1];
        let copy_hint = if context.in_subcloud {
            "Copy a command that renders this view from the command line. It shows the \
             whole cloud from this camera: it can't clip to the subcloud."
        } else {
            "Copy a command that renders this view from the command line"
        };
        if ui
            .add_enabled(
                context.can_copy,
                egui::Button::new("Copy as command").min_size(full_width(ui)),
            )
            .on_hover_text(copy_hint)
            .on_disabled_hover_text(
                "The command always draws cloud A: show it to copy a command for this view",
            )
            .clicked()
        {
            commands.push(Command::CopyCommandLine);
        }
    });

    if let Some((done, total)) = context.progress {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.add(egui::Label::new(format!("Loading detail: {done} of {total} nodes")).wrap());
        });
    } else if export.is_busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Saving");
        });
    } else {
        match &export.status {
            Some(Ok(message)) => {
                ui.weak(message.as_str());
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
            }
            None => {}
        }
    }
}

/// `hint`, followed by the shortcut for `command` if it has one.
fn with_shortcut(ui: &egui::Ui, keymap: &Keymap, command: &Command, hint: &str) -> String {
    match keymap.shortcut(command.id()) {
        Some(shortcut) => format!("{hint} ({})", ui.ctx().format_shortcut(&shortcut)),
        None => hint.to_owned(),
    }
}

/// `camera` narrowed to show just the frame the view draws for an image of
/// `image_size`: the biggest rectangle of the image's shape that fits in a
/// view of `view_size`. Cropping keeps the eye where it is, so only the
/// field of view changes.
pub(crate) fn framed_camera(
    camera: &OrbitCamera,
    view_size: [u32; 2],
    image_size: [u32; 2],
) -> OrbitCamera {
    let aspect = |[width, height]: [u32; 2]| width.max(1) as f32 / height.max(1) as f32;
    // The frame is the view's full height unless the image is wider.
    let height_fraction = (aspect(view_size) / aspect(image_size)).min(1.0);
    let mut framed = camera.clone();
    framed.fov_y = 2.0 * ((camera.fov_y * 0.5).tan() * height_fraction).atan();
    framed
}

/// The clouds a `copcat render` command draws.
#[derive(Clone, Copy)]
pub(crate) struct ShownClouds<'a> {
    pub(crate) session: &'a Session,
    /// Drawn with `session`, in its coordinates.
    pub(crate) compare: Option<&'a Session>,
}

/// `copcat render` arguments for `camera`'s view of `clouds` with these
/// settings, coloured by `dimension` while colouring by one.
pub(crate) fn render_args(
    clouds: ShownClouds<'_>,
    settings: &ViewSettings,
    dimension: Option<&ScalarDimension>,
    heights: &HeightSettings,
    camera: &OrbitCamera,
    size: [u32; 2],
    pixels_per_point: f32,
) -> RenderArgs {
    let ShownClouds { session, compare } = clouds;
    let [width, height] = size;
    let colouring_by_dimension = settings.color_mode == ColorMode::Dimension;
    RenderArgs {
        source: Some(session.info.source.clone()),
        compare: compare.map(|compare| compare.info.source.clone()),
        raster: Vec::new(),
        output: PathBuf::from("copcat.png"),
        width,
        height,
        camera: CameraArgs::from_camera(camera, session.info.origin),
        style: StyleArgs {
            color: match settings.color_mode {
                ColorMode::Rgb => ColorArg::Rgb,
                ColorMode::Height => ColorArg::Height,
                ColorMode::Classification => ColorArg::Classification,
                ColorMode::Dimension => ColorArg::Dimension,
                // As the view falls back with nothing to compare.
                ColorMode::Difference if compare.is_none() => ColorArg::Height,
                ColorMode::Difference => ColorArg::Difference,
            },
            difference_tolerance: settings.difference.tolerance_px * pixels_per_point,
            hide_class: settings.class_filter().hidden().collect(),
            dimension: dimension
                .filter(|_| colouring_by_dimension)
                .map(|dimension| dimension.name().to_owned()),
            dimension_range: settings.dimension_range.filter(|_| colouring_by_dimension),
            filter: settings
                .filters
                .iter()
                .take(MAX_FILTERS)
                .map(PointFilter::expression)
                .collect(),
            difference_depth: settings
                .difference
                .depth_enabled
                .then_some(settings.difference.depth_tolerance),
            z: Some(session.shown),
            point_size_mode: Some(match settings.point_size_mode {
                PointSizeMode::Adaptive => PointSizeArg::Adaptive,
                PointSizeMode::Fixed => PointSizeArg::Fixed,
            }),
            // The command takes physical pixels, like `point_style` makes.
            point_size: Some(settings.point_size * pixels_per_point),
            fill: settings.adaptive_size.fill,
            min_point_size: settings.adaptive_size.min_px * pixels_per_point,
            max_point_size: settings.adaptive_size.max_px * pixels_per_point,
            no_edl: !settings.edl_enabled,
            edl_strength: settings.edl.strength,
            edl_radius: settings.edl.radius_px * pixels_per_point,
            point_budget: settings.lod.point_budget,
            target_spacing: settings.lod.target_spacing_px,
            // Only drawn in an orthographic view, as on screen.
            grid: settings.grid.enabled,
            grid_minor: settings.grid.minor,
            grid_major: settings.grid.major,
            grid_strength: settings.grid.strength,
        },
        heights: heights.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_camera_should_show_half_the_height_for_an_image_twice_as_wide() {
        let camera = OrbitCamera::default();
        let framed = framed_camera(&camera, [1000, 500], [2000, 500]);
        assert!((framed.half_height() - camera.half_height() * 0.5).abs() < 1e-4);
    }

    #[test]
    fn framed_camera_should_keep_the_height_for_a_narrower_image() {
        let camera = OrbitCamera::default();
        let framed = framed_camera(&camera, [1600, 900], [500, 900]);
        assert_eq!(framed.fov_y, camera.fov_y);
    }
}
