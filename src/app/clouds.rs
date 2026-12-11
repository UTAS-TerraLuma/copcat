//! The clouds drawn: the one shown (A) and, while comparing, the one
//! compared with it (B), with which of them are shown, plus every other
//! open cloud, which isn't drawn. Everything that looks at the clouds
//! together is here: choosing their nodes within one point budget, the
//! bounds of what's shown, and how each is drawn.

use std::collections::HashSet;

use copc_streaming::VoxelKey;
use glam::Vec3;

use crate::cloud::{CloudSlot, LayerId, NodeId, PerCloud};
use crate::dimensions::{self, ScalarDimension, ValueRange};
use crate::filter::{self, FilterDimension, PointFilter};
use crate::heights::HeightKind;
use crate::lod::{self, LodSettings, Selection};
use crate::renderer::{LineVertex, PointColor, PointRenderer};
use crate::subcloud::Footprint;

use crate::difference::DifferenceStyle;
use crate::theme::Theme;

use super::layers::{Layer, open_sessions, open_sessions_mut};
use super::session::{Session, Views};
use super::settings::{ColorMode, ViewSettings};

/// The GPU cache may hold this many times the point budget, over every open
/// cloud. The headroom keeps recently seen nodes around, so looking back at
/// them (or switching back to a cloud) doesn't refetch them.
const GPU_CACHE_FACTOR: u64 = 3;

/// The open clouds, read-only. Cheap to copy.
#[derive(Clone, Copy)]
pub(crate) struct Clouds<'a> {
    /// The cloud shown, or the first of the two compared.
    pub(crate) a: &'a Session,
    /// The cloud compared with A, while comparing and once it's open.
    pub(crate) b: Option<&'a Session>,
    /// Which of A and B are shown. A hidden cloud chooses no nodes and isn't
    /// drawn.
    pub(crate) visible: PerCloud<bool>,
    /// Every open layer, A and B among them.
    pub(crate) layers: &'a [Layer],
}

/// The open clouds, to choose their nodes each frame.
pub(crate) struct CloudsMut<'a> {
    pub(crate) layers: &'a mut [Layer],
    /// The clouds drawn as A and B. A is open.
    pub(crate) a: LayerId,
    pub(crate) b: Option<LayerId>,
    pub(crate) visible: PerCloud<bool>,
}

impl<'a> Clouds<'a> {
    /// The clouds `a` and `b` (if it's open) of `layers`, if `a` is open.
    pub(crate) fn of(
        layers: &'a [Layer],
        a: LayerId,
        b: Option<LayerId>,
        visible: PerCloud<bool>,
    ) -> Option<Self> {
        let session = |id: LayerId| open_sessions(layers).find(|session| session.id == id);
        Some(Self {
            a: session(a)?,
            b: b.filter(|&b| b != a).and_then(session),
            visible,
            layers,
        })
    }

    /// The clouds drawn, shown or not: A, then B while comparing.
    pub(crate) fn all(&self) -> impl Iterator<Item = &'a Session> + use<'a> {
        std::iter::once(self.a).chain(self.b)
    }

    /// Every open cloud, drawn or not, in the Layers section's order.
    pub(crate) fn every(&self) -> impl Iterator<Item = &'a Session> + use<'a> {
        open_sessions(self.layers)
    }

    /// The clouds being shown, A first.
    pub(crate) fn shown(&self) -> impl Iterator<Item = &'a Session> + use<'a> {
        let this = *self;
        self.all()
            .filter(move |session| this.visible[this.slot_of(session)])
    }

    /// Which of the clouds drawn `session` is: B only for the one compared.
    pub(crate) fn slot_of(&self, session: &Session) -> CloudSlot {
        match self.b {
            Some(b) if b.id == session.id => CloudSlot::B,
            _ => CloudSlot::A,
        }
    }

    /// The clouds drawn as A and B, for the renderer: A's for both while
    /// only it is.
    pub(crate) fn drawn_ids(&self) -> PerCloud<LayerId> {
        PerCloud {
            a: self.a.id,
            b: self.b.map_or(self.a.id, |b| b.id),
        }
    }

    /// The bounds of the clouds shown (with the height each is drawn at),
    /// or A's if neither is.
    pub(crate) fn bounds(&self) -> (Vec3, Vec3) {
        self.shown()
            .map(|session| session.octree.bounds())
            .reduce(|(min_a, max_a), (min_b, max_b)| (min_a.min(min_b), max_a.max(max_b)))
            .unwrap_or_else(|| self.a.octree.bounds())
    }

    /// The cloud to find the ground in when drawing a subcloud: A, unless
    /// only B is shown.
    pub(crate) fn ground(&self) -> &'a Session {
        match self.b {
            Some(b) if !self.visible.a && self.visible.b => b,
            _ => self.a,
        }
    }

    /// The height range of the points loaded above `footprint`, over the
    /// clouds shown (see [`lod::z_range_under`]).
    pub(crate) fn z_range_under(&self, footprint: &Footprint) -> Option<(f32, f32)> {
        self.shown()
            .filter_map(|session| {
                let known = session.octree.known_heights(session.shown);
                lod::z_range_under(&session.octree, footprint, known)
            })
            .reduce(|(low_a, high_a), (low_b, high_b)| (low_a.min(low_b), high_a.max(high_b)))
    }

    /// The nodes of the clouds shown that `selection` picks for each.
    pub(crate) fn ids(&self, selection: impl Fn(&Session) -> &[VoxelKey]) -> Vec<NodeId> {
        self.shown()
            .flat_map(|session| session.ids(selection(session)))
            .collect()
    }

    /// Whether two clouds are shown, to compare.
    pub(crate) fn comparing(&self) -> bool {
        self.b.is_some() && self.visible.a && self.visible.b
    }

    /// How to colour by difference, if `settings` say to and there are two
    /// clouds shown to compare. Otherwise the clouds are coloured by
    /// [`Self::point_colors`], which is height for Difference.
    pub(crate) fn difference(
        &self,
        settings: &ViewSettings,
        pixels_per_point: f32,
        theme: &Theme,
    ) -> Option<DifferenceStyle> {
        (settings.color_mode == ColorMode::Difference && self.comparing()).then(|| {
            settings
                .difference
                .style(pixels_per_point, theme.difference_colors())
        })
    }

    /// Each cloud's colouring for `mode`: RGB only for a cloud that has it,
    /// and `dimension` (when colouring by one) only for one that has it.
    pub(crate) fn point_colors(
        &self,
        mode: ColorMode,
        dimension: Option<&ScalarDimension>,
    ) -> PerCloud<PointColor> {
        self.per_cloud(|session| session.point_color(mode, dimension))
    }

    /// The dimensions any open cloud can be coloured by, in the Layers
    /// order, without repeats. Clouds that aren't drawn count too, so
    /// switching to one without a dimension keeps it chosen.
    pub(crate) fn dimensions(&self) -> Vec<ScalarDimension> {
        let mut dimensions = Vec::new();
        for dimension in self.every().flat_map(|session| &session.info.dimensions) {
            if !dimensions.contains(dimension) {
                dimensions.push(dimension.clone());
            }
        }
        dimensions
    }

    /// The dimensions any open cloud can be filtered by: classification,
    /// then the dimensions of each in turn. A filter of one a cloud doesn't
    /// have (see [`Session::filterable`]) leaves its points as they are.
    pub(crate) fn filterable(&self) -> Vec<FilterDimension> {
        filter::filterable(&self.dimensions())
    }

    /// The dimension to colour by, if `settings` say to colour by one: the
    /// one chosen, if a cloud has it, else intensity (see
    /// [`dimensions::effective`]).
    pub(crate) fn dimension(&self, settings: &ViewSettings) -> Option<ScalarDimension> {
        if settings.color_mode != ColorMode::Dimension {
            return None;
        }
        dimensions::effective(settings.dimension.as_ref(), &self.dimensions())
    }

    /// A range for `dimension` from the values loaded so far in the clouds
    /// shown that have it (see [`dimensions::estimate_range`]).
    pub(crate) fn dimension_range(&self, dimension: &ScalarDimension) -> Option<ValueRange> {
        let values = self
            .shown()
            .filter(|session| session.dimension_samples.dimension() == Some(dimension))
            .flat_map(|session| session.dimension_samples.values())
            .collect();
        dimensions::estimate_range(values)
    }

    /// Changes whenever [`Self::dimension_range`] might: which clouds are
    /// shown, and their samples' versions.
    pub(crate) fn dimension_samples_version(&self) -> PerCloud<Option<(LayerId, u64)>> {
        let version = |session: &Session| (session.id, session.dimension_samples.version());
        PerCloud {
            a: self.visible.a.then(|| version(self.a)),
            b: self.b.filter(|_| self.visible.b).map(version),
        }
    }

    /// The height each cloud is drawn at.
    pub(crate) fn heights(&self) -> PerCloud<HeightKind> {
        self.per_cloud(|session| session.shown)
    }

    /// `f` of each cloud, with A's for B while there's none.
    fn per_cloud<T: Copy>(&self, f: impl Fn(&Session) -> T) -> PerCloud<T> {
        let a = f(self.a);
        PerCloud {
            a,
            b: self.b.map_or(a, f),
        }
    }

    /// Wireframe cubes for the shown clouds' selected nodes (see
    /// [`Session::bounds_lines`]).
    pub(crate) fn bounds_lines(
        &self,
        renderer: &PointRenderer,
        include_loaded: bool,
    ) -> Vec<LineVertex> {
        self.shown()
            .flat_map(|session| session.bounds_lines(renderer, include_loaded))
            .collect()
    }

    /// How many of the image's nodes have loaded (or failed), of how many,
    /// over the clouds drawn. `None` until nodes have been chosen for it.
    pub(crate) fn export_progress(&self, renderer: &PointRenderer) -> Option<(usize, usize)> {
        self.all()
            .filter_map(|session| session.export_progress(renderer))
            .reduce(|(done_a, total_a), (done_b, total_b)| (done_a + done_b, total_a + total_b))
    }

    /// Points drawn in the 3D view, over the clouds drawn.
    pub(crate) fn drawn_points(&self, renderer: &PointRenderer) -> u64 {
        self.all()
            .map(|session| session.drawn_points(renderer))
            .sum()
    }
}

impl CloudsMut<'_> {
    /// The same clouds, read-only.
    pub(crate) fn as_ref(&self) -> Clouds<'_> {
        Clouds::of(self.layers, self.a, self.b, self.visible).expect("A is open")
    }

    /// Whether `session` is drawn and shown.
    fn is_shown(&self, session: &Session) -> bool {
        (session.id == self.a && self.visible.a)
            || (Some(session.id) == self.b && session.id != self.a && self.visible.b)
    }

    /// Decodes `dimension` into the nodes of each open cloud that has it,
    /// and nothing into the others' (they're drawn grey while colouring by
    /// it), and into each cloud's nodes the dimensions `filters` test that
    /// it has (filters of the others don't apply to it).
    pub(crate) fn decode(&mut self, dimension: Option<&ScalarDimension>, filters: &[PointFilter]) {
        let wanted = filter::decoded_dimensions(filters);
        for session in open_sessions_mut(self.layers) {
            let has = dimension.filter(|dimension| session.info.dimensions.contains(dimension));
            let filterable = session.filterable();
            let filters: Vec<FilterDimension> = wanted
                .iter()
                .filter(|dimension| filterable.contains(dimension))
                .cloned()
                .collect();
            session.decode(has, &filters);
        }
    }

    /// Picks each shown cloud's nodes for the views, sharing the point
    /// budget evenly between them, and asks for the missing ones. Every
    /// other cloud, hidden or not drawn at all, picks none. Then frees GPU
    /// memory, from any cloud, if the cache is over budget: the least
    /// recently drawn nodes go first, so those of clouds not drawn go before
    /// those just out of view.
    pub(crate) fn update(
        &mut self,
        renderer: &mut PointRenderer,
        views: Views<'_>,
        settings: &LodSettings,
    ) {
        let shown = self.as_ref().shown().count();
        let share = settings.shared_by(shown);
        let shown: Vec<LayerId> = self.as_ref().shown().map(|session| session.id).collect();
        for session in open_sessions_mut(self.layers) {
            if shown.contains(&session.id) {
                session.select(renderer, views, &share);
            } else {
                session.hide();
            }
        }

        let keep: HashSet<NodeId> = open_sessions(self.layers).flat_map(Session::kept).collect();
        let cache_budget = settings.point_budget * GPU_CACHE_FACTOR;
        for id in renderer.evict_to_budget(cache_budget, &keep) {
            if let Some(session) = open_sessions(self.layers).find(|session| session.id == id.cloud)
            {
                session.loader.evicted(id.key);
            }
        }
    }

    /// The image's nodes for the clouds shown, taken from them: the image
    /// is being drawn.
    pub(crate) fn take_export_ids(&mut self) -> Vec<NodeId> {
        let mut ids = Vec::new();
        let shown: Vec<LayerId> = open_sessions(self.layers)
            .filter(|session| self.is_shown(session))
            .map(|session| session.id)
            .collect();
        for session in open_sessions_mut(self.layers) {
            let selection: Selection = session.export_selection.take().unwrap_or_default();
            if shown.contains(&session.id) {
                ids.extend(session.ids(&selection.keys));
            }
        }
        ids
    }
}
