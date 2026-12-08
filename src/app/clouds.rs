//! The open clouds together: the primary cloud (A), the one compared with
//! it (B) if any, and which of them are shown. Everything that looks at both
//! at once is here: choosing their nodes within one point budget, the
//! bounds of what's shown, and how each is drawn.

use std::collections::HashSet;

use copc_streaming::VoxelKey;
use glam::Vec3;

use crate::cloud::{CloudSlot, NodeId, PerCloud};
use crate::heights::HeightKind;
use crate::lod::{self, LodSettings, Selection};
use crate::renderer::{LineVertex, PointColor, PointRenderer};
use crate::subcloud::Footprint;

use crate::difference::DifferenceStyle;
use crate::theme::Theme;

use super::session::{Session, Views};
use super::settings::{ColorMode, ViewSettings};

/// The GPU cache may hold this many times the point budget. The headroom keeps
/// recently seen nodes around, so looking back at them doesn't refetch.
const GPU_CACHE_FACTOR: u64 = 3;

/// The open clouds, read-only. Cheap to copy.
#[derive(Clone, Copy)]
pub(crate) struct Clouds<'a> {
    pub(crate) a: &'a Session,
    /// The comparison cloud, once it's open.
    pub(crate) b: Option<&'a Session>,
    /// Which layers are shown. A hidden cloud chooses no nodes and isn't drawn.
    pub(crate) visible: PerCloud<bool>,
}

/// The open clouds, to choose their nodes each frame.
pub(crate) struct CloudsMut<'a> {
    pub(crate) a: &'a mut Session,
    pub(crate) b: Option<&'a mut Session>,
    pub(crate) visible: PerCloud<bool>,
}

impl<'a> Clouds<'a> {
    /// Every open cloud, shown or not, A first.
    pub(crate) fn all(&self) -> impl Iterator<Item = &'a Session> + use<'a> {
        std::iter::once(self.a).chain(self.b)
    }

    /// The clouds being shown, A first.
    pub(crate) fn shown(&self) -> impl Iterator<Item = &'a Session> + use<'a> {
        let visible = self.visible;
        self.all().filter(move |session| visible[session.slot])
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

    /// Each cloud's colouring for `mode`: RGB only for a cloud that has it.
    pub(crate) fn point_colors(&self, mode: ColorMode) -> PerCloud<PointColor> {
        self.per_cloud(|session| session.point_color(mode))
    }

    /// The height each cloud is drawn at.
    pub(crate) fn heights(&self) -> PerCloud<HeightKind> {
        self.per_cloud(|session| session.shown)
    }

    /// `f` of each cloud, with A's for B while it isn't open.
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
    /// over both clouds. `None` until nodes have been chosen for it.
    pub(crate) fn export_progress(&self, renderer: &PointRenderer) -> Option<(usize, usize)> {
        self.all()
            .filter_map(|session| session.export_progress(renderer))
            .reduce(|(done_a, total_a), (done_b, total_b)| (done_a + done_b, total_a + total_b))
    }

    /// Points drawn in the 3D view, over both clouds.
    pub(crate) fn drawn_points(&self, renderer: &PointRenderer) -> u64 {
        self.all()
            .map(|session| session.drawn_points(renderer))
            .sum()
    }
}

impl CloudsMut<'_> {
    /// The same clouds, read-only.
    pub(crate) fn as_ref(&self) -> Clouds<'_> {
        Clouds {
            a: self.a,
            b: self.b.as_deref(),
            visible: self.visible,
        }
    }

    /// Picks each shown cloud's nodes for the views, sharing the point
    /// budget evenly between them, and asks for the missing ones. A hidden
    /// cloud picks none. Then frees GPU memory, from either cloud, if the
    /// cache is over budget.
    pub(crate) fn update(
        &mut self,
        renderer: &mut PointRenderer,
        views: Views<'_>,
        settings: &LodSettings,
    ) {
        let visible = self.visible;
        let shown = self.as_ref().shown().count();
        let share = settings.shared_by(shown);
        for session in std::iter::once(&mut *self.a).chain(self.b.as_deref_mut()) {
            if visible[session.slot] {
                session.select(renderer, views, &share);
            } else {
                session.hide();
            }
        }

        let keep: HashSet<NodeId> = self.as_ref().all().flat_map(Session::kept).collect();
        let cache_budget = settings.point_budget * GPU_CACHE_FACTOR;
        for id in renderer.evict_to_budget(cache_budget, &keep) {
            let session = match id.cloud {
                CloudSlot::A => Some(&*self.a),
                CloudSlot::B => self.b.as_deref(),
            };
            if let Some(session) = session {
                session.loader.evicted(id.key);
            }
        }
    }

    /// The image's nodes for both clouds, taken from them: the image is
    /// being drawn.
    pub(crate) fn take_export_ids(&mut self) -> Vec<NodeId> {
        let mut ids = Vec::new();
        for session in std::iter::once(&mut *self.a).chain(self.b.as_deref_mut()) {
            let selection: Selection = session.export_selection.take().unwrap_or_default();
            ids.extend(session.ids(&selection.keys));
        }
        ids
    }
}
