//! Profile lines in a transect: in a line subcloud, each height raster
//! (a DSM or DTM) with its **Profile line** ticked is sampled along the
//! line's centre and drawn as a line through the points, at the raster's
//! heights, so you can see where its surface lies against the cloud.
//!
//! Sampling reads tiles, so it runs on a worker thread of its own
//! ([`TransectProfiles`]), which takes only the latest line it's asked for:
//! dragging the line doesn't queue up a sample for every frame. Each raster
//! is sampled first from its coarsest overview, which is quick, then at the
//! finest level its step needs ([`plan`]). The step is the level's pixel
//! size, longer for a line so long it would take more than [`MAX_SAMPLES`].
//!
//! The lines are painted by egui over the 3D image, projected from the
//! scene's coordinates each frame, so the cloud never hides them and they
//! stay on the right heights from any angle. Where the raster has no data
//! the line has a gap. Hovering a line shows the distance along the transect
//! and the raster's height there.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use eframe::egui::{self, Color32, Pos2, Rect, Stroke};
use glam::Vec3;

use crate::camera::OrbitCamera;
use crate::cloud::LayerId;
use crate::format::file_name;
use crate::raster::{ProfileSample, Raster};
use crate::raster_stream::RasterKind;
use crate::subcloud::{ShapeKind, Subcloud};
use crate::theme::Theme;

use super::layers::Layer;
use super::scene::{OVERLAY_MARGIN, ViewArea};
use super::survey_overlay::project;

/// The most samples a profile takes: a longer line is sampled further
/// apart than its raster's pixels.
pub(crate) const MAX_SAMPLES: usize = 4096;

/// Each height raster's line colour, in the order the rasters were opened:
/// from the Okabe–Ito palette, which colour-blind people can tell apart,
/// leaving out the vermilion and sky blue of Difference colouring and the
/// greens of vegetation. Drawn on a dark halo, they read on either theme.
pub(crate) const PROFILE_COLORS: [Color32; 4] = [
    Color32::from_rgb(0xCC, 0x79, 0xA7), // reddish purple
    Color32::from_rgb(0xF0, 0xE4, 0x42), // yellow
    Color32::from_rgb(0xE6, 0x9F, 0x00), // orange
    Color32::from_rgb(0x00, 0x72, 0xB2), // blue
];

/// The line's width, in points, and its halo's, which it's drawn on.
const LINE_WIDTH: f32 = 2.0;
const HALO_WIDTH: f32 = 4.5;
/// How near the pointer has to be to a line to hover it, in points.
const HOVER_DISTANCE: f32 = 5.0;

/// One sampling of a raster along a line: from `level` (0 is full
/// resolution, then each overview, finest first) every `step` metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pass {
    pub(crate) level: usize,
    pub(crate) step: f64,
}

/// How to sample a raster whose levels' pixel sizes are `resolutions`
/// (finest first) along a line `length` long: the coarsest level first if
/// it's coarser than the level the line needs, then that level. The step is
/// never shorter than the level's pixel size, nor so short that more than
/// `max_samples` would be taken; the level is the coarsest whose pixels are
/// no bigger than the step. Empty if there are no levels.
pub(crate) fn plan(resolutions: &[f64], length: f64, max_samples: usize) -> Vec<Pass> {
    let Some(&finest) = resolutions.first() else {
        return Vec::new();
    };
    // Steps along the line, besides its start and end: see
    // `profile_positions`.
    let shortest = length.max(0.0) / max_samples.saturating_sub(2).max(1) as f64;
    let step_for = |resolution: f64| resolution.max(shortest);
    let step = step_for(finest);
    let level = resolutions
        .iter()
        .rposition(|&resolution| resolution <= step * (1.0 + 1e-9))
        .unwrap_or(0);
    let fine = Pass { level, step };
    let coarsest = resolutions.len() - 1;
    if coarsest > level {
        let coarse = Pass {
            level: coarsest,
            step: step_for(resolutions[coarsest]),
        };
        vec![coarse, fine]
    } else {
        vec![fine]
    }
}

/// A point of a profile line: how far along the line it is, and where it
/// is in world coordinates, at the raster's height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProfilePoint {
    pub(crate) distance: f64,
    pub(crate) world: [f64; 3],
}

/// `samples` split into the runs between gaps where the raster has no
/// data. A run can be a single point.
pub(crate) fn runs(samples: &[ProfileSample]) -> Vec<Vec<ProfilePoint>> {
    let mut runs = Vec::new();
    let mut run = Vec::new();
    for sample in samples {
        match sample.height {
            Some(height) if height.is_finite() => run.push(ProfilePoint {
                distance: sample.distance,
                world: [sample.position[0], sample.position[1], f64::from(height)],
            }),
            _ => {
                if !run.is_empty() {
                    runs.push(std::mem::take(&mut run));
                }
            }
        }
    }
    if !run.is_empty() {
        runs.push(run);
    }
    runs
}

/// `world` in the scene's coordinates, relative to the frame's `origin`:
/// subtracted in f64, so far-off coordinates keep their millimetres.
pub(crate) fn to_scene(world: [f64; 3], origin: [f64; 3]) -> Vec3 {
    Vec3::new(
        (world[0] - origin[0]) as f32,
        (world[1] - origin[1]) as f32,
        (world[2] - origin[2]) as f32,
    )
}

/// A line subcloud's centre line, A to B, in world coordinates; `None` for
/// a circle or square.
pub(crate) fn centre_line(subcloud: &Subcloud, origin: [f64; 3]) -> Option<WorldLine> {
    (subcloud.shape == ShapeKind::Line).then(|| {
        let line = &subcloud.line;
        [line.start, line.end]
            .map(|end| [origin[0] + f64::from(end.x), origin[1] + f64::from(end.y)])
    })
}

/// A line's ends, A then B, in world coordinates.
pub(crate) type WorldLine = [[f64; 2]; 2];

/// The colour of each height raster's profile line in `layers`: the
/// rasters' places among the open height rasters, in the Layers section's
/// order, round [`PROFILE_COLORS`].
pub(crate) fn profile_colors(layers: &[Layer]) -> HashMap<LayerId, Color32> {
    layers
        .iter()
        .filter(|layer| {
            layer
                .open_raster()
                .is_some_and(|open| open.kind == RasterKind::Heights)
        })
        .enumerate()
        .map(|(index, layer)| (layer.id, PROFILE_COLORS[index % PROFILE_COLORS.len()]))
        .collect()
}

/// A profile sampled, or being refined.
struct Profile {
    line: WorldLine,
    /// Sampled at the level the line needs, rather than a coarse overview.
    fine: bool,
    runs: Vec<Vec<ProfilePoint>>,
    /// Why it couldn't be sampled, if it couldn't.
    error: Option<String>,
}

/// What the worker is asked to sample: `rasters` along `line`.
struct Job {
    line: WorldLine,
    rasters: Vec<(LayerId, Arc<Raster>)>,
}

/// A raster sampled along a line, at its coarse or fine pass.
struct Sampled {
    id: LayerId,
    line: WorldLine,
    fine: bool,
    result: Result<Vec<ProfileSample>, String>,
}

/// A profile line to draw this frame.
struct Drawn<'a> {
    name: String,
    color: Color32,
    profile: Option<&'a Profile>,
}

/// The profile lines of a line subcloud: what's been sampled, and the
/// worker sampling more.
#[derive(Default)]
pub(crate) struct TransectProfiles {
    profiles: HashMap<LayerId, Profile>,
    /// The line each raster was last asked to be sampled along.
    requested: HashMap<LayerId, WorldLine>,
    worker: Option<Worker>,
    /// The rasters to draw this frame, with their names and colours.
    shown: Vec<(LayerId, String, Color32)>,
    /// The frame's origin this frame, which the scene's coordinates are
    /// relative to.
    origin: [f64; 3],
}

struct Worker {
    jobs: Sender<Job>,
    sampled: Receiver<Sampled>,
}

impl Worker {
    fn spawn(ctx: egui::Context) -> Self {
        let (jobs, job_receiver) = mpsc::channel();
        let (sender, sampled) = mpsc::channel();
        thread::Builder::new()
            .name("copcat-profiles".to_owned())
            .spawn(move || work(&job_receiver, &sender, || ctx.request_repaint()))
            .expect("spawning the profile worker");
        Self { jobs, sampled }
    }
}

/// The worker's loop: samples each job's rasters, every raster's coarse
/// pass before any fine one, until the jobs' sender is dropped. A newer job
/// replaces the one in hand between passes.
fn work(jobs: &Receiver<Job>, sampled: &Sender<Sampled>, wake: impl Fn()) {
    let mut next = None;
    loop {
        let mut job = match next.take() {
            Some(job) => job,
            None => match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
        };
        while let Ok(newer) = jobs.try_recv() {
            job = newer;
        }
        let length = (job.line[1][0] - job.line[0][0]).hypot(job.line[1][1] - job.line[0][1]);
        let plans: Vec<Vec<Pass>> = job
            .rasters
            .iter()
            .map(|(_, raster)| {
                let resolutions: Vec<f64> = raster
                    .info()
                    .levels
                    .iter()
                    .map(|level| level.resolution())
                    .collect();
                plan(&resolutions, length, MAX_SAMPLES)
            })
            .collect();
        let planned = || job.rasters.iter().zip(&plans);
        let coarse = planned()
            .filter(|(_, passes)| passes.len() > 1)
            .map(|(raster, passes)| (raster, passes[0], false));
        let fine = planned().filter_map(|(raster, passes)| Some((raster, *passes.last()?, true)));
        for ((id, raster), pass, fine) in coarse.chain(fine) {
            match jobs.try_recv() {
                Ok(newer) => {
                    next = Some(newer);
                    break;
                }
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            let result = raster
                .sample_profile_at(pass.level, &job.line, pass.step)
                .map_err(|error| error.to_string());
            let done = Sampled {
                id: *id,
                line: job.line,
                fine,
                result,
            };
            if sampled.send(done).is_err() {
                return;
            }
            wake();
        }
    }
}

impl TransectProfiles {
    /// Takes in what the worker has sampled, and asks it to sample the
    /// height rasters of `layers` with their profile line ticked along
    /// `subcloud`'s centre line where that hasn't been done yet. A circle
    /// or square subcloud draws nothing. `origin` is the frame's.
    pub(crate) fn update(
        &mut self,
        ctx: &egui::Context,
        subcloud: &Subcloud,
        origin: [f64; 3],
        layers: &[Layer],
    ) {
        self.origin = origin;
        let line = centre_line(subcloud, origin);
        // Forget closed rasters.
        self.profiles
            .retain(|id, _| layers.iter().any(|layer| layer.id == *id));
        self.requested
            .retain(|id, _| layers.iter().any(|layer| layer.id == *id));
        self.receive();

        self.shown.clear();
        let Some(line) = line else {
            return;
        };
        let colors = profile_colors(layers);
        let mut wanted = Vec::new();
        for layer in layers {
            let Some(raster) = layer.raster() else {
                continue;
            };
            let Some(open) = raster.open() else {
                continue;
            };
            if open.kind != RasterKind::Heights || !raster.options.shown || !raster.options.profile
            {
                continue;
            }
            let color = colors.get(&layer.id).copied().unwrap_or(PROFILE_COLORS[0]);
            self.shown
                .push((layer.id, file_name(&raster.source).to_owned(), color));
            let done = self
                .profiles
                .get(&layer.id)
                .is_some_and(|profile| profile.line == line && profile.fine);
            if !done {
                wanted.push((layer.id, open.raster.clone()));
            }
        }
        let asked = wanted
            .iter()
            .all(|(id, _)| self.requested.get(id) == Some(&line));
        if wanted.is_empty() || asked {
            return;
        }
        for (id, _) in &wanted {
            self.requested.insert(*id, line);
        }
        let worker = self
            .worker
            .get_or_insert_with(|| Worker::spawn(ctx.clone()));
        // The worker only stops when this is dropped.
        let _ = worker.jobs.send(Job {
            line,
            rasters: wanted,
        });
    }

    /// Keeps what the worker sampled along the line each raster was last
    /// asked for; a coarse pass doesn't replace a fine one.
    fn receive(&mut self) {
        let Some(worker) = &self.worker else {
            return;
        };
        while let Ok(sampled) = worker.sampled.try_recv() {
            if self.requested.get(&sampled.id) != Some(&sampled.line) {
                continue;
            }
            let refined = self
                .profiles
                .get(&sampled.id)
                .is_some_and(|profile| profile.line == sampled.line && profile.fine);
            if refined && !sampled.fine {
                continue;
            }
            let (runs, error) = match sampled.result {
                Ok(samples) => (runs(&samples), None),
                Err(error) => {
                    eprintln!("copcat: couldn't sample a profile: {error}");
                    (Vec::new(), Some(error))
                }
            };
            self.profiles.insert(
                sampled.id,
                Profile {
                    line: sampled.line,
                    // A failed pass isn't tried again.
                    fine: sampled.fine || error.is_some(),
                    runs,
                    error,
                },
            );
        }
    }

    fn drawn(&self) -> impl Iterator<Item = Drawn<'_>> {
        self.shown.iter().map(|(id, name, color)| Drawn {
            name: name.clone(),
            color: *color,
            profile: self.profiles.get(id),
        })
    }

    /// Each profile line drawn: see [`ProfileReport`]. For tests.
    pub(crate) fn report(&self) -> Vec<ProfileReport> {
        self.drawn()
            .map(|drawn| ProfileReport {
                name: drawn.name,
                fine: drawn.profile.is_some_and(|profile| profile.fine),
                runs: drawn
                    .profile
                    .map(|profile| {
                        profile
                            .runs
                            .iter()
                            .map(|run| run.iter().map(|p| (p.distance, p.world)).collect())
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// Paints the profile lines over the 3D view in `area`, seen by
    /// `camera`, with a legend at its bottom left and, if `hover` and the
    /// pointer is on a line, the distance along it and the height there.
    /// The lines go in `slot`. Returns whether a line is hovered.
    pub(crate) fn paint(
        &self,
        ui: &egui::Ui,
        area: &ViewArea,
        slot: (egui::Painter, egui::layers::ShapeIdx),
        camera: &OrbitCamera,
        hover: bool,
        theme: &Theme,
    ) -> bool {
        let (painter, slot) = slot;
        if self.shown.is_empty() {
            return false;
        }
        let origin = self.origin;
        let view_projection = camera.view_projection(area.rect.aspect_ratio());
        let pointer = area
            .response
            .hover_pos()
            .filter(|_| hover && !ui.input(|i| i.pointer.any_down()));
        let mut halos = Vec::new();
        let mut lines = Vec::new();
        // (distance from the pointer, raster name, distance along, height)
        let mut nearest: Option<(f32, String, f64, f64)> = None;
        for drawn in self.drawn() {
            let Some(profile) = drawn.profile else {
                continue;
            };
            let halo = Stroke::new(HALO_WIDTH, Color32::from_black_alpha(190));
            let stroke = Stroke::new(LINE_WIDTH, drawn.color);
            for run in &profile.runs {
                let screen: Vec<Option<Pos2>> = run
                    .iter()
                    .map(|p| project(view_projection, area.rect, to_scene(p.world, origin)))
                    .collect();
                // Pieces of the run in front of the camera.
                for piece in screen.split(Option::is_none) {
                    let piece: Vec<Pos2> = piece.iter().flatten().copied().collect();
                    match piece.len() {
                        0 => {}
                        1 => {
                            halos.push(egui::Shape::circle_filled(
                                piece[0],
                                HALO_WIDTH / 2.0,
                                halo.color,
                            ));
                            lines.push(egui::Shape::circle_filled(
                                piece[0],
                                LINE_WIDTH,
                                drawn.color,
                            ));
                        }
                        _ => {
                            halos.push(egui::Shape::line(piece.clone(), halo));
                            lines.push(egui::Shape::line(piece, stroke));
                        }
                    }
                }
                if let Some(pointer) = pointer {
                    let hit = hit_run(run, &screen, pointer);
                    if let Some((gap, distance, height)) = hit
                        && nearest.as_ref().is_none_or(|(best, ..)| gap < *best)
                    {
                        nearest = Some((gap, drawn.name.clone(), distance, height));
                    }
                }
            }
        }
        halos.extend(lines);
        painter.set(slot, egui::Shape::Vec(halos));
        self.legend(ui, area, theme);
        let Some((_, name, distance, height)) = nearest else {
            return false;
        };
        if let Some(pointer) = pointer {
            let text = format!("{name}\n{distance:.2} m along\nH {height:.3}");
            card(ui, area, pointer, text, theme);
        }
        true
    }

    /// The legend: each line's colour and its raster's file name, at the
    /// view's bottom left.
    fn legend(&self, ui: &egui::Ui, area: &ViewArea, theme: &Theme) {
        let rows: Vec<(Color32, String)> = self
            .drawn()
            .map(|drawn| {
                let note = match drawn.profile {
                    Some(Profile { error: Some(_), .. }) => " (couldn't be read)",
                    Some(Profile { runs, .. }) if runs.is_empty() => " (no data on the line)",
                    _ => "",
                };
                (drawn.color, format!("{}{note}", drawn.name))
            })
            .collect();
        let font = egui::TextStyle::Small.resolve(ui.style());
        let row_height = ui.text_style_height(&egui::TextStyle::Small);
        let height = rows.len() as f32 * (row_height + 2.0) + 10.0;
        let pos = egui::pos2(
            area.rect.left() + OVERLAY_MARGIN,
            area.rect.bottom() - OVERLAY_MARGIN - height,
        );
        egui::Area::new(area.response.id.with("profile_legend"))
            .order(egui::Order::Middle)
            .fixed_pos(pos)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(theme.colors.overlay)
                    .corner_radius(4.0)
                    .inner_margin(5.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (color, name) in rows {
                            ui.horizontal(|ui| {
                                swatch(ui, color, row_height);
                                let text = egui::RichText::new(name)
                                    .font(font.clone())
                                    .color(theme.colors.text);
                                ui.add(egui::Label::new(text).extend().selectable(false));
                            });
                        }
                    });
            });
    }
}

/// A profile line's colour as a short thick stroke on its halo, `height`
/// tall, as the legend and the Layers section show it.
pub(crate) fn swatch(ui: &mut egui::Ui, color: Color32, height: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, height), egui::Sense::hover());
    let y = rect.center().y;
    let ends = [
        egui::pos2(rect.left() + 1.0, y),
        egui::pos2(rect.right() - 1.0, y),
    ];
    let painter = ui.painter();
    painter.line_segment(
        ends,
        Stroke::new(HALO_WIDTH + 1.0, Color32::from_black_alpha(190)),
    );
    painter.line_segment(ends, Stroke::new(LINE_WIDTH + 1.0, color));
    response
}

/// Where `pointer` is nearest `run` (drawn at `screen`), if within
/// [`HOVER_DISTANCE`]: how far from it, and the distance along the line and
/// height there, interpolated along the segment it's nearest.
fn hit_run(
    run: &[ProfilePoint],
    screen: &[Option<Pos2>],
    pointer: Pos2,
) -> Option<(f32, f64, f64)> {
    let mut best: Option<(f32, f64, f64)> = None;
    let mut consider = |gap: f32, distance: f64, height: f64| {
        if gap <= HOVER_DISTANCE && best.is_none_or(|(b, ..)| gap < b) {
            best = Some((gap, distance, height));
        }
    };
    if let [only] = run
        && let Some(at) = screen[0]
    {
        consider(at.distance(pointer), only.distance, only.world[2]);
    }
    for (i, pair) in screen.windows(2).enumerate() {
        let (Some(a), Some(b)) = (pair[0], pair[1]) else {
            continue;
        };
        let ab = b - a;
        let t = if ab.length_sq() > 0.0 {
            ((pointer - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let gap = (a + ab * t).distance(pointer);
        let (p, q) = (run[i], run[i + 1]);
        let t = f64::from(t);
        consider(
            gap,
            p.distance + (q.distance - p.distance) * t,
            p.world[2] + (q.world[2] - p.world[2]) * t,
        );
    }
    best
}

/// A card reading `text` below right of `pointer`, kept on the view, as the
/// point under the pointer's is: a label, so screen readers and UI tests
/// can read it.
fn card(ui: &egui::Ui, area: &ViewArea, pointer: Pos2, text: String, theme: &Theme) {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), theme.colors.text);
    let size = galley.size();
    let mut pos = pointer + egui::Vec2::splat(12.0);
    pos.x = pos.x.min(area.rect.right() - size.x - 6.0);
    pos.y = pos.y.min(area.rect.bottom() - size.y - 6.0);
    let backing = Rect::from_min_size(pos, size).expand(5.0);
    egui::Area::new(area.response.id.with("profile_card"))
        .order(egui::Order::Tooltip)
        .fixed_pos(backing.min)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme.colors.overlay)
                .corner_radius(4.0)
                .inner_margin(5.0)
                .show(ui, |ui| {
                    let text = egui::RichText::new(text)
                        .font(font)
                        .color(theme.colors.text);
                    ui.add(egui::Label::new(text).extend().selectable(false));
                });
        });
}

/// What a test can see of a profile line drawn in the subcloud view.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileReport {
    /// Its raster's file name.
    pub name: String,
    /// Whether it's been sampled at the level the line needs, rather than
    /// only from a coarse overview.
    pub fine: bool,
    /// The runs between gaps where the raster has no data: each point's
    /// distance along the line from A, and where it is in the file's
    /// coordinates at the raster's height.
    pub runs: Vec<Vec<(f64, [f64; 3])>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::profile_positions;

    #[test]
    fn plan_should_step_by_the_full_resolution_pixel_after_the_coarsest_overview() {
        let passes = plan(&[1.0, 2.0, 4.0], 100.0, MAX_SAMPLES);
        assert_eq!(
            passes,
            [
                Pass {
                    level: 2,
                    step: 4.0
                },
                Pass {
                    level: 0,
                    step: 1.0
                }
            ]
        );
    }

    #[test]
    fn plan_should_take_one_pass_without_overviews() {
        assert_eq!(
            plan(&[0.5], 10.0, MAX_SAMPLES),
            [Pass {
                level: 0,
                step: 0.5
            }]
        );
        assert!(plan(&[], 10.0, MAX_SAMPLES).is_empty());
        // A line of no length still samples its point.
        assert_eq!(
            plan(&[0.5], 0.0, MAX_SAMPLES),
            [Pass {
                level: 0,
                step: 0.5
            }]
        );
    }

    #[test]
    fn plan_should_cap_the_samples_and_read_the_level_that_suits_the_step() {
        // 10 km at 0.1 m pixels would be 100,000 samples.
        let resolutions = [0.1, 0.2, 0.4, 0.8, 1.6, 3.2];
        let passes = plan(&resolutions, 10_000.0, 1000);
        let fine = *passes.last().unwrap();
        assert!(fine.step > 0.1 && fine.step < 10.1, "{fine:?}");
        // The coarsest level no coarser than the step: 0.8 m pixels at a
        // 10 m step would be 1.6 m, then 3.2 m, so 3.2 m.
        assert_eq!(fine.level, 5);
        assert_eq!(passes.len(), 1, "the fine pass is already the coarsest");
        let line = [[0.0, 0.0], [10_000.0, 0.0]];
        let count = profile_positions(&line, fine.step).len();
        assert!(count <= 1000, "{count} samples");

        // 1 km: a 1 m step, so the 0.8 m level, after the coarsest.
        let passes = plan(&resolutions, 1_000.0, 1000);
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[0].level, 5);
        assert_eq!(passes[1].level, 3);
        for pass in &passes {
            let count = profile_positions(&[[0.0, 0.0], [1_000.0, 0.0]], pass.step).len();
            assert!(count <= 1000, "{pass:?}: {count} samples");
            assert!(pass.step >= resolutions[pass.level], "{pass:?}");
        }
    }

    fn sample(distance: f64, height: Option<f32>) -> ProfileSample {
        ProfileSample {
            distance,
            position: [distance, 0.0],
            height,
        }
    }

    #[test]
    fn runs_should_split_at_gaps() {
        let samples = [
            sample(0.0, None),
            sample(1.0, Some(10.0)),
            sample(2.0, Some(11.0)),
            sample(3.0, None),
            sample(4.0, Some(f32::NAN)),
            sample(5.0, Some(12.0)),
        ];
        let runs = runs(&samples);
        let distances: Vec<Vec<f64>> = runs
            .iter()
            .map(|run| run.iter().map(|p| p.distance).collect())
            .collect();
        assert_eq!(distances, [vec![1.0, 2.0], vec![5.0]]);
        assert_eq!(runs[1][0].world, [5.0, 0.0, 12.0]);
        assert!(super::runs(&[sample(0.0, None)]).is_empty());
    }

    #[test]
    fn to_scene_should_subtract_the_origin_in_f64() {
        // Far from 0, f32 coordinates would be good to a metre at best.
        let origin = [500_000.0, 5_400_000.0, 100.0];
        let scene = to_scene([500_012.345, 5_400_006.789, 104.25], origin);
        assert!((scene - Vec3::new(12.345, 6.789, 4.25)).abs().max_element() < 1e-5);
    }

    #[test]
    fn centre_line_should_be_a_line_subclouds_ends_in_world_coordinates() {
        let mut subcloud = Subcloud::new(Vec3::ZERO, Vec3::ONE);
        subcloud.line.start = glam::vec2(-10.0, 2.5);
        subcloud.line.end = glam::vec2(30.0, 2.5);
        let origin = [500_050.0, 5_400_030.0, 110.0];
        assert_eq!(
            centre_line(&subcloud, origin),
            Some([[500_040.0, 5_400_032.5], [500_080.0, 5_400_032.5]])
        );
        subcloud.shape = ShapeKind::Circle;
        assert_eq!(centre_line(&subcloud, origin), None);
    }

    #[test]
    fn hit_run_should_interpolate_along_the_nearest_segment() {
        let run = [
            ProfilePoint {
                distance: 0.0,
                world: [0.0, 0.0, 10.0],
            },
            ProfilePoint {
                distance: 4.0,
                world: [4.0, 0.0, 14.0],
            },
        ];
        let screen = [Some(egui::pos2(0.0, 0.0)), Some(egui::pos2(100.0, 0.0))];
        let (gap, distance, height) = hit_run(&run, &screen, egui::pos2(25.0, 3.0)).unwrap();
        assert_eq!(gap, 3.0);
        assert!((distance - 1.0).abs() < 1e-6 && (height - 11.0).abs() < 1e-6);
        assert!(hit_run(&run, &screen, egui::pos2(25.0, 30.0)).is_none());
    }
}
