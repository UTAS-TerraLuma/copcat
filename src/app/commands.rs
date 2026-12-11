//! Everything the user can ask the viewer to do from a button, a menu or a
//! shortcut, as one [`Command`] type with a single dispatcher
//! ([`ViewerApp::run`](super::ViewerApp::run)).
//!
//! Each command has metadata ([`CommandInfo`]): a stable id, a title for
//! people and an optional default shortcut. [`Command::all`] lists every
//! command that needs no argument, so a settings file (or a tool) can name
//! any of them by id, and [`Keymap`] maps shortcuts to commands by id, so a
//! settings file can rebind them. The command palette lists only a curated
//! subset, [`Command::palette`]: the rest (modes, subcloud tools, the views
//! from each side) have buttons or shortcuts of their own.

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers};

use crate::camera::{Projection, ViewPreset};
use crate::cloud::{CloudSlot, LayerId, PerCloud};
use crate::subcloud::ShapeKind;

use super::Mode;
use super::connectors::NewSource;
use super::settings::ColorMode;
use super::survey::PointRef;

/// Something the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    /// Open a COPC file path or URL.
    OpenSource(String),
    /// Choose a file to open.
    OpenFileDialog,
    /// Type a URL or path to open, in the command palette.
    OpenUrlDialog,
    /// List the data sources in the command palette, to browse one or add
    /// a STAC source.
    BrowseSources,
    /// Open a COPC file path or URL beside the others and compare the cloud
    /// shown with it, in place of any cloud compared already.
    CompareSource(String),
    /// Choose a file to compare with the cloud shown.
    CompareWithFile,
    /// Type a URL or path to compare with the cloud shown, in the command
    /// palette.
    CompareWithUrl,
    /// Stop comparing: show A alone. B stays open.
    CloseComparison,
    /// Show or hide one of the two clouds compared (A alone, if only it is
    /// drawn).
    ToggleLayer(CloudSlot),
    /// Show this open cloud alone.
    ShowLayer(LayerId),
    /// Show the next open cloud alone, in the Layers section's order.
    NextLayer,
    /// Show the open cloud before this one alone.
    PreviousLayer,
    /// List the open clouds in the command palette, to show one.
    PickLayer,
    /// Close this layer, or stop opening it.
    CloseLayer(LayerId),
    /// Close the cloud shown (A, while comparing).
    CloseCurrentLayer,
    /// Hide every raster layer if any is shown, else show them all.
    ToggleRasters,
    /// Untick every height raster's profile line if any is ticked, else
    /// tick them all.
    ToggleProfileLines,
    /// Compare two open clouds: draw `a` and `b` together.
    ComparePair(PerCloud<LayerId>),
    /// List the other open clouds in the command palette, to compare the
    /// one shown with one.
    PickComparison,
    /// Switch modes. Subcloud mode returns to the last subcloud drawn.
    SetMode(Mode),
    /// Pick a subcloud tool: the next drag on the explore view draws this
    /// shape, then shows just the points inside it.
    SubcloudTool(ShapeKind),
    /// Put the subcloud tool down without drawing.
    CancelSubcloudTool,
    /// Drop the subcloud and go back to Explore mode, its camera where it
    /// was.
    CloseSubcloud,
    /// Pick up the measure tool, or put it down: clicks on the 3D view
    /// measure between points.
    MeasureTool,
    /// Remove every measurement.
    ClearMeasurements,
    /// Look along one of the 3D view camera's axes.
    SetView(ViewPreset),
    SetProjection(Projection),
    ToggleProjection,
    /// Point the 3D view back at the whole cloud, or at the subcloud.
    ResetView,
    /// Turn eye-dome lighting on or off.
    ToggleEdl,
    /// Turn the grid behind the points in orthographic views on or off.
    ToggleGrid,
    /// Turn the card of the point under the pointer on or off.
    ToggleHoverInfo,
    SetColorMode(ColorMode),
    /// Remove every filter, so all points are drawn again.
    ClearFilters,
    /// Save the 3D view as a PNG, once the detail for it has loaded.
    SaveImage,
    /// Copy a `copcat render` command for the 3D view.
    CopyCommandLine,
    /// Ask again for the nodes that failed to load.
    RetryFailedNodes,
    /// Show or hide the Diagnostics section.
    ToggleDiagnostics,
    /// Show the command palette, listing the commands in
    /// [`Command::palette`].
    ShowCommands,
    /// Show quick open: sources to open, and ways to open more.
    QuickOpen,
    /// Open the settings window, or open, reload or save the settings files.
    Settings(SettingsCommand),
    /// Show the built-in theme with this id, for now: the theme selector
    /// previews the theme under its selection with this.
    PreviewTheme(&'static str),
    /// Switch to the built-in theme with this id and save it to the user
    /// settings file.
    SetTheme(&'static str),
    /// Browse, add or remove data sources (connectors).
    Connector(ConnectorCommand),
    /// Choose a CSV file of survey points to add over the cloud.
    AddPointsDialog,
    /// Type or paste the path of a CSV file of survey points, in the
    /// command palette.
    AddPointsFromPath,
    /// Read the CSV file at this path and ask which columns hold what, to
    /// add its points as a layer.
    AddPoints(String),
    /// Show or hide the survey points panel.
    TogglePointsPanel,
    /// Look closely at a survey point in Explore mode, and select it.
    ZoomToPoint(PointRef),
}

/// What to do with data sources (see `super::connectors`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConnectorCommand {
    /// Ask for a STAC catalog's URL and a name, then save it.
    AddStac,
    /// Choose a data source to remove from the user settings.
    Remove,
    /// Add a data source to the user settings file.
    Save(NewSource),
    /// Remove the data source with this name from the user settings file.
    Delete(String),
    /// Delete the data sources' listings and thumbnails kept on disk.
    ClearCache,
}

/// What to do with the settings files (see `crate::config`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsCommand {
    /// Show the settings window.
    OpenWindow,
    /// Open the user settings file, creating it if it's missing.
    OpenUser,
    /// Open the workspace settings file, creating it if it's missing.
    OpenWorkspace,
    /// Read the settings files again and apply them.
    Reload,
    /// Write the rendering (display and performance) settings into the user
    /// file.
    SaveDisplayDefaults,
    /// List the themes in the palette, previewing the one selected.
    SelectTheme,
}

impl SettingsCommand {
    pub(crate) const ALL: [Self; 6] = [
        Self::OpenWindow,
        Self::OpenUser,
        Self::OpenWorkspace,
        Self::Reload,
        Self::SaveDisplayDefaults,
        Self::SelectTheme,
    ];
}

/// What people and settings files know a command by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandInfo {
    /// Stable, for settings files: dotted lowercase, never reused.
    pub(crate) id: &'static str,
    /// For menus and a command palette.
    pub(crate) title: &'static str,
    pub(crate) default_shortcut: Option<KeyboardShortcut>,
}

const fn key(key: Key) -> Option<KeyboardShortcut> {
    Some(KeyboardShortcut::new(Modifiers::NONE, key))
}

/// Ctrl, or Cmd on a Mac, with `key`.
const fn command_key(key: Key) -> Option<KeyboardShortcut> {
    Some(KeyboardShortcut::new(Modifiers::COMMAND, key))
}

const fn info(
    id: &'static str,
    title: &'static str,
    default_shortcut: Option<KeyboardShortcut>,
) -> CommandInfo {
    CommandInfo {
        id,
        title,
        default_shortcut,
    }
}

impl Command {
    /// Every command that needs no argument: what a settings file's
    /// keybindings can name. Leaves out [`Command::OpenSource`] and
    /// [`Command::CompareSource`], which need a source, those that need a
    /// layer ([`Command::ShowLayer`], [`Command::CloseLayer`] and
    /// [`Command::ComparePair`]),
    /// [`Command::AddPoints`], which needs a path, and
    /// [`Command::ZoomToPoint`], which needs a point.
    pub(crate) fn all() -> Vec<Self> {
        let mut commands = vec![
            Self::OpenFileDialog,
            Self::OpenUrlDialog,
            Self::BrowseSources,
            Self::CompareWithFile,
            Self::CompareWithUrl,
            Self::CloseComparison,
        ];
        commands.extend(CloudSlot::ALL.map(Self::ToggleLayer));
        commands.extend([
            Self::NextLayer,
            Self::PreviousLayer,
            Self::PickLayer,
            Self::PickComparison,
            Self::CloseCurrentLayer,
            Self::ToggleRasters,
            Self::ToggleProfileLines,
        ]);
        commands.extend([Self::SetMode(Mode::Explore), Self::SetMode(Mode::Subcloud)]);
        commands.extend(ShapeKind::ALL.map(Self::SubcloudTool));
        commands.extend([Self::CancelSubcloudTool, Self::CloseSubcloud]);
        commands.extend([Self::MeasureTool, Self::ClearMeasurements]);
        commands.extend(ViewPreset::ALL.map(Self::SetView));
        commands.extend([
            Self::SetProjection(Projection::Perspective),
            Self::SetProjection(Projection::Orthographic),
            Self::ToggleProjection,
            Self::ResetView,
            Self::ToggleEdl,
            Self::ToggleGrid,
            Self::ToggleHoverInfo,
        ]);
        commands.extend(ColorMode::ALL.map(Self::SetColorMode));
        commands.extend([
            Self::ClearFilters,
            Self::SaveImage,
            Self::CopyCommandLine,
            Self::RetryFailedNodes,
            Self::ToggleDiagnostics,
            Self::ShowCommands,
            Self::QuickOpen,
        ]);
        commands.extend(SettingsCommand::ALL.map(Self::Settings));
        commands.extend(
            [
                ConnectorCommand::AddStac,
                ConnectorCommand::Remove,
                ConnectorCommand::ClearCache,
            ]
            .map(Self::Connector),
        );
        commands.extend([
            Self::AddPointsDialog,
            Self::AddPointsFromPath,
            Self::TogglePointsPanel,
        ]);
        commands
    }

    /// The commands the command palette lists, in its order: a curated
    /// subset of [`Command::all`]. The rest still have ids and shortcuts,
    /// but are reached from their own buttons (modes, subcloud tools, the
    /// gizmo's views from each side) or keys.
    pub(crate) fn palette() -> Vec<Self> {
        let mut commands = vec![
            Self::QuickOpen,
            Self::OpenFileDialog,
            Self::OpenUrlDialog,
            Self::BrowseSources,
            Self::AddPointsDialog,
            Self::AddPointsFromPath,
            Self::TogglePointsPanel,
            Self::NextLayer,
            Self::PreviousLayer,
            Self::PickLayer,
            Self::CloseCurrentLayer,
            Self::CompareWithFile,
            Self::CompareWithUrl,
            Self::PickComparison,
            Self::CloseComparison,
            Self::ToggleLayer(CloudSlot::A),
            Self::ToggleLayer(CloudSlot::B),
            Self::ToggleRasters,
            Self::ToggleProfileLines,
            Self::SetProjection(Projection::Perspective),
            Self::SetProjection(Projection::Orthographic),
            Self::ToggleProjection,
            Self::ResetView,
            Self::ToggleEdl,
            Self::ToggleGrid,
            Self::ToggleHoverInfo,
            Self::MeasureTool,
            Self::ClearMeasurements,
        ];
        commands.extend(ColorMode::ALL.map(Self::SetColorMode));
        commands.extend([
            Self::ClearFilters,
            Self::SaveImage,
            Self::CopyCommandLine,
            Self::RetryFailedNodes,
            Self::ToggleDiagnostics,
        ]);
        commands.extend(
            [
                SettingsCommand::OpenWindow,
                SettingsCommand::OpenUser,
                SettingsCommand::OpenWorkspace,
                SettingsCommand::Reload,
                SettingsCommand::SaveDisplayDefaults,
                SettingsCommand::SelectTheme,
            ]
            .map(Self::Settings),
        );
        commands.extend(
            [
                ConnectorCommand::AddStac,
                ConnectorCommand::Remove,
                ConnectorCommand::ClearCache,
            ]
            .map(Self::Connector),
        );
        commands
    }

    /// The argument-free command with this id, as a settings file or
    /// palette names it.
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::all().into_iter().find(|command| command.id() == id)
    }

    pub(crate) fn id(&self) -> &'static str {
        self.info().id
    }

    pub(crate) fn title(&self) -> &'static str {
        self.info().title
    }

    pub(crate) fn info(&self) -> CommandInfo {
        match self {
            Self::OpenSource(_) => info("file.open_source", "Open source", None),
            Self::OpenFileDialog => info("file.open", "Open file…", None),
            Self::OpenUrlDialog => info("file.open_url", "Open URL…", None),
            Self::BrowseSources => info("sources.list", "Browse STAC sources…", None),
            Self::CompareSource(_) => info("compare.open_source", "Compare with source", None),
            Self::CompareWithFile => info("compare.open", "Compare with file…", None),
            Self::CompareWithUrl => info("compare.open_url", "Compare with URL…", None),
            Self::CloseComparison => info("compare.close", "Close comparison", None),
            Self::ToggleLayer(CloudSlot::A) => {
                info("layers.toggle_a", "Show or hide cloud A", None)
            }
            Self::ToggleLayer(CloudSlot::B) => {
                info("layers.toggle_b", "Show or hide cloud B", None)
            }
            Self::ShowLayer(_) => info("layers.show", "Show cloud", None),
            Self::NextLayer => info(
                "layers.next",
                "Next cloud",
                Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Tab)),
            ),
            Self::PreviousLayer => info(
                "layers.previous",
                "Previous cloud",
                Some(KeyboardShortcut::new(
                    Modifiers::COMMAND.plus(Modifiers::SHIFT),
                    Key::Tab,
                )),
            ),
            Self::PickLayer => info("layers.pick", "Switch to cloud…", None),
            Self::CloseLayer(_) => info("layers.close", "Close cloud", None),
            Self::CloseCurrentLayer => info("layers.close_current", "Close the cloud shown", None),
            Self::ToggleRasters => info("layers.toggle_rasters", "Show or hide rasters", None),
            Self::ToggleProfileLines => info(
                "layers.toggle_profile_lines",
                "Show or hide profile lines",
                None,
            ),
            Self::ComparePair(_) => info("compare.pair", "Compare two clouds", None),
            Self::PickComparison => info("compare.with_open", "Compare with an open cloud…", None),
            Self::SetMode(Mode::Explore) => info("mode.explore", "Explore mode", None),
            Self::SetMode(Mode::Subcloud) => info("mode.subcloud", "Return to the subcloud", None),
            Self::SubcloudTool(ShapeKind::Line) => {
                info("subcloud.tool_line", "Draw a line subcloud", None)
            }
            Self::SubcloudTool(ShapeKind::Circle) => {
                info("subcloud.tool_circle", "Draw a circle subcloud", None)
            }
            Self::SubcloudTool(ShapeKind::Square) => {
                info("subcloud.tool_square", "Draw a square subcloud", None)
            }
            // Esc also cancels, while a tool is picked.
            Self::CancelSubcloudTool => {
                info("subcloud.cancel_tool", "Cancel the subcloud tool", None)
            }
            Self::CloseSubcloud => info("subcloud.close", "Close the subcloud", None),
            // Esc also puts it down, while it's picked.
            Self::MeasureTool => info("measure.tool", "Measure distances and heights", key(Key::M)),
            Self::ClearMeasurements => info("measure.clear", "Clear measurements", None),
            // Numpad-style view keys, as in Blender, with Ctrl for the
            // opposite view.
            Self::SetView(preset) => match preset {
                ViewPreset::Top => info("view.top", "View from top", key(Key::Num7)),
                ViewPreset::Bottom => {
                    info("view.bottom", "View from bottom", command_key(Key::Num7))
                }
                ViewPreset::Front => info("view.front", "View from front", key(Key::Num1)),
                ViewPreset::Back => info("view.back", "View from back", command_key(Key::Num1)),
                ViewPreset::Right => info("view.right", "View from right", key(Key::Num3)),
                ViewPreset::Left => info("view.left", "View from left", command_key(Key::Num3)),
            },
            Self::SetProjection(Projection::Perspective) => {
                info("view.perspective", "Perspective projection", None)
            }
            Self::SetProjection(Projection::Orthographic) => {
                info("view.orthographic", "Orthographic projection", None)
            }
            Self::ToggleProjection => info(
                "view.toggle_projection",
                "Toggle perspective / orthographic",
                key(Key::Num5),
            ),
            Self::ResetView => info("view.reset", "Reset view", None),
            Self::ToggleEdl => info("display.toggle_edl", "Toggle eye-dome lighting", None),
            Self::ToggleGrid => info(
                "display.toggle_grid",
                "Toggle grid in orthographic views",
                None,
            ),
            Self::ToggleHoverInfo => {
                info("view.toggle_hover_info", "Toggle point info on hover", None)
            }
            Self::SetColorMode(ColorMode::Height) => {
                info("display.color_height", "Colour by height", None)
            }
            Self::SetColorMode(ColorMode::Rgb) => info("display.color_rgb", "Colour by RGB", None),
            Self::SetColorMode(ColorMode::Classification) => {
                info("display.color_class", "Colour by classification", None)
            }
            Self::SetColorMode(ColorMode::Dimension) => info(
                "display.color_dimension",
                "Colour by dimension (intensity, …)",
                None,
            ),
            Self::SetColorMode(ColorMode::Difference) => info(
                "display.color_difference",
                "Colour by difference between the clouds",
                None,
            ),
            Self::ClearFilters => info("display.clear_filters", "Clear filters", None),
            Self::SaveImage => info("export.save_image", "Save image…", command_key(Key::S)),
            Self::CopyCommandLine => info("export.copy_command", "Copy render command", None),
            Self::RetryFailedNodes => info("view.retry_failed_nodes", "Retry failed nodes", None),
            Self::ToggleDiagnostics => info(
                "view.toggle_diagnostics",
                "Toggle diagnostics",
                Some(KeyboardShortcut::new(
                    Modifiers::COMMAND.plus(Modifiers::SHIFT),
                    Key::D,
                )),
            ),
            Self::ShowCommands => info("palette.commands", "Command palette", command_key(Key::P)),
            Self::QuickOpen => info("palette.open", "Quick open…", command_key(Key::O)),
            Self::Settings(command) => match command {
                SettingsCommand::OpenWindow => info("settings.open", "Settings…", None),
                SettingsCommand::OpenUser => info("settings.open_user", "Open user settings", None),
                SettingsCommand::OpenWorkspace => {
                    info("settings.open_workspace", "Open workspace settings", None)
                }
                SettingsCommand::Reload => info("settings.reload", "Reload settings", None),
                SettingsCommand::SaveDisplayDefaults => info(
                    "settings.save_display_defaults",
                    "Save current rendering settings as defaults",
                    None,
                ),
                SettingsCommand::SelectTheme => {
                    info("settings.select_theme", "Select theme…", None)
                }
            },
            Self::PreviewTheme(_) => info("settings.preview_theme", "Preview theme", None),
            Self::SetTheme(_) => info("settings.set_theme", "Set theme", None),
            Self::Connector(command) => match command {
                ConnectorCommand::AddStac => info("sources.add_stac", "Add STAC source…", None),
                ConnectorCommand::Remove => info("sources.remove", "Remove STAC source…", None),
                ConnectorCommand::ClearCache => {
                    info("sources.clear_cache", "Clear data source cache", None)
                }
                ConnectorCommand::Save(_) => info("sources.save", "Save data source", None),
                ConnectorCommand::Delete(_) => info("sources.delete", "Delete data source", None),
            },
            Self::AddPointsDialog => info("points.add", "Add survey points…", None),
            Self::AddPointsFromPath => {
                info("points.add_path", "Add survey points from path…", None)
            }
            Self::AddPoints(_) => info("points.add_file", "Add survey points from a file", None),
            Self::TogglePointsPanel => {
                info("view.toggle_points", "Toggle survey points panel", None)
            }
            Self::ZoomToPoint(_) => info("points.zoom_to", "Zoom to survey point", None),
        }
    }
}

/// Which shortcut runs which command. Starts from the default shortcuts;
/// [`Keymap::bind`] changes them by command id.
#[derive(Clone, Debug)]
pub(crate) struct Keymap {
    /// Kept with shortcuts using more modifiers first: egui ignores extra
    /// Shift and Alt when matching, so Ctrl+Shift+D must be tried before
    /// Ctrl+D.
    bindings: Vec<(KeyboardShortcut, Command)>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut keymap = Self {
            bindings: Vec::new(),
        };
        for command in Command::all() {
            if let Some(shortcut) = command.info().default_shortcut {
                keymap.insert(shortcut, command);
            }
        }
        keymap
    }
}

impl Keymap {
    /// Runs the command with `id` on `shortcut`, or on nothing if `None`,
    /// in place of its old shortcut. A command already on `shortcut` loses
    /// it. Returns false if no argument-free command has that id.
    pub(crate) fn bind(&mut self, id: &str, shortcut: Option<KeyboardShortcut>) -> bool {
        let Some(command) = Command::from_id(id) else {
            return false;
        };
        self.bindings
            .retain(|(bound, bound_command)| bound_command.id() != id && Some(*bound) != shortcut);
        if let Some(shortcut) = shortcut {
            self.insert(shortcut, command);
        }
        true
    }

    /// The shortcut that runs the command with `id`, if any.
    pub(crate) fn shortcut(&self, id: &str) -> Option<KeyboardShortcut> {
        self.bindings
            .iter()
            .find(|(_, command)| command.id() == id)
            .map(|(shortcut, _)| *shortcut)
    }

    /// The commands whose shortcuts were pressed this frame, consuming
    /// those key presses.
    pub(crate) fn consume(&self, input: &mut egui::InputState) -> Vec<Command> {
        self.bindings
            .iter()
            .filter(|(shortcut, _)| input.consume_shortcut(shortcut))
            .map(|(_, command)| command.clone())
            .collect()
    }

    fn insert(&mut self, shortcut: KeyboardShortcut, command: Command) {
        let at = self
            .bindings
            .partition_point(|(bound, _)| modifier_count(bound) >= modifier_count(&shortcut));
        self.bindings.insert(at, (shortcut, command));
    }
}

fn modifier_count(shortcut: &KeyboardShortcut) -> usize {
    let held = shortcut.modifiers;
    // `command` is Ctrl, or Cmd on a Mac, so the three count as one.
    [
        held.alt,
        held.shift,
        held.ctrl || held.mac_cmd || held.command,
    ]
    .into_iter()
    .filter(|&held| held)
    .count()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn every_command() -> Vec<Command> {
        let mut commands = Command::all();
        commands.push(Command::OpenSource("site.copc.laz".to_owned()));
        commands.push(Command::CompareSource("other.copc.laz".to_owned()));
        commands.push(Command::ShowLayer(LayerId(0)));
        commands.push(Command::CloseLayer(LayerId(0)));
        commands.push(Command::ComparePair(PerCloud {
            a: LayerId(0),
            b: LayerId(1),
        }));
        commands.push(Command::PreviewTheme("graphite-light"));
        commands.push(Command::SetTheme("graphite-light"));
        commands.extend(
            [
                ConnectorCommand::Save(NewSource {
                    name: "S".to_owned(),
                    kind: super::super::connectors::SourceKind::Stac("https://s/".to_owned()),
                }),
                ConnectorCommand::Delete("S".to_owned()),
            ]
            .map(Command::Connector),
        );
        commands.push(Command::AddPoints("rover.csv".to_owned()));
        commands.push(Command::ZoomToPoint(PointRef { layer: 0, index: 0 }));
        commands
    }

    #[test]
    fn command_ids_should_be_unique() {
        let commands = every_command();
        let ids: HashSet<_> = commands.iter().map(Command::id).collect();
        assert_eq!(ids.len(), commands.len());
    }

    #[test]
    fn every_command_should_have_a_title() {
        for command in every_command() {
            assert!(!command.title().trim().is_empty(), "{command:?}");
        }
    }

    #[test]
    fn command_ids_should_be_dotted_lowercase() {
        for command in every_command() {
            let id = command.id();
            let well_formed = id.contains('.')
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_');
            assert!(well_formed, "{id}");
        }
    }

    #[test]
    fn default_shortcuts_should_be_unique() {
        let shortcuts: Vec<_> = Command::all()
            .iter()
            .filter_map(|command| command.info().default_shortcut)
            .collect();
        let unique: HashSet<_> = shortcuts.iter().collect();
        assert_eq!(unique.len(), shortcuts.len());
    }

    #[test]
    fn from_id_should_find_every_listed_command() {
        for command in Command::all() {
            assert_eq!(Command::from_id(command.id()), Some(command));
        }
    }

    #[test]
    fn from_id_should_not_find_open_source() {
        assert_eq!(Command::from_id("file.open_source"), None);
        assert_eq!(Command::from_id("compare.open_source"), None);
    }

    #[test]
    fn the_palette_should_list_the_comparison_commands() {
        for id in [
            "compare.open",
            "compare.open_url",
            "compare.close",
            "layers.toggle_a",
            "layers.toggle_b",
        ] {
            let command = Command::from_id(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(in_palette(&command), "{id} isn't listed");
        }
    }

    #[test]
    fn the_palette_should_list_switching_between_clouds() {
        for id in [
            "layers.next",
            "layers.previous",
            "layers.pick",
            "layers.close_current",
            "compare.with_open",
        ] {
            let command = Command::from_id(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(in_palette(&command), "{id} isn't listed");
        }
    }

    #[test]
    fn ctrl_tab_should_show_the_next_cloud_and_ctrl_shift_tab_the_previous() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.shortcut("layers.next"),
            Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Tab))
        );
        assert_eq!(
            keymap.shortcut("layers.previous"),
            Some(KeyboardShortcut::new(
                Modifiers::COMMAND.plus(Modifiers::SHIFT),
                Key::Tab
            ))
        );
    }

    #[test]
    fn m_should_toggle_the_measure_tool_from_the_palette_too() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.shortcut("measure.tool"),
            Some(KeyboardShortcut::new(Modifiers::NONE, Key::M))
        );
        for id in ["measure.tool", "measure.clear"] {
            let command = Command::from_id(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(in_palette(&command), "{id} isn't listed");
        }
    }

    #[test]
    fn keymap_should_start_with_the_default_shortcuts() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.shortcut("view.top"),
            Some(KeyboardShortcut::new(Modifiers::NONE, Key::Num7))
        );
    }

    #[test]
    fn keymap_should_try_shortcuts_with_more_modifiers_first() {
        let counts: Vec<_> = Keymap::default()
            .bindings
            .iter()
            .map(|(shortcut, _)| modifier_count(shortcut))
            .collect();
        assert!(counts.is_sorted_by(|a, b| a >= b), "{counts:?}");
    }

    #[test]
    fn bind_should_move_a_command_to_a_new_shortcut() {
        let mut keymap = Keymap::default();
        let f5 = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
        assert!(keymap.bind("view.reset", Some(f5)));
        assert_eq!(keymap.shortcut("view.reset"), Some(f5));
    }

    #[test]
    fn bind_should_take_the_shortcut_from_another_command() {
        let mut keymap = Keymap::default();
        let num7 = KeyboardShortcut::new(Modifiers::NONE, Key::Num7);
        keymap.bind("view.reset", Some(num7));
        assert_eq!(keymap.shortcut("view.top"), None);
    }

    #[test]
    fn bind_should_reject_an_unknown_id() {
        assert!(!Keymap::default().bind("view.nonsense", None));
    }

    fn in_palette(command: &Command) -> bool {
        Command::palette().contains(command)
    }

    #[test]
    fn ctrl_p_should_show_the_command_palette_and_ctrl_o_quick_open() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.shortcut("palette.commands"),
            Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::P))
        );
        assert_eq!(
            keymap.shortcut("palette.open"),
            Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::O))
        );
        // Quick open is the way to open a file or URL by key.
        assert_eq!(keymap.shortcut("file.open"), None);
        assert_eq!(keymap.shortcut("file.open_url"), None);
        assert_eq!(keymap.shortcut("settings.open"), None);
    }

    #[test]
    fn the_palette_should_list_a_subset_of_every_command_once() {
        let all = Command::all();
        let listed = Command::palette();
        for command in &listed {
            assert!(all.contains(command), "{command:?} isn't in Command::all");
        }
        let ids: HashSet<_> = listed.iter().map(Command::id).collect();
        assert_eq!(ids.len(), listed.len(), "listed twice");
        assert_eq!(listed[0], Command::QuickOpen, "quick open comes first");
    }

    #[test]
    fn the_palette_should_leave_out_modes_tools_side_views_and_itself() {
        let unlisted = [
            "mode.explore",
            "mode.subcloud",
            "subcloud.tool_line",
            "subcloud.tool_circle",
            "subcloud.tool_square",
            "subcloud.cancel_tool",
            "subcloud.close",
            "view.top",
            "view.bottom",
            "view.front",
            "view.back",
            "view.right",
            "view.left",
            "palette.commands",
        ];
        for id in unlisted {
            let command = Command::from_id(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(!in_palette(&command), "{id} is listed");
        }
        // Every other argument-free command is listed.
        for command in Command::all() {
            assert_eq!(
                in_palette(&command),
                !unlisted.contains(&command.id()),
                "{}",
                command.id()
            );
        }
    }

    #[test]
    fn unlisted_commands_should_keep_their_ids_and_shortcuts() {
        let keymap = Keymap::default();
        for (id, key) in [
            ("view.top", Key::Num7),
            ("view.front", Key::Num1),
            ("view.right", Key::Num3),
        ] {
            assert!(Command::from_id(id).is_some_and(|command| !in_palette(&command)));
            assert_eq!(
                keymap.shortcut(id),
                Some(KeyboardShortcut::new(Modifiers::NONE, key))
            );
        }
        assert_eq!(
            keymap.shortcut("view.bottom"),
            Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Num7))
        );
    }
}
