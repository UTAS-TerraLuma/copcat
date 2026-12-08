// Release builds are Windows GUI programs, so launching one doesn't open a
// console window. Debug builds keep the console for logs and panics.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clap::Parser;

/// The Copcat point cloud viewer.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// A COPC file path or URL to load on startup.
    source: Option<String>,
    /// A second COPC file path or URL to compare with the first, in its
    /// coordinates, once it has opened.
    #[arg(long, value_name = "SOURCE", requires = "source")]
    compare: Option<String>,
    #[command(flatten)]
    heights: copcat::HeightSettings,
}

fn main() -> eframe::Result {
    // `cargo run -- <url-or-path>` loads a cloud on startup.
    let args = Args::parse();
    // Once ever: adds the viewer to the Start Menu or the app launcher.
    copcat::integrate::register_on_first_run();
    copcat::run_viewer(args.source, args.compare, args.heights)
}
