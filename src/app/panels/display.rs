//! The Rendering section: how points look (colour, point size and eye-dome
//! lighting) and how much detail is drawn.

use eframe::egui;

use crate::classification::{self, ClassMask};
use crate::config::ranges;
use crate::difference::{Difference, DifferenceColors};
use crate::format::{file_name, format_count};
use crate::lod::LodSettings;

use super::widgets::{Fold, NumberField, choice_combo, legend_color, prop_control, prop_row};
use crate::app::DimensionState;
use crate::app::clouds::Clouds;
use crate::app::commands::{Command, SettingsCommand};
use crate::app::settings::{ColorMode, PointSizeMode, ViewSettings};
use crate::cloud::PerCloud;
use crate::dimensions::{ScalarDimension, ValueRange};
use crate::filter::{Comparison, FilterDimension, MAX_FILTERS, PointFilter};

/// What the Rendering controls need to know about the open clouds, if one
/// is open.
#[derive(Clone)]
pub(crate) struct CloudFacts {
    /// Whether any cloud's points have colours: Colour by RGB is greyed out
    /// if not.
    pub(crate) has_rgb: bool,
    /// The classes seen so far in either cloud, for Colour by
    /// classification's list of classes to show.
    pub(crate) classes_seen: [bool; 256],
    /// The file names of A and B, once a second cloud is open to compare.
    pub(crate) names: Option<PerCloud<String>>,
    /// Whether both clouds are shown, so Colour by difference has
    /// something to compare.
    pub(crate) comparing: bool,
    /// The dimensions either cloud can be coloured by, for Colour by
    /// dimension's list.
    pub(crate) dimensions: Vec<ScalarDimension>,
    /// The dimension being coloured by, while colouring by one.
    pub(crate) dimension: Option<DimensionFacts>,
    /// The dimensions either cloud can be filtered by, for the Filters'
    /// drop-downs.
    pub(crate) filterable: Vec<FilterDimension>,
    /// Each shown cloud, named as "B (file name)", and what it can be
    /// filtered by: a filter of a dimension one lacks doesn't apply to it.
    pub(crate) shown_filterable: Vec<(String, Vec<FilterDimension>)>,
}

/// What Colour by dimension shows about the dimension coloured by.
#[derive(Clone)]
pub(crate) struct DimensionFacts {
    pub(crate) dimension: ScalarDimension,
    /// The values at the ends of the colour ramp.
    pub(crate) range: [f64; 2],
    /// The range estimated from the values loaded so far, and their extent.
    pub(crate) values: Option<ValueRange>,
    /// Says which shown cloud doesn't have it, if one doesn't.
    pub(crate) missing: Option<String>,
}

impl CloudFacts {
    /// What the controls need to know about `clouds`, coloured by
    /// `dimension` if it's set.
    pub(crate) fn of(clouds: Clouds<'_>, dimension: &DimensionState) -> Self {
        let mut facts = Self {
            has_rgb: false,
            classes_seen: [false; 256],
            names: clouds.b.map(|b| PerCloud {
                a: file_name(&clouds.a.info.source).to_owned(),
                b: file_name(&b.info.source).to_owned(),
            }),
            comparing: clouds.comparing(),
            dimensions: clouds.dimensions(),
            dimension: dimension.style.as_ref().map(|style| DimensionFacts {
                dimension: style.dimension.clone(),
                range: style.range,
                values: dimension.values,
                missing: clouds
                    .shown()
                    .find(|session| !session.info.dimensions.contains(&style.dimension))
                    .map(|session| {
                        format!(
                            "{} ({}) has no {}, so it's drawn grey.",
                            clouds.slot_of(session).label(),
                            file_name(&session.info.source),
                            style.dimension.label(),
                        )
                    }),
            }),
            filterable: clouds.filterable(),
            shown_filterable: clouds
                .shown()
                .map(|session| {
                    let name = format!(
                        "{} ({})",
                        clouds.slot_of(session).label(),
                        file_name(&session.info.source)
                    );
                    (name, session.filterable())
                })
                .collect(),
        };
        for session in clouds.all() {
            facts.has_rgb |= session.info.has_rgb;
            for (seen, seen_here) in facts.classes_seen.iter_mut().zip(&session.classes_seen) {
                *seen |= seen_here;
            }
        }
        facts
    }
}

/// A settings row for a number field, labelled with its name.
fn number_row(ui: &mut egui::Ui, field: NumberField<'_>) -> egui::Response {
    let name = field.name();
    prop_row(ui, name, |ui| ui.add(field))
}

/// What Colour by difference does, for its tooltips.
const DIFFERENCE_HINT: &str = "Colours points by whether both clouds have them or only one \
    does. It compares what's drawn on screen: a point counts as in both when the other cloud \
    draws a point within the tolerance in this view. So it depends on the view, the point \
    size and how much detail has loaded; it isn't a distance between the clouds in 3D.";

/// What Colour by dimension does, for its tooltip.
const DIMENSION_HINT: &str = "Colours points by the value of a dimension the file has, such as \
    intensity or an extra bytes dimension, from dark blue (low) to yellow (high)";

/// What the automatic range is, for its tooltip.
const AUTOMATIC_RANGE_HINT: &str = "Colour from the 2nd to the 98th percentile of the values \
    loaded so far, so a few extreme values don't take the colours from the rest (or over all \
    of them, if there are only a few different values). Untick, or change Min or Max, to set \
    the range yourself.";

/// The Rendering controls: in the Rendering section for the open cloud,
/// and in the settings window, where `cloud` may be `None`. Colour mode and
/// eye-dome lighting ask for commands; the other controls change `settings`
/// directly. The difference legend uses `difference_colors`.
pub(crate) fn rendering_ui(
    ui: &mut egui::Ui,
    settings: &mut ViewSettings,
    cloud: Option<&CloudFacts>,
    difference_colors: DifferenceColors,
    commands: &mut Vec<Command>,
) {
    prop_row(ui, "Colour", |ui| {
        choice_combo(ui, "color_mode", settings.color_mode.label(), |ui| {
            for mode in ColorMode::ALL {
                // With no cloud open, any mode can be the default.
                let (available, why_not) = match mode {
                    ColorMode::Rgb => (
                        cloud.is_none_or(|cloud| cloud.has_rgb),
                        "This file has no colour",
                    ),
                    ColorMode::Difference => (
                        cloud.is_none_or(|cloud| cloud.comparing),
                        nothing_to_compare(cloud),
                    ),
                    ColorMode::Height | ColorMode::Classification | ColorMode::Dimension => {
                        (true, "")
                    }
                };
                let mut option = ui
                    .add_enabled(
                        available,
                        egui::Button::selectable(settings.color_mode == mode, mode.label()),
                    )
                    .on_disabled_hover_text(why_not);
                match mode {
                    ColorMode::Difference => option = option.on_hover_text(DIFFERENCE_HINT),
                    ColorMode::Dimension => option = option.on_hover_text(DIMENSION_HINT),
                    _ => {}
                }
                if option.clicked() {
                    commands.push(Command::SetColorMode(mode));
                }
            }
        })
    });
    if settings.color_mode == ColorMode::Classification
        && let Some(cloud) = cloud
    {
        class_list_ui(ui, &mut settings.shown_classes, &cloud.classes_seen);
    }
    if settings.color_mode == ColorMode::Dimension
        && let Some(cloud) = cloud
        && let Some(dimension) = &cloud.dimension
    {
        dimension_ui(ui, settings, &cloud.dimensions, dimension);
    }
    if settings.color_mode == ColorMode::Difference {
        difference_ui(ui, settings, cloud, difference_colors);
    }
    point_size_ui(ui, settings);

    let mut edl_enabled = settings.edl_enabled;
    let edl = prop_control(ui, "edl_enabled", |ui| {
        ui.checkbox(&mut edl_enabled, "Eye-dome lighting")
            .on_hover_text("Shades points by how much nearer their neighbours are, to show depth.")
    });
    if edl.changed() {
        commands.push(Command::ToggleEdl);
    }
    if settings.edl_enabled {
        number_row(
            ui,
            NumberField::new(&mut settings.edl.strength, ranges::EDL_STRENGTH, "Strength")
                .step(0.1)
                .precision(0.01),
        );
        number_row(
            ui,
            NumberField::new(
                &mut settings.edl.radius_px,
                ranges::EDL_RADIUS,
                "Radius (px)",
            )
            .step(0.1)
            .precision(0.01),
        );
    }
    level_of_detail_ui(ui, &mut settings.lod);
}

/// What the Filters do, for their section header's tooltip.
pub(crate) const FILTERS_HINT: &str = "Draw only the points that pass every filter, whatever they're \
    coloured by. Points that fail one aren't drawn at all, in any view or saved image. A filter \
    of a dimension a cloud doesn't have leaves that cloud's points as they are.";

/// The Filters section, for the open cloud: a row per filter with the
/// dimension it tests, how it compares and the number, a button to remove
/// it, and one to add another, up to [`MAX_FILTERS`]. Filters are of a
/// file's own dimensions, so there's no such section in the settings window.
pub(crate) fn filters_ui(ui: &mut egui::Ui, filters: &mut Vec<PointFilter>, cloud: &CloudFacts) {
    let mut remove = None;
    for (index, filter) in filters.iter_mut().enumerate() {
        if filter_ui(ui, index, filter, cloud) {
            remove = Some(index);
        }
    }
    if let Some(index) = remove {
        filters.remove(index);
    }
    prop_control(ui, "add_filter", |ui| {
        let full = filters.len() >= MAX_FILTERS;
        let add = ui
            .add_enabled(!full, egui::Button::new("Add filter").small())
            .on_hover_text("Add a filter, to draw only the points that pass it")
            .on_disabled_hover_text(format!(
                "At most {MAX_FILTERS} filters apply at once: remove one to add another"
            ));
        if add.clicked() {
            filters.push(new_filter());
        }
    });
}

/// A new filter, which hides nothing yet: classification, which every file
/// has, at least 0.
fn new_filter() -> PointFilter {
    PointFilter {
        dimension: FilterDimension::Classification,
        comparison: Comparison::GreaterOrEqual,
        value: 0.0,
    }
}

/// How a comparison reads in words, for its tooltip.
fn comparison_hint(comparison: Comparison) -> &'static str {
    match comparison {
        Comparison::Greater => "Draw points whose value is greater than the number",
        Comparison::GreaterOrEqual => "Draw points whose value is at least the number",
        Comparison::Less => "Draw points whose value is less than the number",
        Comparison::LessOrEqual => "Draw points whose value is at most the number",
        Comparison::Equal => "Draw points whose value is the number",
        Comparison::NotEqual => "Draw points whose value isn't the number",
    }
}

/// One filter's rows: "Filter n" and its dimension with a button to remove
/// it, then the comparison and the number under them, then which cloud it
/// doesn't apply to, if one lacks its dimension. Returns whether the remove
/// button was clicked.
fn filter_ui(
    ui: &mut egui::Ui,
    index: usize,
    filter: &mut PointFilter,
    cloud: &CloudFacts,
) -> bool {
    let number = index + 1;
    let height = ui.spacing().interact_size.y;
    let gap = ui.spacing().item_spacing.x;
    let mut remove = false;
    ui.push_id(("filter", index), |ui| {
        prop_row(ui, &format!("Filter {number}"), |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - height - gap).max(height);
                let dimension = ui
                    .allocate_ui(egui::vec2(width, height), |ui| {
                        let shown = filter.dimension.label().to_owned();
                        choice_combo(ui, "dimension", shown, |ui| {
                            for dimension in &cloud.filterable {
                                let selected = *dimension == filter.dimension;
                                if ui
                                    .add(egui::Button::selectable(selected, dimension.label()))
                                    .clicked()
                                {
                                    // Comparison and number stay as they were.
                                    filter.dimension = dimension.clone();
                                }
                            }
                        })
                    })
                    .inner
                    .on_hover_text("The dimension this filter tests");
                remove = remove_button(ui, &format!("Remove filter {number}")).clicked();
                dimension
            })
            .inner
        });
        prop_control(ui, "test", |ui| {
            ui.horizontal(|ui| {
                let width = (height * 2.75).round();
                let comparison = filter.comparison;
                let combo = ui
                    .allocate_ui(egui::vec2(width, height), |ui| {
                        choice_combo(ui, "comparison", comparison.label(), |ui| {
                            for option in Comparison::ALL {
                                ui.selectable_value(&mut filter.comparison, option, option.label())
                                    .on_hover_text(comparison_hint(option));
                            }
                        })
                    })
                    .inner
                    .on_hover_text(comparison_hint(comparison));
                name_for_accesskit(ui, &combo, &format!("Filter {number} comparison"));
                let field = ui.add(value_field(filter));
                name_for_accesskit(ui, &field, &format!("Filter {number} value"));
            });
        });
        let missing = cloud
            .shown_filterable
            .iter()
            .find(|(_, filterable)| !filterable.contains(&filter.dimension));
        if let Some((name, _)) = missing {
            let note = format!(
                "{name} has no {}, so this filter doesn't apply to it.",
                filter.dimension.label()
            );
            prop_control(ui, "missing", |ui| {
                ui.add(egui::Label::new(egui::RichText::new(note).weak()).wrap());
            });
        }
    });
    remove
}

/// A filter's number: any finite number can be typed, as the dimension's
/// range isn't known. Dragging spans the classes for classification, else
/// as much again as the number either way (at least 1), so it moves in
/// steps that suit the number's size.
fn value_field(filter: &mut PointFilter) -> NumberField<'_> {
    let (drag_range, step, precision) = match filter.dimension {
        FilterDimension::Classification => (0.0..=255.0, 1.0, 1.0),
        FilterDimension::Scalar(_) => {
            let value = filter.value;
            let reach = value.abs().max(1.0);
            let precision = range_precision(reach);
            (value - reach..=value + reach, precision * 10.0, precision)
        }
    };
    NumberField::new(&mut filter.value, f64::MIN..=f64::MAX, "filter value")
        .drag_range(drag_range)
        .step(step)
        .precision(precision)
        // As typed, not rounded to the precision dragged to.
        .formatter(|value| value.to_string())
        .parser(|text| {
            text.trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
        })
}

/// Names `response`'s widget `name` for AccessKit, for a control with no
/// label of its own beside it.
fn name_for_accesskit(ui: &egui::Ui, response: &egui::Response, name: &str) {
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
}

/// A small square button with a cross, which removes something; `name`
/// labels it for AccessKit and its tooltip.
fn remove_button(ui: &mut egui::Ui, name: &str) -> egui::Response {
    let side = ui.spacing().interact_size.y;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
        }
        let color = if response.hovered() {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let cross = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(side * 0.36));
        let stroke = egui::Stroke::new(1.25, color);
        let painter = ui.painter();
        painter.line_segment([cross.left_top(), cross.right_bottom()], stroke);
        painter.line_segment([cross.right_top(), cross.left_bottom()], stroke);
    }
    response.on_hover_text(name)
}

/// Asks to save the rendering settings as the defaults, in the user
/// settings file at `user_file` if known: a small "Save as defaults" at the
/// foot of the Rendering section, or a full-size button with the command's
/// own title in the settings window.
pub(crate) fn save_defaults_button(
    ui: &mut egui::Ui,
    small: bool,
    user_file: Option<&str>,
    commands: &mut Vec<Command>,
) -> egui::Response {
    let command = Command::Settings(SettingsCommand::SaveDisplayDefaults);
    let hover = match user_file {
        Some(file) => format!("{}, in the user settings file, {file}", command.title()),
        None => format!("{}, in the user settings file", command.title()),
    };
    let button = if small {
        egui::Button::new("Save as defaults").small()
    } else {
        egui::Button::new(command.title())
    };
    let button = ui.add(button).on_hover_text(hover);
    if button.clicked() {
        commands.push(command);
    }
    button
}

/// Point size: Fixed (one size) or Adaptive (a fill factor, with the
/// smallest and largest sizes under Advanced).
fn point_size_ui(ui: &mut egui::Ui, settings: &mut ViewSettings) {
    let mode = &mut settings.point_size_mode;
    prop_row(ui, "Point size", |ui| {
        choice_combo(ui, "point_size_mode", mode.label(), |ui| {
            for option in PointSizeMode::ALL {
                let hint = match option {
                    PointSizeMode::Adaptive => {
                        "Size points by how far apart they are on screen, so surfaces look \
                         filled close up without heaps of overlap far away"
                    }
                    PointSizeMode::Fixed => "Draw every point the same size",
                };
                ui.selectable_value(mode, option, option.label())
                    .on_hover_text(hint);
            }
        })
    });
    match settings.point_size_mode {
        PointSizeMode::Adaptive => {
            number_row(
                ui,
                NumberField::new(&mut settings.adaptive_size.fill, ranges::FILL, "Fill")
                    .step(0.1)
                    .precision(0.01),
            )
            .on_hover_text(
                "Point size as a multiple of the points' spacing on screen. Higher fills \
                 gaps, lower shows single points.",
            );
        }
        PointSizeMode::Fixed => {
            number_row(
                ui,
                NumberField::new(&mut settings.point_size, ranges::POINT_SIZE, "Size (px)")
                    .step(0.5)
                    .precision(0.1),
            );
        }
    }
    if settings.point_size_mode == PointSizeMode::Adaptive {
        let size = &mut settings.adaptive_size;
        Fold::new("adaptive_size_advanced", "Advanced")
            .indented()
            .show(ui, |ui| {
                number_row(
                    ui,
                    NumberField::new(&mut size.min_px, ranges::MIN_POINT_SIZE, "Min (px)")
                        .step(0.5)
                        .precision(0.1)
                        .logarithmic(),
                )
                .on_hover_text(
                    "The smallest points are drawn. Detail finer than this can show isn't \
                     loaded.",
                );
                number_row(
                    ui,
                    NumberField::new(&mut size.max_px, ranges::MAX_POINT_SIZE, "Max (px)")
                        .step(1.0)
                        .precision(0.1)
                        .logarithmic(),
                )
                .on_hover_text("The biggest points are drawn, close up past the finest detail");
            });
        // Keep the range the right way round whichever field moved.
        size.max_px = size.max_px.max(size.min_px);
    }
}

/// How many points to draw and how much detail to load, under a small
/// heading after the settings for how points look.
fn level_of_detail_ui(ui: &mut egui::Ui, lod: &mut LodSettings) {
    ui.separator();
    ui.label(egui::RichText::new("Level of detail").weak());
    number_row(
        ui,
        NumberField::new(&mut lod.point_budget, ranges::POINT_BUDGET, "Point budget")
            .step(1e6)
            .precision(1e4)
            .logarithmic()
            .formatter(|value| format_count(value as u64))
            .parser(parse_count),
    )
    .on_hover_text("The most points to draw at once");
    let spacing_hint = "The target spacing: nodes are refined until their points                         are at most this far apart on screen. Lower means more                         detail, up to the point budget. With adaptive point                         sizes, detail stops where points would be drawn bigger                         than their spacing (2 × Min ÷ Fill).";
    number_row(
        ui,
        NumberField::new(
            &mut lod.target_spacing_px,
            ranges::SPACING_PX,
            "Spacing (px)",
        )
        .step(0.5)
        .precision(0.1)
        .logarithmic(),
    )
    .on_hover_text(spacing_hint);
}

/// A count typed in, as it's shown or as plain digits: `5 M`, `2.5m`,
/// `750 k`, `5000000` or `5,000,000`.
fn parse_count(text: &str) -> Option<f64> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ',' | '_'))
        .collect::<String>()
        .to_lowercase();
    let (number, scale) = match text.strip_suffix('m') {
        Some(number) => (number, 1e6),
        None => match text.strip_suffix('k') {
            Some(number) => (number, 1e3),
            None => (text.as_str(), 1.0),
        },
    };
    let value = number.parse::<f64>().ok()? * scale;
    value.is_finite().then_some(value.round())
}

/// Why there's nothing to colour by difference: no second cloud, or one of
/// them hidden.
fn nothing_to_compare(cloud: Option<&CloudFacts>) -> &'static str {
    match cloud {
        Some(cloud) if cloud.names.is_some() => {
            "Show both layers to compare them. Until then, points are coloured by height."
        }
        _ => {
            "Open a second cloud to compare with (File > Compare with file…). Until then, \
             points are coloured by height."
        }
    }
}

/// Colour by difference's tolerances, and a legend, or why there's nothing
/// to compare, under the Colour drop-down.
fn difference_ui(
    ui: &mut egui::Ui,
    settings: &mut ViewSettings,
    cloud: Option<&CloudFacts>,
    colors: DifferenceColors,
) {
    match cloud {
        Some(cloud) if !cloud.comparing => {
            prop_control(ui, "difference_none", |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(nothing_to_compare(Some(cloud))).weak())
                        .wrap(),
                );
            });
        }
        _ => difference_legend_ui(ui, cloud, colors),
    }
    let difference = &mut settings.difference;
    number_row(
        ui,
        NumberField::new(
            &mut difference.tolerance_px,
            ranges::DIFFERENCE_TOLERANCE_PX,
            "Tolerance (px)",
        )
        .step(0.5)
        .precision(0.1),
    )
    .on_hover_text(
        "How far apart on screen the two clouds' points may be and still count as in both. \
         0 means the same pixel.",
    );
    prop_control(ui, "difference_depth_enabled", |ui| {
        ui.checkbox(&mut difference.depth_enabled, "Match depth")
            .on_hover_text(
                "Also require the other cloud's point to be about as far away. Without this, \
                 a point counts as in both even when the other cloud's is far behind it, such \
                 as the ground under a tree that's gone.",
            )
    });
    if difference.depth_enabled {
        number_row(
            ui,
            NumberField::new(
                &mut difference.depth_tolerance,
                ranges::DIFFERENCE_DEPTH,
                "Depth (m)",
            )
            .step(0.1)
            .precision(0.01)
            .logarithmic(),
        )
        .on_hover_text("How much nearer or further the other cloud's point may be, in metres");
    }
}

/// Colour by dimension's controls, under the Colour drop-down: which of
/// `dimensions` to colour by, whether its range is automatic, the range's
/// ends (showing the automatic range while it is; changing either sets it by
/// hand), and which cloud is drawn grey for not having it.
fn dimension_ui(
    ui: &mut egui::Ui,
    settings: &mut ViewSettings,
    dimensions: &[ScalarDimension],
    facts: &DimensionFacts,
) {
    prop_row(ui, "Dimension", |ui| {
        choice_combo(ui, "dimension", facts.dimension.label(), |ui| {
            for dimension in dimensions {
                let selected = *dimension == facts.dimension;
                if ui
                    .add(egui::Button::selectable(selected, dimension.label()))
                    .clicked()
                {
                    settings.choose_dimension(dimension.clone());
                }
            }
        })
    });
    let mut automatic = settings.dimension_range.is_none();
    let toggled = prop_control(ui, "dimension_automatic_range", |ui| {
        ui.checkbox(&mut automatic, "Automatic range")
            .on_hover_text(AUTOMATIC_RANGE_HINT)
    })
    .changed();
    if toggled {
        // Unticked: keep the range as it is, to change by hand.
        settings.dimension_range = (!automatic).then_some(facts.range);
    }
    let [mut low, mut high] = facts.range;
    // Dragging spans the values seen, and whatever was typed beyond them.
    let [first, last] = facts.values.map_or(facts.range, |values| values.extent);
    let span = (first.min(low).min(high), last.max(low).max(high));
    let precision = range_precision(high - low);
    let mut changed = false;
    for (value, name) in [(&mut low, "Min"), (&mut high, "Max")] {
        changed |= number_row(
            ui,
            NumberField::new(value, span.0..=span.1, name)
                .step(precision * 10.0)
                .precision(precision),
        )
        .changed();
    }
    if changed {
        settings.dimension_range = Some([low, high]);
    }
    if let Some(missing) = &facts.missing {
        prop_control(ui, "dimension_missing", |ui| {
            ui.add(egui::Label::new(egui::RichText::new(missing).weak()).wrap());
        });
    }
}

/// What a colour range `span` wide is shown and dragged to: the power of
/// ten from a hundredth to a thousandth of it.
fn range_precision(span: f64) -> f64 {
    let span = span.abs().max(1e-9);
    10_f64.powf(span.log10().floor() - 2.0)
}

/// A swatch and name for each kind of point Colour by difference shows.
fn difference_legend_ui(ui: &mut egui::Ui, cloud: Option<&CloudFacts>, colors: DifferenceColors) {
    let names = cloud.and_then(|cloud| cloud.names.as_ref());
    let only_in = |slot: &str, name: Option<&String>| match name {
        Some(name) => format!("Only in {slot} ({name})"),
        None => format!("Only in {slot}"),
    };
    let rows = [
        (Difference::Both, "Both".to_owned()),
        (Difference::AOnly, only_in("A", names.map(|names| &names.a))),
        (Difference::BOnly, only_in("B", names.map(|names| &names.b))),
    ];
    prop_control(ui, "difference_legend", |ui| {
        for (kind, label) in rows {
            let [r, g, b] = colors.of(kind);
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::from_rgb(r, g, b), "■");
                ui.add(egui::Label::new(label).truncate())
                    .on_hover_text(DIFFERENCE_HINT);
            });
        }
    });
}

/// A checkbox, swatch and name for each class seen so far, in the control
/// column under the Colour drop-down: unticking one hides its points, while
/// colouring by class. All and None tick or untick every class, seen or not.
fn class_list_ui(ui: &mut egui::Ui, shown: &mut ClassMask, classes_seen: &[bool; 256]) {
    prop_control(ui, "class_legend", |ui| {
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new("All").small())
                .on_hover_text("Show every class")
                .clicked()
            {
                *shown = ClassMask::ALL;
            }
            if ui
                .add(egui::Button::new("None").small())
                .on_hover_text("Hide every class")
                .clicked()
            {
                *shown = ClassMask::NONE;
            }
        });
        for class in (0..=u8::MAX).filter(|&class| classes_seen[usize::from(class)]) {
            let mut ticked = shown.shows(class);
            let label = class_label(ui, class);
            if ui
                .checkbox(&mut ticked, label)
                .on_hover_text("Untick to hide this class's points")
                .changed()
            {
                shown.set(class, ticked);
            }
        }
    })
}

/// A class's swatch, then its number and name. Only the swatch is coloured:
/// dark classes would be hard to read.
fn class_label(ui: &egui::Ui, class: u8) -> egui::text::LayoutJob {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let [r, g, b] = classification::color(class);
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "■",
        0.0,
        egui::TextFormat::simple(font.clone(), legend_color([r, g, b, 1.0])),
    );
    job.append(
        &format!(" {class} {}", classification::name(class)),
        0.0,
        // Filled in with the checkbox's own text colour.
        egui::TextFormat::simple(font, egui::Color32::PLACEHOLDER),
    );
    job
}

#[cfg(test)]
mod tests {
    use super::{new_filter, parse_count};
    use crate::filter::{Comparison, FilterDimension};

    #[test]
    fn parse_count_should_read_counts_as_shown_and_as_digits() {
        assert_eq!(parse_count("5.00 M"), Some(5e6));
        assert_eq!(parse_count("2.5m"), Some(2.5e6));
        assert_eq!(parse_count("750 k"), Some(750e3));
        assert_eq!(parse_count("5,000,000"), Some(5e6));
        assert_eq!(parse_count("lots"), None);
    }

    #[test]
    fn new_filter_should_test_the_class_and_hide_nothing() {
        let added = new_filter();
        assert_eq!(added.dimension, FilterDimension::Classification);
        assert_eq!(added.comparison, Comparison::GreaterOrEqual);
        assert_eq!(added.value, 0.0);
        // Every class is at least 0.
        assert!((0..=255).all(|class| added.keeps(f64::from(class))));
    }
}
