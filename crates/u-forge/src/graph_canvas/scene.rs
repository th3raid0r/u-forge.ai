//! Owned canvas-local geometry. Painting needs no snapshot borrow.
use super::{
    RING_SCALE,
    arrows::{self, Arrow},
};
use glam::Vec2;
use rstar::{AABB, RTree, RTreeObject, primitives::Line};
use std::{cell::OnceCell, sync::Arc};
use u_forge_core::graph::viewpoint::Availability;
use u_forge_graph_view::viewpoint::Viewpoint;
use u_forge_graph_view::{GraphSnapshot, LodLevel, TypeMarker, Viewport};

/// Artwork and hit target share one centered box in screen space.
#[derive(Debug, Clone)]
pub(super) struct NodeCmd {
    pub(super) center: Vec2,
    pub(super) radius: f32,
    pub(super) marker: TypeMarker,
    pub(super) icon: Option<Arc<u_forge_graph_view::NodeIcon>>,
    pub(super) avatar: Option<Arc<gpui::RenderImage>>,
    /// Whether this node is the currently selected node.
    pub(super) selected: bool,
    pub(super) emphasis: Availability,
    pub(super) likely: bool,
    pub(super) hidden_connections: usize,
    pub(super) id: u_forge_core::ObjectId,
}

/// A text primitive (node label, etc.) in screen space.
#[derive(Debug, Clone)]
pub(super) struct TextCmd {
    pub(super) content: String,
    pub(super) size: f32,
}

const DIRECT_SCAN_LIMIT: usize = 64;

/// Visible geometry grouped in paint order.
#[derive(Debug, Clone, Default)]
pub(super) struct PreparedScene {
    pub(super) use_dots: bool,
    pub(super) nodes: Vec<NodeCmd>,
    pub(super) edges: Vec<Arrow>,
    pub(super) labels: Vec<TextCmd>,
    shafts: OnceCell<RTree<Line<[f32; 2]>>>,
}

/// Screen geometry shared by the spatial query, hit test, and drawing.
/// Compute from the active scope, never from the set of visible strokes.
pub(super) struct IconSizes<'a> {
    pub snapshot: &'a GraphSnapshot,
    pub viewport: &'a Viewport,
    pub lens: Option<&'a Viewpoint>,
    pub by_connections: bool,
}

impl IconSizes<'_> {
    fn base(&self) -> f32 {
        if self.viewport.lod_level() == LodLevel::Dot {
            3.
        } else {
            10. * self.viewport.zoom()
        }
    }

    pub(super) fn radius(&self, index: usize) -> f32 {
        if !self.by_connections {
            return self.base();
        }
        let degree = self.snapshot.connections[index] as f32;
        // One link keeps the original size. Isolates retain 80% and even
        // very large hubs stay below 2.8 times the base radius.
        self.base() * (0.8 + 2. * degree / (degree + 9.))
    }

    fn max_world_radius(&self) -> f32 {
        self.base() * if self.by_connections { 2.8 } else { 1. } / self.viewport.zoom()
    }

    pub(super) fn hit(&self, screen: Vec2) -> Option<usize> {
        self.snapshot.node_at_point_aabb(
            self.viewport.screen_to_world(screen),
            self.max_world_radius(),
            |i| self.radius(i) / self.viewport.zoom(),
        )
    }
}

#[cfg(test)]
pub(super) fn prepare_scene(
    snapshot: &GraphSnapshot,
    viewport: &Viewport,
    selected_idx: Option<usize>,
    font_scale: f32,
    lens: Option<&Viewpoint>,
    avatars: &crate::avatar::Images,
    by_connections: bool,
) -> PreparedScene {
    prepare_layout_scene(
        IconSizes {
            snapshot,
            viewport,
            lens,
            by_connections,
        },
        super::layout::CUSTOM,
        selected_idx,
        font_scale,
        avatars,
    )
}

/// Prepare visible geometry from a graph snapshot and viewport.
///
/// - `selected_idx`: index into `snapshot.nodes` of the currently selected node, if any.
/// - `font_scale`: multiplier applied to node label font size clamp bounds
///   (`rem_size / 16.0` keeps labels proportional to the configured UI font size).
pub(super) fn prepare_layout_scene(
    sizes: IconSizes,
    layout: super::layout::Layout,
    selected_idx: Option<usize>,
    font_scale: f32,
    avatars: &crate::avatar::Images,
) -> PreparedScene {
    let IconSizes {
        snapshot,
        viewport,
        lens,
        ..
    } = sizes;
    let (world_min, world_max) = viewport.world_rect();
    let lod = viewport.lod_level();
    let margin = Vec2::splat(sizes.max_world_radius());
    let mut visible_indices = snapshot.nodes_in_viewport(world_min - margin, world_max + margin);
    visible_indices.retain(|&i| {
        let r = Vec2::splat(sizes.radius(i) / viewport.zoom());
        let p = snapshot.nodes[i].position;
        (p + r).cmpge(world_min).all() && (p - r).cmple(world_max).all()
    });

    let avatar = |i: usize| {
        if lod == LodLevel::Full {
            avatars.get(&snapshot.nodes[i].id)
        } else {
            None
        }
    };
    let mut out = PreparedScene {
        use_dots: lod == LodLevel::Dot,
        ..Default::default()
    };
    if !out.use_dots {
        let mut visible = vec![false; snapshot.nodes.len()];
        for &idx in &visible_indices {
            visible[idx] = true;
        }
        out.edges = arrows::route(&sizes, layout, &visible, |i| avatar(i).is_some());
    }

    out.nodes.reserve(visible_indices.len());
    for &idx in &visible_indices {
        let node = &snapshot.nodes[idx];
        let screen_radius = sizes.radius(idx);
        let screen_pos = viewport.world_to_screen(node.position);
        let is_selected = selected_idx == Some(idx);
        let emphasis = lens
            .and_then(|view| view.nodes.get(&node.id))
            .map_or(Availability::Background, |n| n.cue.strongest.availability);
        let marker = snapshot.type_marker(&node.object_type);
        out.nodes.push(NodeCmd {
            icon: if out.use_dots {
                None
            } else {
                node.icon.clone()
            },
            avatar: avatar(idx).cloned(),
            center: screen_pos,
            radius: screen_radius,
            marker,
            selected: is_selected,
            emphasis,
            likely: lens.is_some_and(|view| view.likely.contains(&node.id)),
            hidden_connections: snapshot.hidden_connections[idx],
            id: node.id,
        });

        if lod == LodLevel::Full {
            out.labels.push(TextCmd {
                content: node.name.clone(),
                size: (screen_radius * 0.75).clamp(14. * font_scale, 16. * font_scale),
            });
        }
    }

    out
}

/// Canvas-local bounds including a small gutter around the shaped line.
#[derive(Clone, Copy)]
pub(super) struct LabelBox {
    pub(super) center: Vec2,
    pub(super) half: Vec2,
}

impl RTreeObject for LabelBox {
    type Envelope = AABB<[f32; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            (self.center - self.half).into(),
            (self.center + self.half).into(),
        )
    }
}

impl LabelBox {
    fn overlaps(self, other: Self) -> bool {
        (self.center - other.center)
            .abs()
            .cmplt(self.half + other.half)
            .all()
    }

    fn fits(self, canvas: Vec2, placed: &RTree<Self>) -> bool {
        self.center.cmpge(self.half).all()
            && (self.center + self.half).cmple(canvas).all()
            && placed
                .locate_in_envelope_intersecting(self.envelope())
                .next()
                .is_none()
    }

    fn crosses(self, edge: &Arrow) -> bool {
        edge.segments()
            .any(|(_, from, _, to)| self.crosses_segment(from, to))
    }

    fn crosses_segment(self, from: Vec2, to: Vec2) -> bool {
        // Separating axes: the two box axes and the segment normal.
        let delta = to - from;
        let offset = self.center - (from + to) * 0.5;
        let normal = delta.perp();
        offset.abs().cmple(self.half + delta.abs() * 0.5).all()
            && offset.dot(normal).abs() <= self.half.dot(normal.abs())
    }
}

impl Arrow {
    // Use the same short chords for clearance and locating the visible shaft.
    fn segments(&self) -> impl Iterator<Item = (f32, Vec2, f32, Vec2)> {
        let steps = if self.controls.is_some() { 12 } else { 1 };
        let mut start = (0., self.from);
        (1..=steps).map(move |i| {
            let t = i as f32 / steps as f32;
            let to = self.sample(t).0;
            let (s, from) = std::mem::replace(&mut start, (t, to));
            (s, from, t, to)
        })
    }

    fn visible_span(&self, min: Vec2, max: Vec2) -> Option<(f32, f32)> {
        let mut first = 1_f32;
        let mut last = 0_f32;
        'segment: for (start, from, end, to) in self.segments() {
            // Clip each chord to the pane, then map back to curve parameters.
            let (mut enter, mut exit) = (0_f32, 1_f32);
            for axis in 0..2 {
                let delta = to[axis] - from[axis];
                if delta == 0. {
                    if from[axis] < min[axis] || from[axis] > max[axis] {
                        continue 'segment;
                    }
                    continue;
                }
                let a = (min[axis] - from[axis]) / delta;
                let b = (max[axis] - from[axis]) / delta;
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
            }
            if enter < exit {
                first = first.min(start + enter * (end - start));
                last = last.max(start + exit * (end - start));
            }
        }
        (first < last).then_some((first, last))
    }
}

impl NodeCmd {
    fn clearance(&self) -> LabelBox {
        let r = self.radius * if self.selected { RING_SCALE } else { 1. };
        let top = if self.emphasis == Availability::Connected || self.likely {
            self.radius * RING_SCALE + 5.
        } else {
            r
        };
        LabelBox {
            center: self.center + Vec2::Y * ((r - top) * 0.5),
            half: Vec2::new(r, (r + top) * 0.5),
        }
    }
}

impl PreparedScene {
    pub(super) fn label_obstacles(&self) -> RTree<LabelBox> {
        if self.labels.is_empty() && self.nodes.iter().all(|node| node.hidden_connections == 0) {
            return RTree::new();
        }
        let mut boxes: Vec<_> = self.nodes.iter().map(NodeCmd::clearance).collect();
        for edge in &self.edges {
            let [a, b] = edge.head();
            let min = edge.to.min(a).min(b);
            let max = edge.to.max(a).max(b);
            boxes.push(LabelBox {
                center: (min + max) * 0.5,
                half: (max - min) * 0.5 + Vec2::ONE,
            });
            if edge.emphasis == Availability::Unavailable {
                boxes.push(LabelBox {
                    center: edge.sample(0.5).0,
                    half: Vec2::splat(super::TICK_RADIUS),
                });
            }
            if edge.item {
                boxes.push(LabelBox {
                    center: edge.from,
                    half: Vec2::splat(edge.marker_radius()),
                });
            }
        }
        RTree::bulk_load(boxes)
    }

    // Index once per scene, and only if a dense view needs an offset.
    // Bound exact tests even when many segment envelopes overlap.
    fn offset_is_clear(&self, rect: LabelBox) -> bool {
        if self.edges.len() <= DIRECT_SCAN_LIMIT {
            return !self.edges.iter().any(|edge| rect.crosses(edge));
        }
        let segments = self.shafts.get_or_init(|| {
            RTree::bulk_load(
                self.edges
                    .iter()
                    .flat_map(Arrow::segments)
                    .map(|(_, from, _, to)| Line::new(from.into(), to.into()))
                    .collect(),
            )
        });
        segments
            .locate_in_envelope_intersecting(rect.envelope())
            .enumerate()
            .all(|(i, line)| {
                i < DIRECT_SCAN_LIMIT && !rect.crosses_segment(line.from.into(), line.to.into())
            })
    }

    /// Start outside the arc: the directed normal points to opposite sides
    /// on reciprocal links. Slide along the actual shaft, never the chord.
    pub(super) fn place_edge_label(
        &self,
        edge: &Arrow,
        text_size: Vec2,
        canvas_size: Vec2,
        placed: &RTree<LabelBox>,
    ) -> Option<LabelBox> {
        let half = text_size * 0.5 + Vec2::new(3., 1.);
        let visible = edge.visible_span(Vec2::ZERO, canvas_size)?;
        // Clipping can move every sample under an icon even when a full-shaft
        // sample has room for an inward offset. Keep successful placements first.
        let full = (0., 1.);
        std::iter::once(visible)
            .chain((visible != full).then_some(full))
            .find_map(|span| self.place_edge_label_in_span(edge, half, canvas_size, placed, span))
    }

    fn place_edge_label_in_span(
        &self,
        edge: &Arrow,
        half: Vec2,
        canvas_size: Vec2,
        placed: &RTree<LabelBox>,
        (start, end): (f32, f32),
    ) -> Option<LabelBox> {
        let clearance = if edge.emphasis == Availability::Unavailable {
            half + Vec2::splat(super::TICK_RADIUS)
        } else {
            half
        };
        // A zoomed source icon can cover every regular sample. When the shaft
        // leaves the pane, also try its exit from the caption-sized inset.
        let near_exit = (start == 0. && end < 1.)
            .then_some(half + Vec2::ONE)
            .into_iter()
            .filter_map(|inset| edge.visible_span(inset, canvas_size - inset))
            .map(|(_, t)| t);
        let samples = [0.5, 0.65, 0.35, 0.8, 0.2]
            .into_iter()
            .map(|fraction| start + fraction * (end - start))
            .chain(near_exit)
            .filter_map(|t| {
                let (point, tangent) = edge.sample(t);
                // Chords only estimate the interval. Attach to the real curve in the pane.
                if !point.cmpge(Vec2::ZERO).all() || !point.cmple(canvas_size).all() {
                    return None;
                }
                Some((point, tangent.try_normalize()?.perp()))
            });
        let inline = || {
            samples
                .clone()
                .map(|(center, _)| LabelBox { center, half })
                .find(|rect| rect.fits(canvas_size, placed))
        };
        let offset = || {
            samples
                .clone()
                .flat_map(|(point, normal)| {
                    let shift = normal * (normal.abs().dot(clearance) + 2.);
                    [point + shift, point - shift]
                })
                .map(|center| LabelBox { center, half })
                .find(|rect| rect.fits(canvas_size, placed) && self.offset_is_clear(*rect))
        };
        // Dense views prefer inline text, but the tick can occupy the whole usable shaft.
        if self.edges.len() > DIRECT_SCAN_LIMIT {
            inline().or_else(|| {
                if edge.emphasis == Availability::Unavailable {
                    offset()
                } else {
                    None
                }
            })
        } else {
            offset().or_else(inline)
        }
    }

    /// Keep the count next to its own icon, above the Viewpoint cap when
    /// possible. Prefer crossing a shaft to covering a head or item marker.
    pub(super) fn place_badge(
        &self,
        node: &NodeCmd,
        size: Vec2,
        canvas: Vec2,
        placed: &RTree<LabelBox>,
        overlays: &[Option<LabelBox>],
    ) -> LabelBox {
        let icon = node.clearance();
        let half = size * 0.5;
        let gap = icon.half + half + Vec2::splat(2.);
        // If there's no room below, align a tall side badge with the icon's
        // top so the name can sit above both. Otherwise prefer centering it,
        // keeping top alignment as a fallback just below a panel.
        let shift = (half.y - icon.half.y).max(0.);
        let (first, second) = if icon.center.y + gap.y + half.y > canvas.y {
            (shift, 0.)
        } else {
            (0., shift)
        };
        let sides = [
            -Vec2::Y * gap.y,
            Vec2::new(gap.x, first),
            Vec2::new(-gap.x, first),
            Vec2::new(gap.x, second),
            Vec2::new(-gap.x, second),
            Vec2::Y * gap.y,
        ];
        let corners = [
            Vec2::new(gap.x, -gap.y),
            -gap,
            gap,
            Vec2::new(-gap.x, gap.y),
        ];
        let candidate = |offset: Vec2| LabelBox {
            center: (icon.center + offset).min(canvas - half).max(half),
            half,
        };
        let blocked = |rect: LabelBox| overlays.iter().flatten().any(|panel| rect.overlaps(*panel));
        // Try diagonals only when neighboring marks block every side.
        for offsets in [sides.as_slice(), corners.as_slice()] {
            let mut crossing = None;
            for rect in offsets.iter().copied().map(candidate) {
                if !blocked(rect) && rect.fits(canvas, placed) {
                    if self.offset_is_clear(rect) {
                        return rect;
                    }
                    crossing.get_or_insert(rect);
                }
            }
            if let Some(rect) = crossing {
                return rect;
            }
        }
        // A saturated view may require overlapping another graph mark.
        // Stay in the pane and protect the owning icon and controls first.
        sides
            .into_iter()
            .chain(corners)
            .map(candidate)
            .min_by_key(|rect| (rect.overlaps(icon), blocked(*rect)))
            .unwrap()
    }

    /// Prefer a caption below the icon. Slide it along that row to clear
    /// links and pane edges before looking above or beside the node.
    pub(super) fn place_label(
        &self,
        index: usize,
        text_size: Vec2,
        canvas_size: Vec2,
        placed: &RTree<LabelBox>,
    ) -> Option<LabelBox> {
        let node = self.nodes[index].clearance();
        let half = text_size * 0.5 + Vec2::new(3., 2.);
        let gap = node.half + half + Vec2::splat(2.);
        if (half * 2.).cmpgt(canvas_size).any() {
            return None;
        }
        let shift = (half.x - node.half.x).max(0.);
        let mut candidates = [
            Vec2::Y * gap.y,
            Vec2::new(shift, gap.y),
            Vec2::new(-shift, gap.y),
            Vec2::new(half.x, gap.y),
            Vec2::new(-half.x, gap.y),
            // Leave room for a fan of arrowheads immediately below the icon.
            Vec2::Y * (gap.y + half.y * 2.),
            -Vec2::Y * gap.y,
            Vec2::X * gap.x,
            -Vec2::X * gap.x,
            Vec2::new(shift, -gap.y),
            Vec2::new(-shift, -gap.y),
        ]
        .into_iter()
        .map(|offset| {
            let mut center = node.center + offset;
            if offset.y != 0. && (0.0..=canvas_size.x).contains(&node.center.x) {
                center.x = center.x.clamp(half.x, canvas_size.x - half.x);
            }
            LabelBox { center, half }
        })
        .filter(|b| b.fits(canvas_size, placed));
        // In dense views avoid scanning every edge for every candidate.
        // The caption backing still protects text from crossing links.
        if self.nodes.len() > 32 {
            candidates.next()
        } else {
            candidates.min_by_key(|b| {
                let below = b.center.y > node.center.y;
                let crosses = self.edges.iter().any(|edge| b.crosses(edge));
                (crosses, !below)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use u_forge_core::{EdgeType, KnowledgeGraph, ObjectBuilder};
    use u_forge_graph_view::build_snapshot;

    fn single_link(from: Vec2, to: Vec2, zoom: f32) -> anyhow::Result<PreparedScene> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let mara = ObjectBuilder::character("Mara".into()).add_to_graph(&graph)?;
        let ivo = ObjectBuilder::character("Ivo".into()).add_to_graph(&graph)?;
        graph.connect_objects_str(mara, ivo, "trusts")?;
        graph.save_layout(&[(mara, from.x, from.y), (ivo, to.x, to.y)])?;
        let snap = build_snapshot(&graph)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), zoom)?;
        Ok(prepare_scene(
            &snap,
            &viewport,
            None,
            1.,
            None,
            &Default::default(),
            true,
        ))
    }

    #[test]
    fn caption_uses_the_visible_end_of_a_zoomed_shaft() -> anyhow::Result<()> {
        let canvas = Vec2::splat(800.);
        for (distance, zoom) in [(300., 10.), (600., 5.)] {
            let scene = single_link(-Vec2::X * distance, Vec2::ZERO, zoom)?;
            let edge = &scene.edges[0];
            let rect = scene
                .place_edge_label(edge, Vec2::new(40., 14.), canvas, &scene.label_obstacles())
                .expect("clear shaft between pane edge and arrowhead");
            assert!(rect.center.x >= rect.half.x && rect.center.x < edge.to.x);
            assert!((rect.center.y - edge.to.y).abs() <= rect.half.y + 2.);
        }
        Ok(())
    }

    #[test]
    fn zoomed_caption_fits_between_source_and_right_edge() -> anyhow::Result<()> {
        let scene = single_link(Vec2::new(6.5, 0.), Vec2::new(80., 0.), 20.)?;
        let edge = &scene.edges[0];
        let canvas = Vec2::splat(800.);
        let rect = scene
            .place_edge_label(edge, Vec2::new(40., 14.), canvas, &scene.label_obstacles())
            .expect("70 pixels of clear shaft to the right of the source");
        assert!(rect.center.x - rect.half.x > 730. && rect.center.x + rect.half.x <= canvas.x);
        assert!((rect.center.y - edge.from.y).abs() <= rect.half.y + 2.);
        Ok(())
    }

    #[test]
    fn zoomed_caption_fits_between_source_and_top_edge() -> anyhow::Result<()> {
        let scene = single_link(Vec2::new(0., -27.), Vec2::new(0., -99.), 10.)?;
        let edge = &scene.edges[0];
        let canvas = Vec2::splat(800.);
        let rect = scene
            .place_edge_label(edge, Vec2::new(40., 14.), canvas, &scene.label_obstacles())
            .expect("30 pixels of clear shaft above the source");
        assert!(rect.center.y >= rect.half.y && rect.center.y + rect.half.y < 30.);
        assert!((rect.center.x - edge.from.x).abs() <= rect.half.x + 2.);
        Ok(())
    }

    #[test]
    fn caption_fits_inward_from_a_shaft_along_the_bottom_edge() -> anyhow::Result<()> {
        let scene = single_link(Vec2::new(-6.5, 19.75), Vec2::new(-80., 19.75), 20.)?;
        let edge = &scene.edges[0];
        let canvas = Vec2::splat(800.);
        let placed = scene.label_obstacles();
        let rect = scene
            .place_edge_label(edge, Vec2::new(40., 14.), canvas, &placed)
            .expect("room above the shaft between the left edge and the source");
        let point = edge.sample(0.2).0;
        assert!(point.cmpge(Vec2::ZERO).all() && point.cmple(canvas).all());
        assert_eq!(rect.center, point - Vec2::Y * (rect.half.y + 2.));
        assert!(rect.fits(canvas, &placed));
        Ok(())
    }

    #[test]
    fn partial_icon_cannot_pull_an_offscreen_shaft_caption_into_view() -> anyhow::Result<()> {
        let scene = single_link(Vec2::new(401.5, -240.), Vec2::new(401.5, 500.), 1.)?;
        let edge = &scene.edges[0];
        let canvas = Vec2::splat(800.);
        assert!(edge.from.x > canvas.x && edge.to.x > canvas.x);
        assert!(
            scene
                .place_edge_label(edge, Vec2::new(40., 14.), canvas, &scene.label_obstacles())
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn captions_follow_moved_and_filtered_lanes() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let mara = ObjectBuilder::custom("actor".into(), "Mara".into()).add_to_graph(&graph)?;
        let guild =
            ObjectBuilder::custom("faction".into(), "Ferrymen".into()).add_to_graph(&graph)?;
        graph.connect_objects_str(mara, guild, "leads")?;
        graph.connect_objects_str(mara, guild, "owes")?;
        graph.connect_objects_str(guild, mara, "protects")?;
        graph.save_layout(&[(mara, 0., 0.), (guild, 300., 0.)])?;
        let mut snap = build_snapshot(&graph)?;
        for (target, zoom, center) in [
            (Vec2::new(300., 0.), 1., Vec2::new(150., 0.)),
            (Vec2::new(300., 0.), 10., Vec2::new(300., 0.)),
            (Vec2::new(-160., 80.), 2., Vec2::new(-80., 40.)),
        ] {
            snap.move_node(snap.id_to_idx[&guild], target);
            let viewport = Viewport::new(center, Vec2::splat(800.), zoom)?;
            let scene = prepare_scene(&snap, &viewport, None, 1., None, &Default::default(), true);
            let mut placed = scene.label_obstacles();
            let source = viewport.world_to_screen(Vec2::ZERO);
            let normal = target.normalize().perp();
            let mut offsets = std::collections::HashMap::new();
            for edge in &scene.edges {
                let size = Vec2::new(edge.edge_type.len() as f32 * 7., 14.);
                let rect = scene
                    .place_edge_label(edge, size, viewport.size(), &placed)
                    .unwrap();
                placed.insert(rect);
                offsets.insert(edge.edge_type.as_str(), (rect.center - source).dot(normal));
            }
            assert!(offsets["protects"] < 0.);
            assert!(offsets["leads"] > 0. && offsets["leads"] < offsets["owes"]);
        }
        let filtered = snap.filtered(|_| true, &["owes".into()].into());
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), 1.)?;
        let scene = prepare_scene(
            &filtered,
            &viewport,
            None,
            1.,
            None,
            &Default::default(),
            true,
        );
        assert_eq!(scene.edges.len(), 2);
        assert!(scene.edges.iter().all(|edge| edge.edge_type != "owes"));
        Ok(())
    }

    #[test]
    fn displayed_bounds_follow_degree_not_culling_or_zoom() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, c, isolated] = super::super::viewpoint_fixture::connections(&graph)?;
        // Make B a larger hub than A without changing A's five relationships.
        for index in 0..5 {
            let peer = ObjectBuilder::custom("actor".into(), format!("Peer {index}"))
                .add_to_graph(&graph)?;
            graph.save_layout(&[(peer, 500., 100. * index as f32)])?;
            let edge = u_forge_core::Edge::new(peer, b, EdgeType::new("stance_toward"))
                .with_metadata("stance".into(), "trust".into());
            graph.apply_mutation(u_forge_core::GraphMutation::UpsertEdge(edge))?;
        }
        let snap = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, b)?;
        for zoom in [0.2, 0.5, 1., 2.] {
            let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(104.), zoom)?;
            for lens in [None, Some(&view)] {
                let sizes = IconSizes {
                    snapshot: &snap,
                    viewport: &viewport,
                    lens,
                    by_connections: true,
                };
                let [five, hub, one, zero] =
                    [a, b, c, isolated].map(|id| sizes.radius(snap.id_to_idx[&id]));
                assert!(hub > five && five > one && one > zero && zero > 0.);
                let center = viewport.size() * 0.5;
                let scene =
                    prepare_scene(&snap, &viewport, None, 1., lens, &Default::default(), true);
                assert_eq!(
                    scene
                        .nodes
                        .iter()
                        .find(|n| n.center == center)
                        .unwrap()
                        .radius,
                    five
                );
                let corner = center + Vec2::splat(five * 0.95);
                assert_eq!(sizes.hit(corner), Some(snap.id_to_idx[&a]));
                assert_eq!(sizes.hit(center + Vec2::X * (five + 0.1)), None);
                let uniform = IconSizes {
                    by_connections: false,
                    ..sizes
                };
                assert_eq!(uniform.hit(corner), None);
                assert!(snap.id_to_idx.values().all(|&i| uniform.radius(i) == one));
            }
        }
        Ok(())
    }

    #[test]
    fn unrelated_edges_do_not_hide_the_caption_beside_an_unavailable_tick() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let link = super::super::viewpoint_fixture::anchored_only(&graph)?;
        let snap = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, link.to)?;
        let canvas = Vec2::splat(800.);
        let viewport = Viewport::new(Vec2::ZERO, canvas, 1.)?;
        let mut scene = prepare_scene(
            &snap,
            &viewport,
            None,
            1.,
            Some(&view),
            &Default::default(),
            true,
        );
        let edge = scene.edges[0].clone();
        assert_eq!(edge.emphasis, Availability::Unavailable);
        // Fill a separate strip of the pane without changing the marked arrow.
        scene.edges.extend((0..64).map(|i| {
            let from = Vec2::new(10. + i as f32 * 12., 20.);
            Arrow {
                from,
                to: from + Vec2::Y * 120.,
                ..edge.clone()
            }
        }));
        let placed = scene.label_obstacles();
        let rect = scene
            .place_edge_label(&edge, Vec2::new(50., 14.), canvas, &placed)
            .expect("room above and below the unavailable link");
        let tick = edge.sample(0.5).0;
        assert!((rect.center.x - tick.x).abs() < rect.half.x);
        let gap = (rect.center.y - tick.y).abs() - rect.half.y;
        assert!((super::super::TICK_RADIUS..=super::super::TICK_RADIUS + 2.).contains(&gap));
        Ok(())
    }

    #[test]
    fn anchors_without_narrative_rules_are_displayed_not_springs() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let edge = super::super::viewpoint_fixture::anchored_only(&graph)?;
        let key = u_forge_core::EdgeKey::from(&edge);
        assert!(graph.canvas_rows()?.edges.is_empty());
        assert_eq!(
            graph.begin_patch(edge.from)?.original().unwrap().edges()[&key],
            edge
        );
        let view = Viewpoint::read(&graph, edge.to)?;
        assert_eq!(view.links.len(), 1);
        let snap = build_snapshot(&graph)?;
        assert!(snap.edges.is_empty());
        assert_eq!(snap.connections, [1, 1]);
        assert_eq!(snap.item_links, [key]);
        assert_eq!(snap.edge_types, ["supports"]);
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(500.), 1.)?;
        for lens in [None, Some(&view)] {
            let scene = prepare_scene(&snap, &viewport, None, 1., lens, &Default::default(), true);
            assert_eq!(scene.edges.len(), 1);
            assert!(scene.edges[0].item && scene.edges[0].controls.is_none());
        }
        Ok(())
    }

    #[test]
    fn count_incident_keys_like_details_and_viewpoint() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let ids @ [a, b, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let snap = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, b)?;
        assert_eq!(snap.edges.len(), 3, "only ordinary layout springs");
        assert_eq!(snap.item_links.len(), 2);
        assert_eq!(snap.legend_types, ["actor"]);
        assert_eq!(snap.edge_types, ["shared_with", "stance_toward"]);
        for (id, count) in ids.into_iter().zip([5, 3, 1, 0]) {
            let draft = graph.begin_patch(id)?;
            let details = draft.original().unwrap().edges();
            assert_eq!(snap.connections[snap.id_to_idx[&id]], count);
            assert_eq!(details.len(), count);
            // The unrestricted incident page backing graph.related.
            let page = graph.incident_edges(id, 0)?.unwrap();
            assert_eq!(page.next_offset, None);
            assert_eq!(page.items.len(), count);
            assert_eq!(view.nodes[&id].incident.len(), count);
            assert!(
                view.nodes[&id]
                    .incident
                    .iter()
                    .all(|k| details.contains_key(k))
            );
        }
        assert!(snap.item_links.iter().all(|k| k.from == a && k.to == b));
        Ok(())
    }

    #[test]
    fn badge_fits_diagonally_between_isolates_at_the_top_edge() -> anyhow::Result<()> {
        let mut scene = single_link(Vec2::ZERO, Vec2::new(1000., 0.), 1.)?;
        scene.edges.clear();
        let mut isolate = scene.nodes[0].clone();
        isolate.radius = 8.;
        let canvas = Vec2::splat(800.);
        for (x, dx, dy) in [(400., 30., 26.), (600., 22., 22.)] {
            let owner = Vec2::new(x, 9.);
            scene.nodes = [Vec2::ZERO, -Vec2::X * dx, Vec2::X * dx, Vec2::Y * dy]
                .map(|offset| NodeCmd {
                    center: owner + offset,
                    hidden_connections: usize::from(offset == Vec2::ZERO),
                    ..isolate.clone()
                })
                .into();
            let placed = scene.label_obstacles();
            let size = Vec2::new(35., 23.);
            let badge = scene.place_badge(&scene.nodes[0], size, canvas, &placed, &[]);
            assert!(
                badge.fits(canvas, &placed),
                "{owner}: badge at {}",
                badge.center
            );
            let gap = (badge.center - owner).abs() - badge.half;
            assert!(gap.max_element() <= isolate.radius + 2., "{owner}: {gap}");
        }
        Ok(())
    }

    #[test]
    fn side_badge_leaves_room_for_the_name_beside_the_actor_legend() -> anyhow::Result<()> {
        let mut scene = single_link(Vec2::ZERO, Vec2::new(1000., 0.), 1.)?;
        scene.edges.clear();
        let canvas = Vec2::splat(800.);
        let legend = LabelBox {
            center: canvas - Vec2::new(88., 26.),
            half: Vec2::new(80., 18.),
        };
        // Mara at the height of the single actor row, then nearer the bottom edge.
        let name_size = Vec2::new(33., 17.);
        let badge_size = Vec2::new(53., 34.) / 1.5; // Wayland capture at 150%
        for inset in [Vec2::new(179., 26.), Vec2::new(178., 19.)] {
            scene.nodes[0].center = canvas - inset;
            scene.nodes[0].radius = 8.;
            scene.nodes[0].hidden_connections = 0;
            let mut placed = scene.label_obstacles();
            placed.insert(legend);
            scene
                .place_label(0, name_size, canvas, &placed)
                .expect("Mara fits without a badge");

            scene.nodes[0].hidden_connections = 3;
            let badge = scene.place_badge(
                &scene.nodes[0],
                badge_size,
                canvas,
                &placed,
                &[Some(legend)],
            );
            assert!(badge.fits(canvas, &placed));
            placed.insert(badge);
            let name = scene
                .place_label(0, name_size, canvas, &placed)
                .expect("Mara must still fit beside the legend with the count of 3");
            assert!(name.fits(canvas, &placed));
        }
        Ok(())
    }

    #[test]
    fn badge_keeps_clear_of_caps_and_leaves_the_name_room_at_pane_edges() -> anyhow::Result<()> {
        let mut scene = single_link(Vec2::ZERO, Vec2::new(1000., 0.), 1.)?;
        scene.edges.clear();
        let size = Vec2::splat(300.);
        let mut node = scene.nodes[0].clone();
        node.likely = true;
        node.selected = true;
        node.hidden_connections = 12;
        for center in [Vec2::new(299., 140.), Vec2::splat(5.)] {
            node.center = center;
            scene.nodes[0] = node.clone();
            let mut placed = scene.label_obstacles();
            let badge = scene.place_badge(&node, Vec2::new(44., 24.), size, &placed, &[]);
            assert!(badge.fits(size, &placed));
            placed.insert(badge);
            let name = scene
                .place_label(0, Vec2::new(72., 18.), size, &placed)
                .unwrap();
            assert!(!name.overlaps(badge));
            if center.x > 290. {
                assert!(badge.center.y < node.center.y && name.center.y > node.center.y);
            }
        }
        Ok(())
    }

    #[test]
    fn hidden_item_links_count_each_selector_but_not_self_loops_or_disabled_types()
    -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [mara, ivo, stranger, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let full = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, stranger)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), 1.)?;
        for (hide, disabled, expected) in [
            (ivo, None, 3), // two disclosures plus the incoming stance
            (ivo, Some("shared_with"), 1),
            (ivo, Some("stance_toward"), 2),
            (mara, None, 3),
        ] {
            let snap = full.filtered(
                |n| n.id != hide,
                &disabled.into_iter().map(str::to_owned).collect(),
            );
            for lens in [None, Some(&view)] {
                let scene =
                    prepare_scene(&snap, &viewport, None, 1., lens, &Default::default(), true);
                let other = if hide == ivo { mara } else { ivo };
                let node = scene.nodes.iter().find(|n| n.id == other).unwrap();
                assert_eq!(node.hidden_connections, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn filtered_viewpoint_keeps_only_enabled_directed_items_and_their_degrees() -> anyhow::Result<()>
    {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let full = build_snapshot(&graph)?;
        let lens = Viewpoint::read(&graph, b)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), 1.)?;
        for (hidden, count, item) in [("stance_toward", 2, true), ("shared_with", 3, false)] {
            let snap = full.filtered(|_| true, &[hidden.to_owned()].into());
            assert_eq!(snap.connections[snap.id_to_idx[&a]], count);
            assert_eq!(
                snap.connections[snap.id_to_idx[&b]],
                if item { 2 } else { 1 }
            );
            for view in [None, Some(&lens)] {
                let scene =
                    prepare_scene(&snap, &viewport, None, 1., view, &Default::default(), true);
                assert_eq!(scene.nodes.len(), 4);
                assert!(scene.nodes.iter().all(|n| n.hidden_connections == 0));
                assert_eq!(scene.edges.len(), count);
                assert!(scene.edges.iter().all(|arrow| arrow.item == item));
                let right = viewport.world_to_screen(Vec2::new(180., 0.));
                if item {
                    assert!(
                        scene
                            .edges
                            .iter()
                            .all(|arrow| arrow.to.distance(right) < 30.)
                    );
                } else {
                    assert!(scene.edges.iter().any(|arrow| arrow.from == right));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn diagonal_arrow_clears_opaque_portraits_in_both_directions() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let link = super::super::viewpoint_fixture::anchored_only(&graph)?;
        let mut snap = build_snapshot(&graph)?;
        let avatar = Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::from_pixel(8, 8, image::Rgba([15, 88, 143, 255])),
        )]));
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), 8.)?;
        let source = viewport.world_to_screen(Vec2::ZERO);
        // Keep 16 px between the icon boxes along one coordinate while
        // sweeping from shallow to steep in each direction.
        let offsets = (-22..=22).flat_map(|i| {
            let p = Vec2::new(22., i as f32);
            [p, -p, Vec2::new(p.y, p.x), -Vec2::new(p.y, p.x)]
        });
        for offset in offsets {
            snap.move_node(snap.id_to_idx[&link.to], offset);
            let target = viewport.world_to_screen(offset);
            let axis = offset.normalize();
            for both in [false, true] {
                let mut avatars = crate::avatar::Images::from([(link.to, avatar.clone())]);
                if both {
                    avatars.insert(link.from, avatar.clone());
                }
                let scene = prepare_scene(&snap, &viewport, None, 1., None, &avatars, false);
                let [arrow] = scene.edges.as_slice() else {
                    panic!("expected one link")
                };
                assert!(arrow.item && arrow.controls.is_none());
                // At 8× the corner is a 32 px arc centered 48 px from
                // the portrait center on both axes. The badge sits at (44,44).
                let clearance = |p: Vec2, center: Vec2| {
                    let v = p - center;
                    let corner = (v.abs() - Vec2::splat(48.)).max(Vec2::ZERO).length() - 32.;
                    corner.min(v.distance(Vec2::splat(44.)) - 48.)
                };
                // Near the axes the full 16 px gap is usable; further
                // around the badge can leave as little as 4.4 px.
                let min_width = if offset.abs().min_element() <= 2. {
                    4.
                } else {
                    1.
                };
                let [a, b] = arrow.head();
                assert!(
                    arrow.marker_radius() * 2. >= min_width,
                    "{offset:?}: {arrow:?}"
                );
                assert!(a.distance(b) >= min_width, "{offset:?}: {arrow:?}");
                for p in [arrow.to, a, b] {
                    assert!(clearance(p, target) > 0., "head under portrait: {arrow:?}");
                    assert!((p - arrow.from).dot(axis) > arrow.marker_radius());
                }
                if both {
                    assert!(
                        clearance(arrow.from, source) >= arrow.marker_radius() - 0.001,
                        "{offset:?}: {arrow:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn avatar_and_package_icons_share_geometry_and_leave_room_for_labels() -> anyhow::Result<()> {
        use u_forge_core::{ObjectMetadata, queue::CancellationToken};
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let schema = super::super::viewpoint_fixture::starter_schema()?;
        graph.activate_schemas(
            &graph.preview_imported_schemas(schema)?,
            &CancellationToken::new(),
        )?;
        let mut positions = Vec::new();
        for (i, kind) in [
            "actor", "actor", "asset", "event", "faction", "homebrew", "place", "rule", "temporal",
        ]
        .into_iter()
        .enumerate()
        {
            let mut node = ObjectMetadata::new(kind.into(), format!("Test {i}"));
            match kind {
                "rule" => node.properties = serde_json::json!({"kind":"test"}),
                "homebrew" => {
                    node.properties = serde_json::json!({"operation":"introduce","effect":"test"})
                }
                _ => {}
            }
            positions.push((graph.add_object(node)?, i as f32 * 30., 0.));
        }
        graph.save_layout(&positions)?;
        let snap = build_snapshot(&graph)?;
        assert_eq!(snap.legend_icons.len(), 8);
        for node in &snap.nodes {
            assert!(Arc::ptr_eq(
                node.icon.as_ref().unwrap(),
                &snap.legend_icons[&node.object_type]
            ));
        }
        let avatar = Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::new(8, 8),
        )]));
        let avatars = crate::avatar::Images::from([(positions[0].0, avatar.clone())]);
        let at = |zoom| {
            let viewport = Viewport::new(Vec2::new(120., 0.), Vec2::splat(800.), zoom).unwrap();
            prepare_scene(&snap, &viewport, None, 1., None, &avatars, true)
        };
        assert!(at(0.2).nodes.iter().all(|n| n.icon.is_none()));
        let normal = at(1.);
        assert_eq!(normal.nodes.len(), 9);
        assert_eq!(normal.labels.len(), 9);
        for (index, (id, x, _)) in positions.iter().take(2).enumerate() {
            let viewport = Viewport::new(Vec2::new(120., 0.), Vec2::splat(800.), 1.)?;
            let center = viewport.world_to_screen(Vec2::new(*x, 0.));
            let node = normal.nodes.iter().find(|n| n.center == center).unwrap();
            assert!(Arc::ptr_eq(
                node.icon.as_ref().unwrap(),
                &snap.legend_icons["actor"]
            ));
            if index == 0 {
                assert!(Arc::ptr_eq(node.avatar.as_ref().unwrap(), &avatar));
            } else {
                assert!(node.avatar.is_none());
            }
            assert_eq!(snap.nodes[snap.id_to_idx[id]].object_type, "actor");
        }
        for (node, label) in normal.nodes.iter().zip(&normal.labels) {
            let source = snap.nodes.iter().find(|n| n.name == label.content).unwrap();
            assert_eq!(node.marker, snap.type_marker(&source.object_type));
            assert!(node.icon.is_some());
        }
        let close = at(2.);
        assert_eq!(close.labels.len(), 9);
        let mut placed = close.label_obstacles();
        for (i, node) in close.nodes.iter().enumerate() {
            assert!(node.icon.is_some());
            let label = close
                .place_label(i, Vec2::new(44., 18.), Vec2::splat(800.), &placed)
                .unwrap();
            assert!(node.center.y + node.radius <= label.center.y - label.half.y);
            placed.insert(label);
        }
        Ok(())
    }

    #[test]
    fn dense_views_keep_names_outside_the_artwork() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let mut positions = Vec::new();
        for i in 0..36 {
            let id = ObjectBuilder::character(format!("Player {i}")).add_to_graph(&graph)?;
            positions.push((id, (i % 6) as f32 * 120., (i / 6) as f32 * 120.));
        }
        graph.save_layout(&positions)?;
        let snap = build_snapshot(&graph)?;
        for zoom in [1., 2.] {
            let size = Vec2::splat(1440.);
            let viewport = Viewport::new(Vec2::splat(300.), size, zoom)?;
            let scene = prepare_scene(&snap, &viewport, None, 1., None, &Default::default(), true);
            assert_eq!(scene.labels.len(), positions.len());
            let mut placed = scene.label_obstacles();
            for (i, label) in scene.labels.iter().enumerate() {
                assert!(label.content.starts_with("Player "));
                let rect = scene
                    .place_label(i, Vec2::new(80., 20.), size, &placed)
                    .unwrap();
                assert!(
                    rect.center.y - rect.half.y > scene.nodes[i].center.y + scene.nodes[i].radius
                );
                placed.insert(rect);
            }
        }
        Ok(())
    }

    #[test]
    fn first_cast_has_room_for_full_names_at_default_and_closer_zoom() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        // Approximate logical positions from the nine-record strike world.
        let cast = [
            ("place", "Asteroid Station", 22., -190.),
            ("place", "Union Office", -11., -7.),
            ("actor", "Ivo Kestrel", -58., -91.),
            ("actor", "Union Leader", 92., -64.),
            ("actor", "Station Engineer", -158., 21.),
            ("actor", "Security Chief", 157., 33.),
            ("faction", "Miners' Union", -12., 89.),
            ("faction", "Station Management", 77., 86.),
            ("faction", "Station Security", -110., 159.),
        ];
        let mut positions = Vec::new();
        for (kind, name, x, y) in cast {
            let id = ObjectBuilder::custom(kind.into(), name.into()).add_to_graph(&graph)?;
            positions.push((id, x, y));
        }
        graph.save_layout(&positions)?;
        for (a, b) in [
            (0, 1),
            (1, 2),
            (1, 3),
            (1, 4),
            (1, 5),
            (1, 6),
            (1, 7),
            (1, 8),
            (2, 7),
            (3, 6),
            (4, 6),
            (5, 6),
        ] {
            graph.connect_objects(positions[a].0, positions[b].0, EdgeType::new("knows"))?;
        }
        let snap = build_snapshot(&graph)?;
        let size = Vec2::new(750., 710.);
        for zoom in [1., 1.5] {
            let viewport = Viewport::new(Vec2::ZERO, size, zoom)?;
            let scene = prepare_scene(&snap, &viewport, None, 1., None, &Default::default(), true);
            assert_eq!(scene.edges.len(), 12);
            assert_eq!(scene.labels.len(), cast.len());
            let mut placed = scene.label_obstacles();
            for (i, label) in scene.labels.iter().enumerate() {
                let (_, _, x, y) = cast
                    .iter()
                    .find(|(_, name, ..)| *name == label.content)
                    .unwrap();
                assert_eq!(
                    scene.nodes[i].center,
                    viewport.world_to_screen(Vec2::new(*x, *y))
                );
                let extent = Vec2::new(label.content.len() as f32 * 8., label.size * 1.2);
                let rect = scene
                    .place_label(i, extent, size, &placed)
                    .expect(&label.content);
                if label.content == "Asteroid Station" {
                    // Shift along the row below the station to keep its link visible.
                    assert!(
                        rect.center.y - rect.half.y
                            > scene.nodes[i].center.y + scene.nodes[i].radius
                    );
                    assert!(!scene.edges.iter().any(|edge| rect.crosses(edge)));
                }
                assert!(!placed.iter().any(|other| rect.overlaps(*other)));
                assert!(
                    !scene
                        .nodes
                        .iter()
                        .any(|node| rect.overlaps(node.clearance()))
                );
                placed.insert(rect);
            }
        }
        Ok(())
    }

    #[test]
    fn wide_caption_shifts_inside_the_pane_below_its_icon() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let id =
            ObjectBuilder::character("Along the Western Mountains".into()).add_to_graph(&graph)?;
        graph.save_layout(&[(id, -50., 0.)])?;
        let snap = build_snapshot(&graph)?;
        let size = Vec2::splat(300.);
        let viewport = Viewport::new(Vec2::ZERO, size, 1.)?;
        let scene = prepare_scene(&snap, &viewport, None, 1., None, &Default::default(), true);
        let rect = scene
            .place_label(0, Vec2::new(240., 18.), size, &scene.label_obstacles())
            .unwrap();
        assert!(rect.center.x >= rect.half.x && rect.center.x + rect.half.x <= size.x);
        assert!(rect.center.y - rect.half.y > scene.nodes[0].center.y + scene.nodes[0].radius);
        Ok(())
    }

    #[test]
    fn scene_keeps_partial_nodes_and_edges_with_one_visible_endpoint() {
        let temp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let [near, far, other] = ["Éowyn", "East", "West"].map(|name| {
            ObjectBuilder::character(name.into())
                .add_to_graph(&graph)
                .unwrap()
        });
        graph
            .save_layout(&[(near, 55.0, 0.0), (far, 80.0, 0.0), (other, -80.0, 0.0)])
            .unwrap();
        for source in [near, other] {
            graph
                .connect_objects(source, far, EdgeType::new("knows"))
                .unwrap();
        }
        let snapshot = build_snapshot(&graph).unwrap();
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(200.0), 2.0).unwrap();
        let scene = prepare_scene(
            &snapshot,
            &viewport,
            None,
            1.0,
            None,
            &Default::default(),
            true,
        );
        // The circle crosses the right clip boundary. Both endpoints of
        // the second edge are outside, even though it crosses the viewport.
        assert_eq!(scene.nodes.len(), 1);
        let node = &scene.nodes[0];
        assert_eq!(node.center, Vec2::new(210.0, 100.0));
        assert_eq!(node.radius, 20.0);
        assert!(node.icon.is_none());
        assert_eq!(node.marker, snapshot.type_marker("character"));
        assert_eq!(scene.edges.len(), 1);
        assert_eq!(scene.edges[0].from, node.center);
        assert_eq!(scene.edges[0].to.y, 100.);
        assert!(scene.edges[0].to.x < 260. - 20.);
        assert_eq!(scene.labels.len(), 1);
        let label = scene
            .place_label(
                0,
                Vec2::new(50., 18.),
                viewport.size(),
                &scene.label_obstacles(),
            )
            .unwrap();
        assert!(label.center.x + label.half.x <= node.center.x - node.radius);
        assert_eq!(scene.labels[0].content, "Éowyn");
        assert_eq!(scene.labels[0].size, 15.0);

        let hit = IconSizes {
            snapshot: &snapshot,
            viewport: &viewport,
            lens: None,
            by_connections: true,
        }
        .hit(Vec2::new(195., 100.));
        assert_eq!(hit, Some(snapshot.id_to_idx[&near]));
        let selected = prepare_scene(
            &snapshot,
            &viewport,
            hit,
            1.0,
            None,
            &Default::default(),
            true,
        );
        assert!(selected.nodes[0].selected);
        assert_eq!(selected.nodes[0].marker, node.marker);

        let zoomed_out = |zoom| {
            let vp = Viewport::new(Vec2::ZERO, Vec2::splat(200.0), zoom).unwrap();
            prepare_scene(&snapshot, &vp, None, 1.0, None, &Default::default(), true)
        };
        let normal = zoomed_out(1.0);
        assert_eq!(normal.edges.len(), 2);
        assert_eq!(normal.labels.len(), 3);
        let dots = zoomed_out(0.2);
        assert!(dots.use_dots);
        assert_eq!(dots.nodes.len(), 3);
        assert_eq!(
            dots.nodes.iter().filter(|node| node.radius == 3.).count(),
            2
        );
        assert!(dots.nodes.iter().any(|node| node.radius > 3.));
        assert!(dots.edges.is_empty() && dots.labels.is_empty());
    }
}
