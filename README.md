![Copcat: terminal & gui COPC viewer](docs/images/copcat-header.png)

# Copcat

A viewer for [COPC](https://copc.io/) LiDAR point clouds, local or streamed over HTTP.

## Install

Prebuilt binaries are available for Windows x64 and Linux x64. You don't need Rust.

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/UTAS-TerraLuma/copcat/releases/latest/download/copcat-installer.ps1 | iex"
```

Linux:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/UTAS-TerraLuma/copcat/releases/latest/download/copcat-installer.sh | sh
```

This installs `copcat`, `copcat-viewer` and `copcat-update` into `~/.local/bin`
(`%USERPROFILE%\.local\bin` on Windows), or `$XDG_BIN_HOME` if it's set, and adds that
folder to `PATH`. Open a new terminal afterwards. The first time Copcat runs, it adds
itself to the Start Menu or your app launcher; see [Start Menu and app launchers](#start-menu-and-app-launchers).

The Windows binaries aren't code signed, so the first time `copcat-viewer.exe` runs,
SmartScreen may show "Windows protected your PC". Click "More info", then "Run anyway".

## Update

```sh
copcat update
```

Running the installer again also installs the latest release over the old one.

## Start Menu and app launchers

The first time `copcat` or `copcat-viewer` runs, it adds the viewer to your launcher,
for you only (no admin rights needed), so you can start it by typing "Copcat":

- Windows: a `Copcat` shortcut in the Start Menu
  (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Copcat.lnk`), which Start search,
  PowerToys Run and Raycast find.
- Linux: a desktop entry, `~/.local/share/applications/copcat.desktop` (under
  `$XDG_DATA_HOME` if it's set), and its icon in
  `~/.local/share/icons/hicolor/256x256/apps/copcat.png`, for GNOME, KDE, rofi and
  other launchers that read desktop entries.

It does this once. It notes that it has in `~/.copcat/launcher-registered.txt` (in
`COPCAT_CONFIG_DIR` if that's set), and doesn't do it again on its own, so if you
delete the shortcut it stays deleted. `copcat render` never does it, and setting
`COPCAT_NO_AUTO_INTEGRATE` to anything turns it off.

Add it again (it replaces what's there, which is how to fix it after moving the
programs), or take it out:

```sh
copcat integrate
copcat integrate --remove
```

There's no uninstaller: to uninstall, run `copcat integrate --remove` first, then delete
the programs from `~/.local/bin`. macOS isn't supported yet; there, `copcat integrate`
does nothing.

## Usage

Open a file or a URL in a new viewer window:

```sh
copcat open path/to/cloud.copc.laz
copcat open https://example.com/cloud.copc.laz
```

Name several to open them all in one window, the first one shown (see
[Several clouds](#several-clouds)):

```sh
copcat open 2023.copc.laz 2024.copc.laz 2025.copc.laz
```

Or run `copcat` on its own to open an empty viewer window, then use the **Open**
menu to choose a file (**From file…**), paste a URL (**From URL…**) or browse a STAC
catalog (**From STAC…**; see [Data sources](#data-sources)). Starting
`copcat-viewer` directly does the same.

Two keyboard shortcuts get you everywhere else:

- **Ctrl+O, quick open**: type a path or URL to open it, pick a cloud opened this
  session or one of your STAC sources, or choose **From file…**, **From URL…** or
  **From STAC…**.
- **Ctrl+P, the command palette** (also **View > Command palette**): search the
  viewer's commands and run one: the projection, the grid, colour, eye-dome lighting, saving
  an image, the settings, the data sources and more.

In either, Up and Down move through the list, Enter chooses, and Esc goes back a level
or closes. See [docs/commands.md](docs/commands.md) for every command.

## Moving around

Drag to orbit, right-drag (or middle-drag) to pan, scroll to zoom, and double-click to
go back to the whole cloud. All three work about the point under the pointer: a drag
orbits about the point you started it on, which stays where it is on screen, scrolling
zooms towards the point under the pointer, and panning keeps the point you grabbed
under the pointer however near or far it is. Where there's no point under the pointer
(the background, or before the viewer has found it), they use the spot under the pointer
as deep as the last point used. So you can zoom in close to one corner of a cloud and
orbit there without it swinging away. In an orthographic view the grid then lies at the
height of the point you orbit around. The views from each side (7, 1, 3 and Ctrl) and
the gizmo still turn about the middle of the screen.

## Point info on hover

Resting the pointer on a point in the 3D view shows a card of what's known about it:
its class (name and number), its easting, northing and height in the file's
coordinates, its height above ground if the file has one, its RGB, the value of the
dimension it was loaded with if you're colouring by one, and which cloud it's in when
comparing. It's the point you see there: hidden classes, filtered out points and
hidden clouds don't count, and a big point counts anywhere on its disc. Between small
points it's the nearest one seen, up to 4 pixels away. A survey point's
marker under the pointer shows its own card instead. Only what's already loaded is
shown, so nothing more is read from the file. **Toggle point info on hover** in the
command palette turns the cards off, or on again, until the viewer closes.

## Colouring by classification

**Colour: Class** under **Rendering** colours each point by its LAS class, and lists
the classes found in the points loaded so far (in either cloud, when comparing), each
with a checkbox, its colour and its name. Untick a class to hide its points, such as
noise or the ground under the trees; **All** and **None** tick or untick every class.
Hidden points aren't drawn at all, so they don't shade their neighbours with eye-dome
lighting or hide survey points either. The same classes are hidden in every view, for
every cloud, and in saved images. Other colour modes draw every class; switch back to
Class and the same classes are hidden again. The ticks last until the viewer closes:
they aren't saved in the settings files.

`copcat render --color classification --hide-class 7,18` does the same (the classes
comma-separated, or the flag repeated), and **Copy as command** writes it.

## Colouring by a dimension

**Colour: Dimension** colours each point by the value of one of its dimensions, on the
viridis ramp (dark purple to yellow). The **Dimension** drop-down lists those the file
has: intensity, return number, number of returns, scan angle, user data, point source
ID, GPS time and NIR (the last two only if its point format has them), then every
numeric extra-bytes dimension, such as a classifier's confidence. Intensity comes first.
Only the dimension chosen is read from the file: choosing another reads the points
again.

With **Automatic range** ticked, the ramp runs from the 2nd to the 98th percentile of
the values loaded so far, so a few saturated or stray points don't squash the rest
into one colour; a dimension with only a few distinct values (return numbers, say)
uses them all. Untick it to type or drag your own **Min** and **Max**; a Min above Max
runs the ramp backwards. When comparing, both clouds share the dimension and the range,
so the same value is the same colour in each; a cloud without the dimension is drawn
grey, and the panel says so. The dimension and range last until the viewer closes
(the colour mode itself is saved with the other settings).

From the command line, `--color dimension` colours by intensity, or by the dimension
named with `--dimension` (its name as listed, in any case, or as `copcat render`'s
names: `intensity`, `return-number`, `scan-angle`, `gps-time` and so on), over the
automatic range or `--dimension-range MIN,MAX`. **Copy as command** writes both:

```sh
copcat render cloud.copc.laz -o confidence.png --color dimension \
  --dimension Confidence --dimension-range=0.2,0.9
```

## Filtering points

Filters draw only the points whose value of a dimension compares with a number, such
as `Confidence > 0.5` or `classification != 7`, whatever they're coloured by. A filter
can test the classification or any dimension the **Dimension** drop-down lists, with
`>`, `>=`, `<`, `<=`, `=` or `!=`. Up to four apply at once, and a point is drawn only
if it passes them all. Like hidden classes, filtered-out points aren't drawn at all, in
any view or saved image, so they don't shade their neighbours or hide survey points, and
the Difference colouring compares only the points left. When comparing, the filters
apply to both clouds, except that a cloud without a filter's dimension isn't filtered
by it. Only the dimensions filtered by are read from the file: changing a filter's
comparison or number doesn't read the points again.

In the viewer, the **Filters** section, below **Rendering**, has a row for each
filter: the dimension it tests, the comparison and the number (type any number, or
drag it), with **✕** to remove it. **Add filter** adds one that hides nothing yet
(`Classification ≥ 0`): choose its dimension, comparison and number from there. When comparing, the panel says which cloud a filter doesn't apply to. **Clear
filters** in the command palette removes them all. Filters last until the viewer
closes: they're of a file's own dimensions, so they aren't saved in the settings files,
not even by **Save as defaults**, and **Copy as command** writes them as `--filter`.

From the command line, `--filter` takes a dimension (as `--dimension` names it, or
`classification`), a comparison and a number, and can be repeated up to four times;
the comparison can also be written `gt`, `ge`, `lt`, `le`, `eq` or `ne`:

```sh
copcat render cloud.copc.laz -o confident.png --color rgb \
  --filter "Confidence > 0.5" --filter "classification != 7"
```

## Several clouds

Opening a cloud while one is open (from the **Open** menu, quick open, a STAC
source or the command line) opens it beside the others and shows it instead. One
cloud is shown at a time. The **Layers** section, there once two are open, lists them
in the order they were opened, each with its number of points and an X that closes
it; click one's name to show it. **Ctrl+Tab** and **Ctrl+Shift+Tab** show the next
and the previous, and **Switch to cloud…** in the command palette picks one by name.
Quick open, given a cloud that's still open, shows it rather than opening it again.
Closing the cloud shown shows the next one.

The clouds share one coordinate system, so they must already be aligned. Switching to
a cloud that's under the view keeps the view, so you can flick between surveys of the
same place; one elsewhere is framed instead. The view's coordinates are relative to
the first cloud opened (points are drawn in 32-bit floats, which are only good to a
few millimetres within a few tens of kilometres), so switching to a cloud more than
10 km away moves that origin to it and reopens the open clouds there.

Only the cloud shown is read and drawn. The others keep the nodes already sent to the
GPU while there's room, so switching back is quick, but they're the first to make way
for the shown cloud's. Rendering settings, hidden classes and filters apply to every
cloud; each cloud keeps the heights it was opened with (see
[Elevation and height above ground](#elevation-and-height-above-ground)).

The Layers section also lists the rasters open (see [Rasters](#rasters)), after the
clouds.

## Rasters

Open a GeoTIFF or Cloud Optimized GeoTIFF (a `.tif` or `.tiff` file or URL) as you
would a cloud, from the **Open** menu, quick open or the command line, and it's drawn
in the 3D view with the clouds, in their coordinates: an orthomosaic under the
points, say, or a DSM. Several can be open at once. The **Layers** section lists them
after the clouds, each with a checkbox that shows or hides it and an X that closes
it; **Show or hide rasters** in the command palette hides them all, or shows them all
again if none is shown.

```sh
copcat open site.copc.laz ortho.tif dsm.tif
```

- An image (8-bit grey, RGB or RGBA) is drawn flat, by default just below the lowest
  point of the cloud shown, so the ground's points sit on it; with no cloud, at
  height 0. Tick **Set height** to choose the height (in metres, in the file's
  coordinates). Transparent pixels, the file's mask and its nodata value leave holes.
- Heights (one band of anything but bytes, such as a DSM or DTM) are drawn as a
  surface at those heights, coloured on the same ramp and over the same range as
  points coloured by height, with holes where there's no data. **Draw flat** draws
  them flat instead, at the height above.
- **Opacity** fades a raster over what's behind it. At 0 it isn't drawn at all, so
  it doesn't hide the points behind it either.

Rasters are drawn in the order listed, so a later one is on top of an earlier one at
the same height. Points in front of a raster hide it, and a surface hides the points
under it. Rasters aren't outlined or darkened by eye-dome lighting, don't count as
points for Difference colouring, and never hide survey points. In an orthographic view
the grid's lines are drawn over rasters (but still behind points), as a scale on an
orthomosaic. In Subcloud mode a raster is cut to the subcloud's outline like the
points; the subcloud map doesn't draw rasters.

### Profile lines

In a line subcloud (a transect), each heights raster shown is also drawn as a line
along the subcloud's centre, from A to B, at the raster's heights: its profile, so
you can see where a DSM or DTM lies against the points. Side-on it reads as the
profile; it stays on the same heights from any angle. It's drawn over the points,
never hidden by them, a couple of pixels wide, with a gap wherever the raster has no
data. Each raster's line has its own colour, shown beside its **Profile line**
checkbox in the **Layers** section, and a legend at the bottom left of the view names
each raster's file. Hovering a line shows how far along the transect the pointer is
and the raster's height there (unless point info on hover is off). Untick **Profile
line** to leave a raster's line out, or use **Show or hide profile lines** in the
command palette for all of them. To see the line without the raster's surface, set
the raster's **Opacity** to 0.

The line is sampled in the background every pixel of the raster, from its coarsest
overview first and then at full resolution, so a long line on a remote COG shows
roughly at once and sharpens when its tiles arrive. A line so long it would take more
than 4096 samples is sampled further apart, from the overview that suits. It's
sampled again when the line moves or another raster's line is turned on.

Profile lines are at the raster's own heights, as survey points are at their file's,
even when the cloud is drawn at height above ground (see
[Elevation and height above ground](#elevation-and-height-above-ground)). Circle and
square subclouds have no profile lines, the subcloud map doesn't draw them, and
neither do saved images or `copcat render`.

Only the part of a raster in view is read, at the overview level that suits how big
its pixels are on screen: the coarsest level first, then finer tiles as they arrive,
in the background. Tiles read are kept on the GPU, up to 256 MB in all, the least
recently drawn making way. Images are smoothed when zoomed out and drawn with crisp
pixels when zoomed in past one pixel per screen pixel.

Rasters aren't reprojected: a raster whose EPSG code differs from a cloud's is drawn
anyway, with a warning that they may not line up. With no cloud open, the view looks
straight down at the first raster opened, and every control works as it does with a
cloud.

`copcat render` draws rasters with `--raster`, repeated for more, each the way the
viewer draws it by default (images flat just below the cloud, heights as a surface,
opaque). It needs no cloud: rasters alone are drawn from straight above unless the
camera options say otherwise. **Copy as command** writes the rasters shown, though
not their opacity, height or **Draw flat**.

```sh
copcat render site.copc.laz --raster ortho.tif -o site.png
copcat render --raster dsm.tif -o dsm.png --pitch 35
```

## Comparing two clouds

Any two open clouds can be drawn together, as A and B. The **Compare** button on a
cloud's row in the **Layers** section compares the cloud shown (A) with that one (B);
**Compare with an open cloud…** in the command palette does the same.
**File > Compare with file…** or **Compare with URL…** opens another cloud and
compares the shown one with it. While comparing, the Layers section gives A and B a
checkbox each, to show or hide it, and the other clouds buttons to compare them as A
or B instead. Every view draws the clouds shown, sharing the point budget between
them. Copcat warns if the two don't overlap at all. **Close comparison** goes back to
showing A alone; B stays open. Closing either of the pair shows the other alone.

From the command line, `--compare` compares the first cloud with another:

```sh
copcat open before.copc.laz --compare after.copc.laz
```

### Colouring by difference

With both layers shown, **Colour: Difference** under **Rendering** colours every
point by whether both clouds have it: grey where both draw a point, vermilion
(orange) where only A does and sky blue where only B does. A legend under it names
the files. In the light theme the grey is darker and the blue deeper.

It compares what's drawn on screen, not the clouds in 3D. Each cloud is drawn on its
own, and the point you see at a pixel counts as in both when the other cloud draws a
point within **Tolerance (px)** of it (2 pixels by default; 0 means the same pixel).
With **Match depth** ticked, as it is by default, that point must also be within
**Depth (m)** of it along the view direction (0.5 m by default), so a tree that's
gone shows only in A. Untick it and anything in front of the other cloud's points
matches them: the tree counts as in both where the ground shows behind it in the
other cloud.

So what it shows depends on the view, the point size and how much detail has loaded:
two clouds with the same points can still differ at the edges of objects while
detail streams in, or where the files' octrees give the same point a different
adaptive size. It's a quick look at what's been added or removed, not a distance
between the clouds; measure that with a tool such as CloudCompare's cloud-to-cloud
distance.

With only one layer shown, or no second cloud, Difference colours by height. The
subcloud map follows it, with its own point size. `copcat render` does the same with
`--compare`:

```sh
copcat render before.copc.laz --compare after.copc.laz -o changes.png \
  --color difference --difference-tolerance 2 --difference-depth 0.5
```

`--difference-tolerance` is in physical pixels, and leaving out `--difference-depth`
matches any depth. **Copy as command** writes `--compare` while B is shown with A;
it's greyed out while A is hidden, since the command always draws A.

## Elevation and height above ground

A cloud can hold two heights: elevation, and height above ground (a normalised
cloud). Either one can be in Z, and the other in an extra dimension. Copcat works
out which is where from the extra dimensions' names:

- An extra dimension named like `HeightAboveGround` or `HAG` is height above ground,
  and Z is elevation.
- An extra dimension named like `Elevation`, `Altitude` or `Z_orig`, with none
  named like height above ground, is elevation, and Z is height above ground.
- Otherwise Z is elevation.

Under **Z position** in the Point cloud window, **Draw at** switches between the two.
The cloud opens at whichever height is in Z. Under **Sources** you can say where
each height is, and then click **Reload with these**, which reopens the cloud shown;
clouds opened after it use the same sources. On the command line, use
`--elevation` and `--hag`. Each takes `z`, the name of an extra dimension, or
`none`:

```sh
copcat open cloud.copc.laz --hag z --elevation Elevation
copcat render cloud.copc.laz -o canopy.png --z hag
```

`copcat render --z` picks the height to draw at.

The octree is built on Z. So when you draw at a height in an extra dimension, Copcat
estimates each node's vertical extent from the nodes loaded so far. It may load
somewhat more than it needs.

## Saving images

In the viewer, click **Save PNG…** under **Save image** in the Point cloud window. By
default the image is the size of the 3D view. Untick **Match view** to choose a size:
the view then darkens whatever falls outside the image. The image is rendered once
the detail for its size has loaded, so an image bigger than the window gets more
detail, not a stretched screenshot.

`copcat render` does the same without a window:

```sh
copcat render path/to/cloud.copc.laz -o view.png --width 3840 --height 2160 --view top
```

To render the view you're looking at, click **Copy as command** in the viewer and
paste the command it copies. Run `copcat render --help` for the camera and style
options.

## The grid in orthographic views

In an orthographic view the viewer draws a grid behind the points as a scale: light
lines every metre and slightly stronger ones every 10 metres, on whole metres of the
file's coordinates, so they stay put as you pan. In the top and bottom views it lies
flat, measuring easting and northing; in the front, back, left and right views (and
any level view) it stands upright facing you, measuring along the screen and up in
height. In a tilted orthographic view it lies flat at the height of the point you
orbit around, like a floor. Lines fade out as they get too close together to see, so
zooming out loses the metre lines first and then the 10 metre ones. Points are drawn
over it, and it doesn't change eye-dome lighting or which survey points the cloud
hides. Perspective views have no grid.

The grid's controls are under **Projection** in the Point cloud window while the view
is orthographic, and in the Settings window: **Grid** turns it on or off (also
**Toggle grid in orthographic views** in the command palette), **Minor (m)** and
**Major (m)** set the spacings and **Line strength** how strongly the lines are
drawn. Saved images include it. `copcat render` draws it only with `--grid`
(`--grid-minor`, `--grid-major` and `--grid-strength` set the rest), which
**Copy as command** adds when the grid is on. The small overview map in Subcloud
mode has none.

## Measuring

The ruler at the foot of the tools' strip, over the top left of the 3D view in either
mode (or **M**, or **Measure distances and heights** in the command palette), picks
up the measure tool. Click to place a point and click again to place the next: a line
joins them, labelled with its length. Further clicks carry on the line, each segment
labelled with its own length and the length so far. Double-click or press Enter to
finish a measurement; the next click starts a new one. Backspace takes back the last
point. Esc, or the ruler or M again, puts the tool down. Dragging still orbits, pans
and zooms while measuring: only a click that doesn't move places a point.

A click lands on the point under the pointer, as for the hover card, and a ring shows
which one before you click. Where there's no point under the pointer, in an
orthographic view the click lands on the plane facing you through the last point
placed (or through the middle of the view, for the first), so you can measure across
empty space, such as the gap between two trees in a transect seen side-on. In
perspective a click there places nothing, and the readout says there's no point. So
in perspective you measure between points; in orthographic, anywhere.

Each segment measures three things, in metres: its length, how far it runs across the
ground (its length seen from above) and how far it rises (ΔZ, negative going down),
to the millimetre below 10 m and to the centimetre above. In a level orthographic
view, such as the side view of a line subcloud, these are the width and height you
see on screen. Hold Shift while placing a point to make the segment level or plumb,
whichever it's nearer, to measure just a width or just a height. While measuring, a
readout beside the pointer (in place of the hover card) gives the length, the
distance across, ΔZ and the slope of the segment being drawn, or of a segment under
the pointer.

Measurements are listed under **Measurements** in the Point cloud window, each with
its length and what it measures. **Copy** puts one on the clipboard as tab-separated
text, ready to paste into a spreadsheet: a row per segment with its ends' coordinates
in the file's coordinate system, at full precision, and its length, distance across,
ΔZ and slope. The X deletes one, and **Clear all** (or **Clear measurements** in the
command palette) deletes them all. Measurements are kept in the file's coordinates,
so they stay where they were measured as the camera moves, between Explore and
Subcloud mode and when another cloud of the same place is shown, until you clear
them or close the viewer. They're drawn over the points, so the cloud never hides
them, and saved images and `copcat render` leave them out, as they do survey points.
Like survey points they're drawn at the file's Z, so when the cloud is drawn at
height above ground they float above it.

## Survey points

Known points, such as GNSS rover shots or ground control, can be drawn over the cloud
to see how they sit against it. **File > Add survey points…** chooses a CSV file
(**Add survey points from path…** in the command palette takes a typed path). The file
needs a header row; commas, tabs or semicolons all work, and fields can be quoted.

A dialog then asks which columns are the easting (X), northing (Y), height (Z) and,
optionally, the point's ID, guessed from the header: `easting`, `northing` and
`ellipsoid_height` say, preferring an elevation or ellipsoid height to a pole or
antenna height. The points must be in the cloud's coordinate system. Rows whose X, Y
or Z isn't a number are left out, and counted.

Each file becomes a layer, listed in the **Survey points** panel under the 3D view
(**View > Toggle survey points panel** hides it). There you set the markers' colour
and size, show each point's ID beside it, and show or hide points one by one or all
at once. Click a row to select its point; **Zoom to** (or a double-click) looks closely
at it in Explore mode. In the 3D view, hover over a marker to see its ID and
coordinates, and click it to select it in the table.

Markers are drawn in both Explore and Subcloud mode (only those inside the
subcloud). With **Draw on top** (the default) a layer's markers are drawn over the
cloud, never hidden behind it. Turn it off and the cloud hides the markers it's in
front of, so a point under a tree or a roof disappears while one on open ground stays
in sight; a hidden marker shows no label or hover card and can't be clicked, though
the selected point's ring always shows. A marker may sit up to 0.75 m into the
cloud before it's hidden, as a rover point sits inside the band of ground points
around it. While comparing two clouds, the points of whichever are shown hide markers
alike. They're drawn at the file's heights, so they don't follow the cloud when
it's drawn at height above ground. Saved images and `copcat render` leave them out.

## Settings

**File > Settings…** (or **Settings…** in the command palette) opens the Settings
window: the theme, the default rendering settings (colour, point size, eye-dome
lighting and level of detail, as under **Rendering** in the Point cloud window, and
there even with no cloud open, then the grid in orthographic views) with **Save current rendering settings as defaults**
below them, and buttons that open the settings files to edit by hand.

The viewer reads its settings from JSON files, as VS Code and Zed do:

| File | Where |
| --- | --- |
| User settings | `~/.copcat/settings.json` (`%USERPROFILE%\.copcat\settings.json` on Windows) |
| Workspace settings | `.copcat/settings.json` in the folder you start Copcat in |

Settings are layered: the built-in defaults, then the user file, then the workspace
file. Every key is optional, so a file only needs what it changes, and a later layer
overrides an earlier one key by key at every depth: a workspace file that sets only
`display.edl.radius` keeps the user file's `display.edl.strength`. `keybindings`
combine by command. Connectors combine by `name`: a workspace connector named like a
user one replaces it, and the rest are added after the user's.

Comments (`//`, `/* */`) and trailing commas are allowed. A file that isn't valid JSON
is skipped; an unknown key or a value of the wrong type is skipped; a number outside
what the UI's field allows is clamped. Each problem shows in a bar at the foot of
the window (and on stderr), naming the file, and the rest of the settings still
apply.

Every key, with its default:

```jsonc
{
  "theme": "graphite-dark",         // or "graphite-light"
  "display": {
    "colorMode": "rgb",             // "height", "rgb", "classification", "dimension" or "difference"
    "pointSizeMode": "fixed",       // or "adaptive"; see below
    "fill": 1.5,                    // adaptive: size per point spacing, 0.5 to 4
    "minPointSize": 1.0,            // adaptive: smallest, 0.5 to 8 (logical pixels)
    "maxPointSize": 20.0,           // adaptive: largest, 2 to 64 (logical pixels)
    "pointSize": 2.0,               // fixed: 1 to 10 (logical pixels)
    "edl": {                        // eye-dome lighting
      "enabled": true,
      "strength": 1.0,              // 0.1 to 5
      "radius": 1.4                 // 1 to 4 (pixels)
    },
    "difference": {                 // colouring two clouds by where they differ
      "tolerancePx": 2.0,           // 0 to 8 (logical pixels)
      "depthEnabled": true,         // also match by depth
      "depthTolerance": 0.5         // 0.05 to 10 (metres)
    },
    "projection": "perspective",    // or "orthographic"
    "grid": {                       // behind the points in orthographic views
      "enabled": true,
      "minor": 1.0,                 // light lines, 0.01 to 10000 (metres)
      "major": 10.0,                // slightly stronger lines (metres)
      "strength": 1.0               // 0.1 to 4
    }
  },
  "performance": {                  // Level of detail, under Rendering
    "pointBudget": 5000000,         // 500000 to 30000000
    "spacingPx": 2.0                // 0.5 to 20
  },
  "export": {                       // Save image
    "matchView": true,              // image size follows the 3D view
    "width": 1920,                  // 1 to 16384, when matchView is false
    "height": 1080
  },
  "keybindings": {
    "view.top": "7",
    "view.reset": "Ctrl+R",
    "view.bottom": null             // null or "" removes a shortcut
  },
  "connectors": {
    "stac": [
      { "name": "NatureScan", "url": "https://stacapi.naturescan.earth/" }
    ]
  }
}
```

Points are drawn `pointSize` pixels across by default. `"pointSizeMode": "adaptive"`
draws each point `fill` times its spacing on screen instead, between `minPointSize`
and `maxPointSize` (a `maxPointSize` below `minPointSize` is raised to it). A point's
spacing is how far apart the points around it are, counting the finer detail loaded
there; a lone point, such as a bird or noise in the air, is drawn small rather than
as big as the gaps around it. Only
`pointSizeMode` picks the mode: a file that sets `fill` or `pointSize` without it
keeps the mode it had (fixed, unless an earlier file chose adaptive), and the other
mode's settings wait to be used in that mode.

A shortcut is modifiers and a key joined by `+`, in any case: `Ctrl+Shift+P`, `F5`,
`Alt+Up`, `Ctrl++`. `Ctrl` means Cmd on a Mac. Keys are egui's names: letters,
digits, `F1` to `F35`, `Up`, `PageDown`, `Escape`, `Space`, `Minus` and so on.
Giving a command a shortcut another command has takes it from that command. Every
command can be bound, including those the command palette doesn't list (the modes,
the subcloud tools and the views from each side). The commands are:

| Id | Command | Default |
| --- | --- | --- |
| `palette.commands` | Command palette | Ctrl+P |
| `palette.open` | Quick open… | Ctrl+O |
| `file.open` | Open file… | |
| `file.open_url` | Open URL… | |
| `points.add` | Add survey points… (choose a CSV file) | |
| `points.add_path` | Add survey points from path… (type it in the palette) | |
| `view.toggle_points` | Toggle survey points panel | |
| `sources.list` | Browse STAC sources… | |
| `layers.next`, `layers.previous` | Next cloud, Previous cloud | Ctrl+Tab, Ctrl+Shift+Tab |
| `layers.pick` | Switch to cloud… (pick an open cloud in the palette) | |
| `layers.close_current` | Close the cloud shown | |
| `compare.open`, `compare.open_url` | Compare with file…, Compare with URL… | |
| `compare.with_open` | Compare with an open cloud… | |
| `compare.close` | Close comparison (show A alone) | |
| `layers.toggle_a`, `layers.toggle_b` | Show or hide cloud A or B | |
| `layers.toggle_rasters` | Show or hide rasters (hides them all if any is shown) | |
| `layers.toggle_profile_lines` | Show or hide profile lines (hides them all if any is on) | |
| `mode.explore`, `mode.subcloud` | Explore or Subcloud mode | |
| `subcloud.tool_line`, `subcloud.tool_circle`, `subcloud.tool_square` | Draw a line, circle or square subcloud | |
| `subcloud.cancel_tool` | Cancel the subcloud tool | Esc while a tool is picked |
| `subcloud.close` | Close the subcloud, back to Explore mode | |
| `view.top`, `view.bottom` | View from top, bottom | 7, Ctrl+7 |
| `view.front`, `view.back` | View from front, back | 1, Ctrl+1 |
| `view.right`, `view.left` | View from right, left | 3, Ctrl+3 |
| `view.perspective`, `view.orthographic` | Set the projection | |
| `view.toggle_projection` | Toggle perspective / orthographic | 5 |
| `view.reset` | Reset view | |
| `view.toggle_hover_info` | Toggle point info on hover | |
| `measure.tool` | Measure distances and heights (the measure tool, on or off) | M; Esc puts it down |
| `measure.clear` | Clear measurements | |
| `view.retry_failed_nodes` | Retry failed nodes | |
| `view.toggle_diagnostics` | Toggle diagnostics | Ctrl+Shift+D |
| `display.toggle_edl` | Toggle eye-dome lighting | |
| `display.toggle_grid` | Toggle grid in orthographic views | |
| `display.color_height`, `display.color_rgb`, `display.color_class`, `display.color_dimension`, `display.color_difference` | Colour by height, RGB, classification, a dimension (intensity, …), difference between the clouds | |
| `display.clear_filters` | Clear filters | |
| `export.save_image` | Save image… | Ctrl+S |
| `export.copy_command` | Copy render command | |
| `settings.open` | Settings… (the Settings window) | |
| `settings.open_user` | Open user settings | |
| `settings.open_workspace` | Open workspace settings | |
| `settings.reload` | Reload settings | |
| `settings.save_display_defaults` | Save current rendering settings as defaults | |
| `settings.select_theme` | Select theme… | |
| `sources.add_stac` | Add STAC source… | |
| `sources.remove` | Remove STAC source… | |
| `sources.clear_cache` | Clear data source cache | |

Connectors are places to open clouds from: STAC catalogs and APIs (`url`, `http` or
`https`). Each needs a `name`. See [Data sources](#data-sources) for browsing them.
Folder sources (`connectors.folders`) have been removed; a file that still has them
loads with an "unknown setting" warning, and the key is left in the file. Open local
files with **Open file…** or **Open URL…** instead.

The files are the source of truth: changing a setting in the window lasts until you
close it, unless you save it. The settings commands (in the command palette, the
**File** menu or the Settings window, or bound to a shortcut):

- **Settings…** opens the Settings window.
- **Open user settings** and **Open workspace settings** create the file with a
  commented template if it's missing, and open it in your editor for `.json` files.
- **Reload settings** reads the files again and applies them.
- **Save current rendering settings as defaults** (also **Save as defaults** at the
  foot of the Rendering section) writes the display and performance settings
  (colour, point size mode, fill, smallest and largest adaptive sizes, fixed point
  size, eye-dome lighting, projection, grid, point budget and spacing) into the user file,
  keeping its other keys. The file is rewritten as plain JSON, so its comments are
  lost.
- **Select theme…** lists the themes, Graphite Dark (the default) and Graphite Light,
  in the command palette. The arrow keys show each theme as they reach it; Enter
  keeps it and saves it as `theme` in the user file (rewritten as plain JSON, like
  the command above), and Esc or a click outside goes back to the theme you had. A
  workspace file that sets `theme` still wins the next time the settings are loaded.
  `"theme": "graphite"`, from before there was a light theme, means Graphite Dark.
  The Settings window's **Theme** drop-down sets and saves the theme the same way.

`COPCAT_CONFIG_DIR` moves the user settings directory (from `~/.copcat`), and
`COPCAT_WORKSPACE` sets the workspace folder (from the current directory).
`copcat render` doesn't read settings files: its output depends only on its
arguments.

## Data sources

Data sources (connectors) let you browse to a cloud without leaving the viewer. Press
Ctrl+O (quick open): each source is listed by name, marked **STAC source**. Choose
one to browse into it, type to filter, and press Enter on a cloud to open it. Esc, or
Backspace in an empty field, goes back up a level. The **Open > From STAC…** menu
item (or **From STAC…** in quick open) lists the sources too, with **Add STAC
source…** at the foot. To open a local file, use **From file…** or **From URL…** in
the **Open** menu or quick open.

Each source browses a [STAC](https://stacspec.org) catalog: its catalogs and
collections, then their items, showing each item's title and date. Choosing an item
opens its COPC point cloud (an asset of type `application/vnd.laszip+copc`, or whose
file ends `.copc.laz`); an item with several lists them to choose from. Items without
one are greyed out. Assets must be at `http` or `https` URLs; `s3://` links are shown
but can't be opened yet.

Both kinds of STAC work: a *static catalog* (JSON files linked to each other, such as
on an object store; give the URL of its `catalog.json`, or of the folder it's in) and
a *STAC API* (give its landing page). A list keeps fetching in the background, page
after page (250 items a page from an API, 24 item files at a time from a static
catalog), until it has 1000 items, so typing filters a small catalog in full; the
count so far shows at the top while it does. Past 1000, choose **Load more…** at the
foot of the list for each further page. Items with a PNG or JPEG thumbnail show it,
small, at the left of their row.

What's been fetched is kept until you close the viewer, so going back is instant.
Going back to a list fetched more than 5 minutes ago shows it at once and fetches it
again behind it; choose **Refresh** at the top right of a list to fetch it again now.
No signing in is supported yet: a catalog that needs it shows the server's refusal.

### The data source cache

STAC lists are also kept on disk, so the next time you start Copcat, browsing into a
list you've seen shows it straight away. It's fetched again at the same time
("Updating…" at the top right), and the new list replaces the old one when it has all
arrived, keeping your selection. If it can't be fetched (you're offline, say), the old
list stays, with a note saying how old it is, such as "Offline: showing the list from
3 days ago"; hover over it for the reason. **Refresh** does the same.

- **Where**: `cache/` in the user settings directory: `~/.copcat/cache` (or in
  `COPCAT_CONFIG_DIR`). `cache/stac/` has one small JSON file per list (a source's
  top level, a catalog or collection, a collection's items); `cache/thumbnails/` has
  item thumbnails as small PNGs, already shrunk to fit a row.
- **What**: only what the list shows: each entry's title, kind and date, its link, its
  COPC point clouds' URLs and its thumbnail's URL, plus the source's URL and when it
  was fetched. Never the STAC JSON itself, and never point cloud data. A list is
  written only once it has all arrived (all of it, or the first 1000 items, as many as
  are fetched without **Load more…**; items after that aren't kept).
- **How big**: a list of 125 items is about 75 KB. The lists may take 20 MB in all
  (4 MB for one) and the thumbnails 10 MB; past that the least recently used go
  first. Anything not used for 30 days is deleted.
- **Clearing it**: **Clear data source cache** (`sources.clear_cache`) in the command
  palette deletes it all and says how much went. Removing a STAC source deletes its
  lists. Deleting the folder by hand is fine too.

Copcat started without a settings directory (as in its tests) keeps nothing on disk.

Add and remove sources from the command palette (Ctrl+P); **Open > From
STAC…** can add a STAC source too. These change your user settings file, keeping its other keys (it's
rewritten as plain JSON, so comments are lost), and take effect at once:

- **Add STAC source…** asks for the catalog's URL, checks it's a STAC catalog, then
  asks for a name, offering the catalog's title (or the URL's host) as the default.
- **Remove STAC source…** lists the sources in the user settings file to remove one.
  Sources declared in a workspace file are shown but must be removed from that file.

Or write them in a settings file:

```jsonc
"connectors": {
  "stac": [
    { "name": "NatureScan", "url": "https://stacapi.naturescan.earth/" },
    { "name": "AEO workshop", "url": "https://example.com/stac/catalog.json" }
  ]
}
```

## Using it from WSL

In WSL, install the Windows build rather than the Linux one. The Linux build works under
WSL, but its graphics run through WSLg and are much slower.

WSL can run Windows programs, so after installing on the Windows side, call
`copcat.exe` from your WSL terminal. A Windows program can't read Linux paths like
`/home/you/...`, so convert them with `wslpath -w`:

```sh
copcat.exe open "$(wslpath -w ~/data/cloud.copc.laz)"
```

Relative paths work without converting, because the Windows program starts in the same
folder:

```sh
cd ~/data && copcat.exe open cloud.copc.laz
```

To just type `copcat`, add this to your `~/.bashrc`:

```sh
copcat() {
  if [ "$1" = open ] && [ -e "$2" ]; then
    copcat.exe open "$(wslpath -w "$2")"
  else
    copcat.exe "$@"
  fi
}
```

Windows reads files in WSL more slowly than files on its own drives. If large clouds
load slowly, move them under `/mnt/c/` (the Windows `C:` drive).

To update from WSL, run `copcat.exe update` (or `copcat update` with the function above).

## Building from source

```sh
cargo run --release -- path/to/cloud.copc.laz
```

See [docs/releasing.md](docs/releasing.md) for how releases are made.

## Fonts

The viewer has two fonts built in: [Inter](https://github.com/rsms/inter) and
[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono). Both are under the SIL Open
Font License 1.1; see [assets/fonts](assets/fonts) for their licences.
