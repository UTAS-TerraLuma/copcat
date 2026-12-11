//! Loading a raster's tiles on worker threads, most wanted first, ready to
//! upload: orthomosaic tiles as RGBA with their mipmaps made, height tiles
//! as `f32` with a border so neighbouring tiles' surfaces meet.
//!
//! [`TileLoader::want`] replaces the list of tiles wanted every frame; a few
//! worker threads take them from its front, so the tiles the view needs
//! first (the coarsest, see [`crate::raster_tiles`]) arrive first, and tiles
//! no longer wanted are never read. [`Raster`] is blocking and `Send +
//! Sync`, so the workers share one.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::raster::{PixelWindow, Raster, RasterInfo, SampleType};
use crate::raster_tiles::TileKey;

/// Worker threads reading tiles for one raster: enough to keep a few HTTP
/// range requests in flight.
pub const WORKERS: usize = 4;

/// How a raster is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterKind {
    /// 8-bit grey, grey and alpha, RGB or RGBA: an image (an orthomosaic),
    /// drawn as a flat textured sheet.
    Image,
    /// One band of numbers other than bytes (or more bands, of which the
    /// first is used): heights, as in a DSM or DTM, coloured by height and
    /// drawn as a surface at them.
    Heights,
}

impl RasterKind {
    /// How `info`'s raster is drawn: 8-bit samples are an image, anything
    /// else heights.
    pub fn of(info: &RasterInfo) -> Self {
        match info.sample_type {
            SampleType::U8 => Self::Image,
            _ => Self::Heights,
        }
    }
}

/// A tile read and ready to upload.
#[derive(Clone, Debug, PartialEq)]
pub struct TileData {
    /// The pixels of the tile's level in the texture: the tile's own, and
    /// for heights the next column and row too, where there are any.
    pub window: PixelWindow,
    pub pixels: TilePixels,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TilePixels {
    /// RGBA8 (straight alpha), row-major over the window, then each mipmap
    /// level half the size (rounded down, at least 1) of the one before, to
    /// 1 x 1.
    Image { mips: Vec<Vec<u8>> },
    /// Heights, row-major over the window, NaN where there's no data; and
    /// the lowest and highest, if any pixel has one.
    Heights {
        values: Vec<f32>,
        range: Option<(f32, f32)>,
    },
}

impl TileData {
    /// Bytes its texture takes on the GPU.
    pub fn gpu_bytes(&self) -> u64 {
        match &self.pixels {
            TilePixels::Image { mips } => mips.iter().map(|mip| mip.len() as u64).sum(),
            TilePixels::Heights { values, .. } => 4 * values.len() as u64,
        }
    }
}

/// Reads tile `key` of `raster` to draw as `kind`.
pub fn read_tile(raster: &Raster, kind: RasterKind, key: TileKey) -> Result<TileData, String> {
    let error = |e: crate::raster::RasterError| e.to_string();
    let level = raster
        .info()
        .levels
        .get(key.level)
        .ok_or_else(|| format!("no level {}", key.level))?;
    let tile = level
        .tile_window(key.tx, key.ty)
        .ok_or_else(|| format!("no tile {key:?}"))?;
    match kind {
        RasterKind::Image => {
            let pixels = raster.read_window_rgba(key.level, tile).map_err(error)?;
            Ok(TileData {
                window: tile,
                pixels: TilePixels::Image {
                    mips: mipmaps(tile.width, tile.height, pixels.data.as_flattened().to_vec()),
                },
            })
        }
        RasterKind::Heights => {
            // One more column and row, from the tiles beside it, so this
            // tile's surface reaches the next one's first pixel centres.
            let window = PixelWindow::new(
                tile.col,
                tile.row,
                (tile.width + 1).min(level.width - tile.col),
                (tile.height + 1).min(level.height - tile.row),
            );
            let pixels = raster
                .read_window_f32(key.level, window, 0)
                .map_err(error)?;
            let range = pixels.data.iter().filter(|value| value.is_finite()).fold(
                None,
                |range: Option<(f32, f32)>, &value| {
                    Some(range.map_or((value, value), |(low, high)| {
                        (low.min(value), high.max(value))
                    }))
                },
            );
            Ok(TileData {
                window,
                pixels: TilePixels::Heights {
                    values: pixels.data,
                    range,
                },
            })
        }
    }
}

/// `rgba` (`width` x `height`, straight alpha) and its mipmaps down to 1 x
/// 1, each texel the average of the up to four below it, weighted by their
/// alpha so transparent pixels don't darken the edges of what's shown.
pub fn mipmaps(width: u32, height: u32, rgba: Vec<u8>) -> Vec<Vec<u8>> {
    let mut mips = vec![rgba];
    let (mut w, mut h) = (width.max(1) as usize, height.max(1) as usize);
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let last = mips.last().expect("starts with the image");
        let mut next = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                let mut sum = [0u32; 3];
                let mut alpha = 0u32;
                let mut count = 0u32;
                // An odd last column or row folds into the texel before it.
                let xs = 2 * x..(2 * x + 2 + usize::from(x + 1 == nw && w % 2 == 1)).min(w);
                let ys = 2 * y..(2 * y + 2 + usize::from(y + 1 == nh && h % 2 == 1)).min(h);
                for sy in ys {
                    for sx in xs.clone() {
                        let i = (sy * w + sx) * 4;
                        let a = u32::from(last[i + 3]);
                        for c in 0..3 {
                            sum[c] += u32::from(last[i + c]) * a;
                        }
                        alpha += a;
                        count += 1;
                    }
                }
                let o = (y * nw + x) * 4;
                // Black where all four are transparent.
                for c in 0..3 {
                    next[o + c] = (sum[c] + alpha / 2).checked_div(alpha).unwrap_or(0) as u8;
                }
                next[o + 3] = ((alpha + count / 2) / count.max(1)) as u8;
            }
        }
        mips.push(next);
        (w, h) = (nw, nh);
    }
    mips
}

/// A tile read, or why it couldn't be.
pub struct LoadedTile {
    pub key: TileKey,
    pub result: Result<TileData, String>,
}

/// What the workers share.
struct Queue {
    /// Tiles to read, most wanted first.
    wanted: VecDeque<TileKey>,
    /// Tiles being read, or read and not yet taken: not asked for again.
    busy: HashSet<TileKey>,
    stop: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// Worker threads reading one raster's tiles.
pub struct TileLoader {
    shared: Arc<Shared>,
    results: Receiver<LoadedTile>,
}

impl TileLoader {
    /// Starts [`WORKERS`] threads reading `raster`'s tiles as `kind`.
    /// `notify` is called after each tile is sent, from the worker, to
    /// wake whoever is waiting for it.
    pub fn spawn(
        raster: Arc<Raster>,
        kind: RasterKind,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                wanted: VecDeque::new(),
                busy: HashSet::new(),
                stop: false,
            }),
            wake: Condvar::new(),
        });
        let (sender, results) = mpsc::channel();
        let notify = Arc::new(notify);
        for _ in 0..WORKERS {
            let (shared, sender, raster, notify) = (
                shared.clone(),
                sender.clone(),
                raster.clone(),
                notify.clone(),
            );
            thread::spawn(move || work(&shared, &sender, &raster, kind, &*notify));
        }
        Self { shared, results }
    }

    /// Replaces the tiles wanted with `tiles`, most wanted first. Tiles
    /// already being read, or read and waiting in [`Self::try_recv`], are
    /// left out.
    pub fn want(&self, tiles: impl IntoIterator<Item = TileKey>) {
        let mut queue = self.shared.queue.lock().expect("a worker panicked");
        let busy = &queue.busy;
        let mut seen = HashSet::new();
        let wanted: VecDeque<TileKey> = tiles
            .into_iter()
            .filter(|key| !busy.contains(key) && seen.insert(*key))
            .collect();
        queue.wanted = wanted;
        drop(queue);
        self.shared.wake.notify_all();
    }

    /// How many tiles are waiting to be read or being read.
    pub fn pending(&self) -> usize {
        let queue = self.shared.queue.lock().expect("a worker panicked");
        queue.wanted.len() + queue.busy.len()
    }

    /// A tile read since the last call, if any.
    pub fn try_recv(&self) -> Option<LoadedTile> {
        let tile = self.results.try_recv().ok()?;
        self.taken(tile.key);
        Some(tile)
    }

    /// Waits for the next tile read. `None` if nothing is wanted or being
    /// read, or the workers have stopped.
    pub fn recv(&self) -> Option<LoadedTile> {
        if self.pending() == 0 {
            return None;
        }
        let tile = self.results.recv().ok()?;
        self.taken(tile.key);
        Some(tile)
    }

    fn taken(&self, key: TileKey) {
        let mut queue = self.shared.queue.lock().expect("a worker panicked");
        queue.busy.remove(&key);
    }
}

impl Drop for TileLoader {
    /// Stops the workers once they've finished the tile they're on. They
    /// aren't waited for: one may be waiting on a slow server.
    fn drop(&mut self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.stop = true;
            queue.wanted.clear();
        }
        self.shared.wake.notify_all();
    }
}

/// A worker: reads the most wanted tile, sends it, repeats until stopped.
fn work(
    shared: &Shared,
    sender: &Sender<LoadedTile>,
    raster: &Raster,
    kind: RasterKind,
    notify: &(dyn Fn() + Send + Sync),
) {
    loop {
        let key = {
            let mut queue = shared.queue.lock().expect("another worker panicked");
            loop {
                if queue.stop {
                    return;
                }
                if let Some(key) = queue.wanted.pop_front() {
                    queue.busy.insert(key);
                    break key;
                }
                queue = shared.wake.wait(queue).expect("another worker panicked");
            }
        };
        let result = read_tile(raster, kind, key);
        if sender.send(LoadedTile { key, result }).is_err() {
            return;
        }
        notify();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn raster(name: &str) -> Arc<Raster> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/raster")
            .join(name);
        Arc::new(Raster::open(path.to_str().unwrap()).unwrap())
    }

    #[test]
    fn mipmaps_should_halve_down_to_one_texel_weighting_by_alpha() {
        // 3 x 2: an opaque red and white pixel, and a transparent black one
        // that mustn't darken them.
        let rgba = vec![
            255, 0, 0, 255, /**/ 255, 255, 255, 255, /**/ 0, 0, 0, 0, //
            255, 0, 0, 255, /**/ 255, 255, 255, 255, /**/ 0, 0, 0, 0,
        ];
        let mips = mipmaps(3, 2, rgba);
        let sizes: Vec<usize> = mips.iter().map(|mip| mip.len() / 4).collect();
        assert_eq!(sizes, [6, 1]);
        // Two red, two white and two clear: pink, two thirds opaque.
        assert_eq!(mips[1], [255, 128, 128, 170]);
    }

    #[test]
    fn mipmaps_of_a_fully_transparent_image_should_stay_transparent() {
        let mips = mipmaps(2, 2, vec![0; 16]);
        assert_eq!(mips[1], [0, 0, 0, 0]);
    }

    #[test]
    fn rasters_should_be_drawn_as_images_or_heights_by_their_samples() {
        assert_eq!(
            RasterKind::of(raster("rgb-cog.tif").info()),
            RasterKind::Image
        );
        assert_eq!(
            RasterKind::of(raster("dsm-cog.tif").info()),
            RasterKind::Heights
        );
    }

    #[test]
    fn a_height_tile_should_reach_into_the_next_tiles_first_pixels() {
        let dsm = raster("dsm-cog.tif");
        // 100 x 60 in 32 px tiles: (0, 0) borrows a column and a row; the
        // last column of tiles has none to borrow.
        let tile = read_tile(&dsm, RasterKind::Heights, TileKey::new(0, 0, 0)).unwrap();
        assert_eq!(tile.window, PixelWindow::new(0, 0, 33, 33));
        let last = read_tile(&dsm, RasterKind::Heights, TileKey::new(0, 3, 1)).unwrap();
        assert_eq!(last.window, PixelWindow::new(96, 32, 4, 28));
        let TilePixels::Heights { values, range } = tile.pixels else {
            panic!("heights");
        };
        assert_eq!(values.len(), 33 * 33);
        let (low, high) = range.unwrap();
        assert!(100.0 <= low && low < high && high < 125.0, "{low}..{high}");
    }

    #[test]
    fn an_image_tile_should_come_with_mipmaps() {
        let rgb = raster("rgb-cog.tif");
        let tile = read_tile(&rgb, RasterKind::Image, TileKey::new(0, 0, 0)).unwrap();
        assert_eq!(tile.window, PixelWindow::new(0, 0, 64, 64));
        let TilePixels::Image { mips } = &tile.pixels else {
            panic!("an image");
        };
        assert_eq!(mips.len(), 7, "64, 32, … 1");
        assert_eq!(
            tile.gpu_bytes(),
            (64 * 64 + 32 * 32 + 16 * 16 + 64 + 16 + 4 + 1) * 4
        );
    }

    #[test]
    fn the_loader_should_read_what_is_wanted_and_nothing_twice() {
        let rgb = raster("rgb-cog.tif");
        let loader = TileLoader::spawn(rgb, RasterKind::Image, || {});
        let wanted = [
            TileKey::new(2, 0, 0),
            TileKey::new(1, 0, 0),
            TileKey::new(1, 1, 0),
        ];
        loader.want(wanted);
        let mut got = Vec::new();
        while let Some(tile) = loader.recv() {
            assert!(tile.result.is_ok(), "{:?}", tile.key);
            got.push(tile.key);
        }
        got.sort();
        let mut expected = wanted.to_vec();
        expected.sort();
        assert_eq!(got, expected);
        // A tile that doesn't exist fails rather than hanging.
        loader.want([TileKey::new(0, 99, 0)]);
        let failed = loader.recv().unwrap();
        assert!(failed.result.is_err());
        assert_eq!(loader.pending(), 0);
    }
}
