//! Copcat, a COPC point cloud viewer, as a library shared by the `copcat-viewer`
//! window and the `copcat` command line.

mod app;
mod cache;
mod camera;
mod classification;
mod cloud;
mod config;
mod crs;
mod difference;
mod dimensions;
mod export;
pub mod filter;
mod format;
mod gizmo;
mod grid;
mod heights;
mod http_source;
pub mod integrate;
mod loader;
mod lod;
mod measure;
mod pick;
pub mod raster;
mod raster_render;
mod raster_stream;
mod raster_tiles;
mod renderer;
pub mod stac;
mod subcloud;
mod subcloud_map;
mod summary;
mod survey_points;
mod theme;
#[cfg(windows)]
mod windows_dpi;

use std::sync::Arc;

use eframe::{egui, egui_wgpu};

pub use config::Locations as ConfigLocations;
pub use export::{RenderArgs, render};
pub use heights::HeightSettings;
pub use summary::{CloudSummary, SummaryPoint, read_cloud, read_cloud_in_frame};

#[doc(hidden)]
pub use app::transect::ProfileReport;

/// What UI tests can read of the viewer's state besides what it shows.
/// Not a stable API.
#[doc(hidden)]
pub trait ViewerProbe {
    /// The profile lines drawn in the subcloud view: see
    /// [`ProfileReport`].
    fn transect_profiles(&self) -> Vec<ProfileReport>;
}

impl ViewerProbe for app::ViewerApp {
    fn transect_profiles(&self) -> Vec<ProfileReport> {
        app::ViewerApp::transect_profiles(self)
    }
}

/// Opens the viewer window and blocks until it's closed. `sources` are COPC
/// URLs or file paths to open on startup, reading their heights from where
/// `heights` says: the first is shown, and the others opened beside it to
/// switch to. `compare_source` is one to compare with the first, in the same
/// coordinates.
///
/// Settings come from the user's and the workspace's settings files (see
/// [`ConfigLocations::from_env`]).
pub fn run_viewer(
    sources: Vec<String>,
    compare_source: Option<String>,
    heights: HeightSettings,
) -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Copcat")
        .with_inner_size([1280.0, 800.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    if cfg!(all(unix, not(target_os = "macos"))) {
        // Matches the desktop entry `copcat integrate` writes.
        viewport = viewport.with_app_id(integrate::APP_ID);
    }
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    // egui asks for 8192 pixel textures at most; Save image can draw as big
    // as the GPU allows.
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        let egui_descriptor = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut descriptor = egui_descriptor(adapter);
            descriptor.required_limits.max_texture_dimension_2d =
                adapter.limits().max_texture_dimension_2d;
            descriptor
        });
    }

    eframe::run_native(
        "Copcat",
        options,
        Box::new(|cc| {
            let app = app::ViewerApp::new(
                cc,
                sources,
                compare_source,
                heights,
                Some(ConfigLocations::from_env()),
            )?;
            Ok(Box::new(app))
        }),
    )
}

/// The window's icon, from `assets/icon.png`.
fn window_icon() -> Option<egui::IconData> {
    let image = image::load_from_memory_with_format(integrate::ICON_PNG, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    Some(egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

/// The viewer as an [`eframe::App`], for UI tests that drive it without a
/// window (egui_kittest). `cc` needs a wgpu render state. Not a stable API.
///
/// Reads no settings files, so tests see the defaults whatever is in the
/// developer's home directory; see [`viewer_app_with_settings`].
#[doc(hidden)]
pub fn viewer_app(
    cc: &eframe::CreationContext<'_>,
    initial_source: Option<String>,
    heights: HeightSettings,
) -> Result<impl eframe::App + use<>, &'static str> {
    app::ViewerApp::new(
        cc,
        initial_source.into_iter().collect(),
        None,
        heights,
        None,
    )
}

/// [`viewer_app`], opening every one of `sources`, the first shown. Not a
/// stable API.
#[doc(hidden)]
pub fn viewer_app_opening(
    cc: &eframe::CreationContext<'_>,
    sources: Vec<String>,
    heights: HeightSettings,
) -> Result<impl eframe::App + ViewerProbe + use<>, &'static str> {
    app::ViewerApp::new(cc, sources, None, heights, None)
}

/// [`viewer_app`], comparing `compare_source` with `initial_source` once
/// it's open. Not a stable API.
#[doc(hidden)]
pub fn viewer_app_comparing(
    cc: &eframe::CreationContext<'_>,
    initial_source: String,
    compare_source: String,
    heights: HeightSettings,
) -> Result<impl eframe::App + use<>, &'static str> {
    app::ViewerApp::new(
        cc,
        vec![initial_source],
        Some(compare_source),
        heights,
        None,
    )
}

/// [`viewer_app`], reading settings files from `locations`. Not a stable
/// API.
#[doc(hidden)]
pub fn viewer_app_with_settings(
    cc: &eframe::CreationContext<'_>,
    initial_source: Option<String>,
    heights: HeightSettings,
    locations: ConfigLocations,
) -> Result<impl eframe::App + use<>, &'static str> {
    app::ViewerApp::new(
        cc,
        initial_source.into_iter().collect(),
        None,
        heights,
        Some(locations),
    )
}
