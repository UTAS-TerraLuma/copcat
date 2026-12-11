//! A background thread that keeps one COPC reader open and streams octree
//! nodes to the UI as the camera asks for them.
//!
//! The UI sends the full list of nodes it still needs, in priority order,
//! whenever that list changes. The worker replaces its queue with the newest
//! list between downloads, so nodes the camera has moved away from are dropped
//! without ever being fetched.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Instant;

use copc_streaming::{
    ByteSource, Chunk, CopcError, CopcHeader, CopcStreamingReader, Fields, FileSource,
    HierarchyEntry, VoxelKey,
};
use eframe::egui;

use crate::cloud::{self, CloudInfo, LoadError, Location};
use crate::dimensions::{DimensionReader, NodeScalar, ScalarDimension};
use crate::filter::{FilterColumn, FilterDimension, MAX_FILTERS};
use crate::heights::{ExtraDimension, HeightKind, HeightSettings, HeightSource, PerHeight};
use crate::http_source::{HttpSource, MAX_PARALLEL_REQUESTS};
use crate::lod::{Octree, OctreeShape, PointSpread};

/// Nodes downloaded per round trip. Matching the HTTP source's parallelism keeps
/// every connection busy, and small batches let the worker react quickly when
/// the camera moves.
const BATCH_SIZE: usize = MAX_PARALLEL_REQUESTS;

pub struct OpenedCloud {
    pub info: CloudInfo,
    pub octree: Octree,
}

/// A decoded node, or why it failed.
pub type NodeResult = Result<NodeData, String>;

pub struct NodeData {
    pub points: NodePoints,
    /// 16-bit RGB plus padding, one per position, if the file has colour.
    pub colors: Option<Vec<[u16; 4]>>,
    /// LAS classification, one per position. Widened to `u32` because GPU
    /// vertex strides must be a multiple of 4 bytes.
    pub classes: Vec<u32>,
    /// The values of the dimension being coloured by, one per position, if
    /// one was asked for ([`Decode::dimension`]) and the file has it.
    pub scalar: Option<NodeScalar>,
    /// The values of each dimension filtered by ([`Decode::filters`]), in
    /// the order asked for, one per position. A dimension the file doesn't
    /// have is left out.
    pub filters: Vec<FilterColumn>,
    /// How the points are spread, for sizing them adaptively.
    pub spread: PointSpread,
}

/// What to decode into each node, besides positions, colours and classes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decode {
    /// The dimension being coloured by, if any.
    pub dimension: Option<ScalarDimension>,
    /// The different dimensions filtered by, at most [`MAX_FILTERS`] (see
    /// [`crate::filter::decoded_dimensions`]).
    pub filters: Vec<FilterDimension>,
}

/// A node's positions, and the heights it stores outside Z.
pub struct NodePoints {
    /// Metres relative to [`CloudInfo::origin`], with the file's Z.
    pub positions: Vec<[f32; 3]>,
    /// Heights read from extra dimensions, one per position, relative to the
    /// origin's Z like `positions`. `None` for a height in Z, or missing.
    pub extra_heights: PerHeight<Option<Vec<f32>>>,
}

impl NodePoints {
    /// Point `i`'s `kind` height: its Z, unless that height is elsewhere.
    pub fn height(&self, kind: HeightKind, i: usize) -> f32 {
        match &self.extra_heights[kind] {
            Some(heights) => heights[i],
            None => self.positions[i][2],
        }
    }

    /// The lowest and highest `kind` height, or `None` if there are no points.
    pub fn height_range(&self, kind: HeightKind) -> Option<(f32, f32)> {
        (0..self.positions.len())
            .map(|i| self.height(kind, i))
            .fold(None, |range, z| match range {
                None => Some((z, z)),
                Some((low, high)) => Some((low.min(z), high.max(z))),
            })
    }
}

pub enum Event {
    /// The header and hierarchy are loaded. Always the first event on success.
    /// Boxed so the other, frequent variants don't pay for its size.
    Opened(Box<OpenedCloud>),
    /// These nodes are being downloaded now.
    Fetching(Vec<VoxelKey>),
    Node {
        key: VoxelKey,
        result: NodeResult,
    },
    /// The file couldn't be opened. The worker has stopped.
    Failed(LoadError),
}

enum Request {
    /// Replaces the download queue. Highest priority first.
    Want(Vec<VoxelKey>),
    /// The UI dropped this node, so fetch it again if it's wanted later.
    Evicted(VoxelKey),
    /// These nodes failed; fetch them again if they're wanted.
    Retry(Vec<VoxelKey>),
    /// Decode these from now on, so fetch every node again when it's
    /// wanted, unless they're what was being decoded already.
    Decode(Decode),
}

/// Handle to the loader thread. Dropping it stops the thread once its
/// current batch finishes.
pub struct Loader {
    requests: Sender<Request>,
    events: Receiver<Event>,
}

impl Loader {
    /// Opens `source`, reading heights from where `heights` says. Positions
    /// are relative to the file's octree centre.
    pub fn spawn(source: String, heights: HeightSettings, ctx: egui::Context) -> Self {
        Self::start(source, heights, ctx, None)
    }

    /// Opens `source` like [`Loader::spawn`], but with positions (and
    /// heights) relative to `origin`, in the file's coordinates, instead of
    /// its own octree centre: another cloud's, so both are in one frame.
    ///
    /// An `f32` keeps sub-millimetre precision only near the origin, which is
    /// fine for clouds that overlap; one kilometres away loses some.
    pub fn spawn_in_frame(
        source: String,
        heights: HeightSettings,
        ctx: egui::Context,
        origin: [f64; 3],
    ) -> Self {
        Self::start(source, heights, ctx, Some(origin))
    }

    fn start(
        source: String,
        heights: HeightSettings,
        ctx: egui::Context,
        frame: Option<[f64; 3]>,
    ) -> Self {
        let (request_sender, request_receiver) = mpsc::channel();
        let (event_sender, event_receiver) = mpsc::channel();
        thread::spawn(move || {
            let events = Events {
                sender: event_sender,
                ctx,
            };
            let opening = Opening {
                input: &source,
                heights: &heights,
                frame,
            };
            run(&opening, &request_receiver, &events);
        });
        Self {
            requests: request_sender,
            events: event_receiver,
        }
    }

    /// Replaces the download queue with `keys`, highest priority first.
    pub fn want(&self, keys: Vec<VoxelKey>) {
        // Sending only fails once the worker has exited, which `try_recv`
        // reports as `Disconnected`, so there's nothing more to do here.
        let _ = self.requests.send(Request::Want(keys));
    }

    /// Tells the worker the UI dropped `key`, so it may be fetched again.
    pub fn evicted(&self, key: VoxelKey) {
        let _ = self.requests.send(Request::Evicted(key));
    }

    /// Tells the worker to fetch `keys` again, which failed, the next time
    /// they're wanted. Send before the [`Loader::want`] that asks for them.
    pub fn retry(&self, keys: Vec<VoxelKey>) {
        let _ = self.requests.send(Request::Retry(keys));
    }

    /// Decodes the values of `decode`'s dimensions into each node from now
    /// on. Unless that's what was decoded so far, nodes already sent may be
    /// fetched again, to decode them with these: send before the
    /// [`Loader::want`] that asks for them.
    pub fn decode(&self, decode: Decode) {
        let _ = self.requests.send(Request::Decode(decode));
    }

    pub fn try_recv(&self) -> Result<Event, TryRecvError> {
        self.events.try_recv()
    }

    /// Waits for the next event. `None` if the worker has exited.
    pub fn recv(&self) -> Option<Event> {
        self.events.recv().ok()
    }
}

/// The worker's side of the event channel.
struct Events {
    sender: Sender<Event>,
    ctx: egui::Context,
}

impl Events {
    /// Returns `false` once the UI has dropped the [`Loader`], so the worker can stop.
    fn send(&self, event: Event) -> bool {
        let delivered = self.sender.send(event).is_ok();
        // egui only redraws on input, so wake it to show the news.
        self.ctx.request_repaint();
        delivered
    }
}

/// What to open, and how.
struct Opening<'a> {
    /// The path or URL, as given.
    input: &'a str,
    heights: &'a HeightSettings,
    /// The origin positions are relative to, if not the octree's centre.
    frame: Option<[f64; 3]>,
}

fn run(opening: &Opening<'_>, requests: &Receiver<Request>, events: &Events) {
    let result = match Location::parse(opening.input) {
        Ok(Location::Http(url)) => serve(HttpSource::new(url), opening, requests, events),
        Ok(Location::File(path)) => match FileSource::open(&path) {
            Ok(file) => serve(file, opening, requests, events),
            Err(source) => Err(LoadError::OpenFile { path, source }),
        },
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        events.send(Event::Failed(error));
    }
}

/// Opens the file, then answers requests until the UI hangs up.
///
/// Generic over the byte source so local files and HTTP share one code path.
/// `copc-streaming` is async, but both sources block internally, so driving
/// it with `pollster` on this thread needs no async runtime.
fn serve<S: ByteSource>(
    source: S,
    opening: &Opening<'_>,
    requests: &Receiver<Request>,
    events: &Events,
) -> Result<(), LoadError> {
    let started = Instant::now();
    let reader = pollster::block_on(async {
        let mut reader = CopcStreamingReader::open(source).await?;
        // Each entry is 32 bytes, so even big clouds have a small hierarchy.
        reader.load_all_hierarchy().await?;
        Ok::<_, CopcError>(reader)
    })?;

    let dimensions = cloud::extra_dimensions(reader.header());
    let names: Vec<String> = dimensions
        .iter()
        .filter(|dimension| dimension.is_number())
        .map(|dimension| dimension.name.clone())
        .collect();
    let sources = opening
        .heights
        .resolve(&names)
        .map_err(LoadError::Heights)?;
    let extra_heights = sources.map(|_, source| match source {
        Some(HeightSource::Extra(name)) => dimensions.iter().find(|d| d.name == *name).cloned(),
        _ => None,
    });
    let mut info = CloudInfo::from_header(
        reader.header(),
        opening.input,
        started.elapsed(),
        names,
        sources,
    );
    if let Some(frame) = opening.frame {
        info.origin = frame;
    }
    let origin = info.origin;
    let copc_info = reader.copc_info();
    let octree = Octree::new(
        copc_info.halfsize as f32,
        copc_info.spacing as f32,
        info.local_bounds(),
        reader
            .entries()
            .map(|(key, entry)| (*key, entry.point_count))
            .collect(),
    )
    .centred_at(info.local_octree_centre());
    let shape = octree.shape();
    if !events.send(Event::Opened(Box::new(OpenedCloud { info, octree }))) {
        return Ok(());
    }

    let mut queue = FetchQueue::default();
    // How to read what's decoded into each node.
    let mut readers = Readers::default();
    let apply = |request: Request, queue: &mut FetchQueue, readers: &mut Readers| {
        if let Request::Decode(wanted) = &request {
            *readers = Readers::new(wanted, &dimensions);
        }
        queue.apply(request);
    };
    loop {
        // Sleep until there's work, then catch up on every request since, so
        // the queue reflects where the camera is now.
        if queue.is_empty() {
            match requests.recv() {
                Ok(request) => apply(request, &mut queue, &mut readers),
                Err(_) => return Ok(()),
            }
        }
        loop {
            match requests.try_recv() {
                Ok(request) => apply(request, &mut queue, &mut readers),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }

        let batch = queue.next_batch();
        if batch.is_empty() {
            continue;
        }
        if !events.send(Event::Fetching(batch.clone())) {
            return Ok(());
        }
        let decoding = Decoding {
            origin,
            shape,
            extra_heights: &extra_heights,
            readers: &readers,
        };
        let results = fetch_nodes(&reader, &batch, &decoding);
        for (key, result) in batch.into_iter().zip(results) {
            if !events.send(Event::Node { key, result }) {
                return Ok(());
            }
        }
    }
}

/// The worker's download queue.
#[derive(Default)]
struct FetchQueue {
    pending: VecDeque<VoxelKey>,
    /// Nodes already fetched (or failed). The UI may ask for a node that is
    /// on its way back, because it sent the request before receiving the node;
    /// this stops it being fetched twice.
    delivered: HashSet<VoxelKey>,
    /// What's decoded into the nodes delivered.
    decoding: Decode,
}

impl FetchQueue {
    fn apply(&mut self, request: Request) {
        match request {
            Request::Want(keys) => {
                self.pending = keys
                    .into_iter()
                    .filter(|key| !self.delivered.contains(key))
                    .collect();
            }
            Request::Evicted(key) => {
                self.delivered.remove(&key);
            }
            Request::Retry(keys) => {
                for key in keys {
                    self.delivered.remove(&key);
                }
            }
            // Every node is decoded again with the new dimensions.
            Request::Decode(decode) => {
                if decode != self.decoding {
                    self.decoding = decode;
                    self.delivered.clear();
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn next_batch(&mut self) -> Vec<VoxelKey> {
        let count = self.pending.len().min(BATCH_SIZE);
        let batch: Vec<_> = self.pending.drain(..count).collect();
        self.delivered.extend(&batch);
        batch
    }
}

/// How to read what a [`Decode`] asks for from a file's nodes.
#[derive(Clone, Debug, Default)]
struct Readers {
    /// The dimension being coloured by, if any.
    scalar: Option<DimensionReader>,
    /// The dimensions filtered by, in order, with how to read each: `None`
    /// for classification, which is always decoded.
    filters: Vec<(FilterDimension, Option<DimensionReader>)>,
}

impl Readers {
    /// Readers for what `decode` asks for, in a file with the extra
    /// dimensions `extra`. Dimensions the file doesn't have are left out.
    fn new(decode: &Decode, extra: &[ExtraDimension]) -> Self {
        let filters = decode
            .filters
            .iter()
            .take(MAX_FILTERS)
            .filter_map(|dimension| match dimension {
                FilterDimension::Classification => Some((dimension.clone(), None)),
                FilterDimension::Scalar(scalar) => {
                    let reader = DimensionReader::new(scalar.clone(), extra)?;
                    Some((dimension.clone(), Some(reader)))
                }
            })
            .collect();
        Self {
            scalar: decode
                .dimension
                .clone()
                .and_then(|wanted| DimensionReader::new(wanted, extra)),
            filters,
        }
    }

    /// The layers to decompress for them, besides those always decoded.
    fn fields(&self) -> Fields {
        let filters = self
            .filters
            .iter()
            .filter_map(|(_, reader)| reader.as_ref());
        self.scalar
            .iter()
            .chain(filters)
            .fold(Fields::empty(), |fields, reader| fields | reader.fields())
    }
}

/// What to decode from each node, besides positions, colours and classes.
#[derive(Clone, Copy)]
struct Decoding<'a> {
    /// Positions (and heights) are relative to this.
    origin: [f64; 3],
    /// The octree's cube, in the same local coordinates.
    shape: OctreeShape,
    /// The heights read from extra dimensions.
    extra_heights: &'a PerHeight<Option<ExtraDimension>>,
    /// The dimensions being coloured and filtered by.
    readers: &'a Readers,
}

/// Downloads `keys` in one batched read, then decodes them in parallel.
/// Returns one result per key, in the same order.
fn fetch_nodes<S: ByteSource>(
    reader: &CopcStreamingReader<S>,
    keys: &[VoxelKey],
    decoding: &Decoding<'_>,
) -> Vec<NodeResult> {
    let (entries, compressed) = match download(reader, keys) {
        Ok(downloaded) => downloaded,
        Err(error) => {
            let message = error.to_string();
            return keys.iter().map(|_| Err(message.clone())).collect();
        }
    };
    let header = reader.header();
    // LAZ decoding is CPU-bound and single-threaded per node, so give each
    // node its own thread. `scope` lets the threads borrow the downloaded data.
    thread::scope(|scope| {
        let workers: Vec<_> = compressed
            .iter()
            .zip(&entries)
            .map(|(bytes, entry)| scope.spawn(move || decode_node(bytes, entry, header, decoding)))
            .collect();
        workers
            .into_iter()
            .map(|worker| match worker.join() {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(_) => Err("the decoding thread panicked".to_owned()),
            })
            .collect()
    })
}

/// Fetches the compressed bytes of every node in one `read_ranges` call, which
/// the HTTP source spreads across parallel requests.
fn download<S: ByteSource>(
    reader: &CopcStreamingReader<S>,
    keys: &[VoxelKey],
) -> Result<(Vec<HierarchyEntry>, Vec<Vec<u8>>), CopcError> {
    let entries = keys
        .iter()
        .map(|key| {
            reader
                .get(key)
                .cloned()
                .ok_or(CopcError::NodeNotFound(*key))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ranges: Vec<_> = entries
        .iter()
        .map(|entry| (entry.offset, u64::from(entry.byte_size)))
        .collect();
    let compressed = pollster::block_on(reader.source().read_ranges(&ranges))?;
    Ok((entries, compressed))
}

fn decode_node(
    compressed: &[u8],
    entry: &HierarchyEntry,
    header: &CopcHeader,
    decoding: &Decoding<'_>,
) -> Result<NodeData, CopcError> {
    let Decoding {
        origin,
        shape,
        extra_heights,
        readers,
    } = *decoding;
    // Only the layers we draw: skipping the others saves most of the decode time.
    let format = header.las_header().point_format();
    let mut fields = Fields::Z | Fields::CLASSIFICATION;
    if format.has_color {
        fields |= Fields::RGB;
    }
    if extra_heights.0.iter().any(Option::is_some) {
        fields |= Fields::EXTRA_BYTES;
    }
    fields |= readers.fields();
    let chunk = Chunk::decompress(
        compressed,
        entry,
        header.laz_vlr(),
        header.las_header(),
        fields,
    )?;
    let positions: Vec<[f32; 3]> = chunk
        .positions()
        .ok_or(CopcError::PartialDecode(chunk.fields))?
        .map(|position| cloud::to_local(position, origin))
        .collect();
    let spread = PointSpread::measure(&shape, &entry.key, &positions);
    // Each point's extra bytes are the end of its record.
    let cloud = chunk.cloud();
    let record_len = cloud.record_len();
    let extra_start = record_len - usize::from(format.extra_bytes);
    let extra_heights = extra_heights.map(|_, dimension| {
        let dimension = dimension.as_ref()?;
        let heights = cloud
            .raw_bytes()
            .chunks_exact(record_len)
            .map(|record| {
                // NaN, which nothing draws, if the bytes can't be read.
                let value = dimension.read(&record[extra_start..]).unwrap_or(f64::NAN);
                (value - origin[2]) as f32
            })
            .collect();
        Some(heights)
    });
    // `rgb()` is `None` when the format has no colour, which is what we want.
    // The fourth channel pads to the GPU's Unorm16x4 vertex format.
    let colors = chunk
        .rgb()
        .map(|rgb| rgb.map(|(r, g, b)| [r, g, b, u16::MAX]).collect());
    let classes: Vec<u32> = chunk
        .classification()
        .ok_or(CopcError::PartialDecode(chunk.fields))?
        .map(u32::from)
        .collect();
    let scalar = readers
        .scalar
        .as_ref()
        .and_then(|scalar| scalar.read(&chunk, extra_start));
    let filters = readers
        .filters
        .iter()
        .filter_map(|(_, reader)| match reader {
            None => Some(FilterColumn::of_classes(&classes)),
            Some(reader) => reader
                .read(&chunk, extra_start)
                .map(FilterColumn::of_scalar),
        })
        .collect();
    Ok(NodeData {
        points: NodePoints {
            positions,
            extra_heights,
        },
        colors,
        classes,
        scalar,
        filters,
        spread,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn key(level: i32, x: i32) -> VoxelKey {
        VoxelKey {
            level,
            x,
            y: 0,
            z: 0,
        }
    }

    #[test]
    fn fetch_queue_should_take_batches_in_priority_order() {
        let mut queue = FetchQueue::default();
        let wanted: Vec<_> = (0..20).map(|x| key(5, x)).collect();
        queue.apply(Request::Want(wanted.clone()));
        assert_eq!(queue.next_batch(), wanted[..BATCH_SIZE]);
    }

    #[test]
    fn fetch_queue_should_drop_keys_no_longer_wanted() {
        let mut queue = FetchQueue::default();
        queue.apply(Request::Want(vec![key(1, 0), key(1, 1)]));
        queue.apply(Request::Want(vec![key(1, 1)]));
        assert_eq!(queue.next_batch(), vec![key(1, 1)]);
    }

    #[test]
    fn fetch_queue_should_skip_keys_already_delivered() {
        let mut queue = FetchQueue::default();
        queue.apply(Request::Want(vec![key(1, 0)]));
        queue.next_batch();
        // The UI asked again before it received the node.
        queue.apply(Request::Want(vec![key(1, 0), key(1, 1)]));
        assert_eq!(queue.next_batch(), vec![key(1, 1)]);
    }

    #[test]
    fn fetch_queue_should_refetch_evicted_keys() {
        let mut queue = FetchQueue::default();
        queue.apply(Request::Want(vec![key(1, 0)]));
        queue.next_batch();
        queue.apply(Request::Evicted(key(1, 0)));
        queue.apply(Request::Want(vec![key(1, 0)]));
        assert_eq!(queue.next_batch(), vec![key(1, 0)]);
    }

    #[test]
    fn fetch_queue_should_refetch_retried_keys() {
        let mut queue = FetchQueue::default();
        queue.apply(Request::Want(vec![key(1, 0), key(1, 1)]));
        queue.next_batch();
        // Both failed; only the first is retried.
        queue.apply(Request::Retry(vec![key(1, 0)]));
        queue.apply(Request::Want(vec![key(1, 0), key(1, 1)]));
        assert_eq!(queue.next_batch(), vec![key(1, 0)]);
    }

    /// Opens `source` and fetches its root node through a real loader thread.
    fn fetch_root(source: &str) -> NodeData {
        let loader = Loader::spawn(
            source.to_owned(),
            HeightSettings::default(),
            egui::Context::default(),
        );
        open_with_root(&loader).1
    }

    /// What `loader` opened, and its root node.
    fn open_with_root(loader: &Loader) -> (OpenedCloud, NodeData) {
        let mut opened = None;
        loop {
            match loader.events.recv_timeout(Duration::from_secs(120)) {
                Ok(Event::Opened(cloud)) => {
                    opened = Some(*cloud);
                    loader.want(vec![VoxelKey::ROOT]);
                }
                Ok(Event::Fetching(_)) => {}
                Ok(Event::Node { result, .. }) => {
                    return (opened.expect("opened first"), result.unwrap());
                }
                Ok(Event::Failed(error)) => panic!("{error}"),
                Err(error) => panic!("{error}"),
            }
        }
    }

    /// The synthetic fixture in `tests/data`.
    fn fixture() -> String {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/fixture.copc.laz").to_owned()
    }

    /// The fixture opened on its own, then again in the frame of its own
    /// octree centre moved by `shift` metres.
    fn fixture_twice(shift: [f64; 3]) -> [(OpenedCloud, NodeData); 2] {
        let ctx = egui::Context::default();
        let alone = Loader::spawn(fixture(), HeightSettings::default(), ctx.clone());
        let alone = open_with_root(&alone);
        let origin = std::array::from_fn(|i| alone.0.info.origin[i] + shift[i]);
        let framed = Loader::spawn_in_frame(fixture(), HeightSettings::default(), ctx, origin);
        [alone, open_with_root(&framed)]
    }

    /// Every node of `octree` down to level 3.
    fn keys(octree: &Octree) -> Vec<VoxelKey> {
        let mut level = vec![VoxelKey::ROOT];
        let mut keys = Vec::new();
        for _ in 0..=3 {
            keys.extend(level.iter().filter(|key| octree.point_count(key).is_some()));
            level = level.iter().flat_map(|key| key.children()).collect();
        }
        keys
    }

    #[test]
    fn spawn_in_frame_should_decode_a_cloud_in_its_own_frame_unchanged() {
        let [(a, a_root), (b, b_root)] = fixture_twice([0.0; 3]);
        assert_eq!(b.info.origin, a.info.origin);
        assert_eq!(b.info.local_octree_centre(), glam::Vec3::ZERO);
        let keys = keys(&a.octree);
        assert!(keys.len() > 1, "{keys:?}");
        for key in keys {
            assert_eq!(b.octree.node_bounds(&key), a.octree.node_bounds(&key));
        }
        assert_eq!(b_root.points.positions, a_root.points.positions);
    }

    #[test]
    fn spawn_in_frame_should_move_positions_and_nodes_by_the_frames_offset() {
        let shift = [30.0, -20.0, 5.0];
        let [(a, a_root), (b, b_root)] = fixture_twice(shift);
        let offset = glam::Vec3::new(30.0, -20.0, 5.0);
        // The octree centre is the frame's origin moved back.
        assert_eq!(b.info.octree_centre, a.info.octree_centre);
        assert_eq!(b.info.local_octree_centre(), -offset);
        for key in keys(&a.octree) {
            let (a_min, a_max) = a.octree.node_bounds(&key);
            let (b_min, b_max) = b.octree.node_bounds(&key);
            assert!(
                b_min.abs_diff_eq(a_min - offset, 1e-3) && b_max.abs_diff_eq(a_max - offset, 1e-3),
                "{key:?}: {:?} vs {:?}",
                (a_min, a_max),
                (b_min, b_max)
            );
        }
        for (a, b) in a_root.points.positions.iter().zip(&b_root.points.positions) {
            let moved = glam::Vec3::from(*a) - offset;
            assert!(
                glam::Vec3::from(*b).abs_diff_eq(moved, 1e-3),
                "{a:?} vs {b:?}"
            );
        }
    }

    /// The next node `loader` delivers.
    fn next_node(loader: &Loader) -> NodeData {
        loop {
            match loader.events.recv_timeout(Duration::from_secs(120)) {
                Ok(Event::Node { result, .. }) => return result.unwrap(),
                Ok(Event::Failed(error)) => panic!("{error}"),
                Ok(_) => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    #[test]
    fn loader_should_decode_the_dimension_asked_for_and_refetch_when_it_changes() {
        let loader = Loader::spawn(
            fixture_dims(),
            HeightSettings::default(),
            egui::Context::default(),
        );
        let confidence = ScalarDimension::Extra("Confidence".to_owned());
        loader.decode(colouring_by(Some(confidence.clone())));
        let (opened, root) = open_with_root(&loader);
        assert!(opened.info.dimensions.contains(&confidence));
        let scalar = root.scalar.expect("Confidence decoded");
        assert_eq!(scalar.dimension, confidence);
        assert_eq!(scalar.values.len(), root.points.positions.len());
        let values: Vec<f64> = (0..scalar.values.len()).map(|i| scalar.value(i)).collect();
        // The generator's confidences run from 0.1 (trees) to 0.95.
        assert!(
            values.iter().all(|v| (0.09..0.96).contains(v)),
            "{values:?}"
        );

        // Another dimension: the root again, with intensities this time.
        loader.decode(colouring_by(Some(ScalarDimension::INTENSITY)));
        loader.want(vec![VoxelKey::ROOT]);
        let root = next_node(&loader);
        let scalar = root.scalar.expect("intensity decoded");
        assert_eq!(scalar.dimension, ScalarDimension::INTENSITY);
        let max = (0..scalar.values.len())
            .map(|i| scalar.value(i))
            .fold(0.0, f64::max);
        assert!((200.0..=65_535.0).contains(&max), "{max}");

        // None: no values.
        loader.decode(colouring_by(None));
        loader.want(vec![VoxelKey::ROOT]);
        assert!(next_node(&loader).scalar.is_none());
    }

    /// Decoding `dimension` to colour by, and nothing to filter by.
    fn colouring_by(dimension: Option<ScalarDimension>) -> Decode {
        Decode {
            dimension,
            filters: Vec::new(),
        }
    }

    /// The fixture with intensities and confidences.
    fn fixture_dims() -> String {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/fixture-dims.copc.laz"
        )
        .to_owned()
    }

    #[test]
    fn loader_should_decode_the_filter_columns_asked_for_and_refetch_when_they_change() {
        let loader = Loader::spawn(
            fixture_dims(),
            HeightSettings::default(),
            egui::Context::default(),
        );
        let confidence = FilterDimension::Scalar(ScalarDimension::Extra("Confidence".to_owned()));
        let nir = FilterDimension::Scalar(ScalarDimension::Standard(
            crate::dimensions::StandardDimension::Nir,
        ));
        // Intensity to colour by, and confidence and class to filter by; the
        // file has no NIR, so that's left out.
        loader.decode(Decode {
            dimension: Some(ScalarDimension::INTENSITY),
            filters: vec![confidence.clone(), nir, FilterDimension::Classification],
        });
        let (_, root) = open_with_root(&loader);
        let count = root.points.positions.len();
        assert_eq!(
            root.scalar.map(|scalar| scalar.dimension),
            Some(ScalarDimension::INTENSITY)
        );
        let dimensions: Vec<&FilterDimension> = root
            .filters
            .iter()
            .map(|column| &column.dimension)
            .collect();
        assert_eq!(dimensions, [&confidence, &FilterDimension::Classification]);
        let [confidences, classes] = &root.filters[..] else {
            unreachable!()
        };
        assert_eq!(confidences.values.len(), count);
        // The generator's confidences run from 0.1 (trees) to 0.95.
        assert!((0..count).all(|i| (0.09..0.96).contains(&confidences.value(i))));
        let as_classes: Vec<u32> = (0..count).map(|i| classes.value(i) as u32).collect();
        assert_eq!(as_classes, root.classes);

        // Only classification now: the root again, with one column.
        loader.decode(Decode {
            dimension: Some(ScalarDimension::INTENSITY),
            filters: vec![FilterDimension::Classification],
        });
        loader.want(vec![VoxelKey::ROOT]);
        let root = next_node(&loader);
        assert_eq!(root.filters.len(), 1);
        assert_eq!(root.filters[0].dimension, FilterDimension::Classification);
    }

    #[test]
    fn fetch_queue_should_refetch_only_when_what_is_decoded_changes() {
        let mut queue = FetchQueue::default();
        let confidence = FilterDimension::Scalar(ScalarDimension::Extra("Confidence".to_owned()));
        let decode = Decode {
            dimension: None,
            filters: vec![confidence.clone()],
        };
        queue.apply(Request::Decode(decode.clone()));
        queue.apply(Request::Want(vec![key(1, 0)]));
        assert_eq!(queue.next_batch(), vec![key(1, 0)]);
        // The same again (a filter's value changed, say): nothing refetched.
        queue.apply(Request::Decode(decode.clone()));
        queue.apply(Request::Want(vec![key(1, 0)]));
        assert!(queue.next_batch().is_empty());
        // Another dimension to filter by: decoded again.
        queue.apply(Request::Decode(Decode {
            dimension: None,
            filters: vec![confidence, FilterDimension::Classification],
        }));
        queue.apply(Request::Want(vec![key(1, 0)]));
        assert_eq!(queue.next_batch(), vec![key(1, 0)]);
    }

    /// Hits the network, so it only runs with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn loader_should_read_autzen_root_over_https() {
        let positions =
            fetch_root("https://s3.amazonaws.com/hobu-lidar/autzen-classified.copc.laz")
                .points
                .positions;
        assert_eq!(positions.len(), 61_201);
    }

    /// Metashape writes 0xAABB in the laszip VLR's reserved field, which
    /// copc-reader 0.9 rejected. Hits the network, like the test above.
    #[test]
    #[ignore]
    fn loader_should_read_metashape_file_with_aabb_vlr_reserved() {
        let node = fetch_root(
            "https://object-store.rc.nectar.org.au/v1/AUTH_4df2f67c2eed48a2aaeeed008a4bf0de/naturescan-drone/NSNSMDD001_20260425_m3m01/level2_ard/NSNSMDD001_20260425_m3m01_pc.copc.laz",
        );
        assert!(!node.points.positions.is_empty());
    }
}
