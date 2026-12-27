//! Owned canvas-local geometry. Painting needs no snapshot borrow.
use glam::Vec2;
use rstar::{AABB, RTree, RTreeObject};
use std::sync::Arc;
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
}

/// An edge primitive (straight line) in screen space.
#[derive(Debug, Clone)]
pub(super) struct LineCmd {
    pub(super) from: Vec2,
    pub(super) to: Vec2,
    pub(super) item: bool,
    pub(super) emphasis: Availability,
}

/// A text primitive (node label, etc.) in screen space.
#[derive(Debug, Clone)]
pub(super) struct TextCmd {
    pub(super) content: String,
    pub(super) size: f32,
}

/// Visible geometry grouped in paint order.
#[derive(Debug, Clone, Default)]
pub(super) struct PreparedScene {
    pub(super) use_dots: bool,
    pub(super) nodes: Vec<NodeCmd>,
    pub(super) edges: Vec<LineCmd>,
    pub(super) labels: Vec<TextCmd>,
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

    fn radius(&self, index: usize) -> f32 {
        if !self.by_connections {
            return self.base();
        }
        let degree = match self.lens {
            Some(view) => view
                .nodes
                .get(&self.snapshot.nodes[index].id)
                .map_or(0, |n| n.incident.len()),
            None => self.snapshot.connections[index],
        } as f32;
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

/// Prepare visible geometry from a graph snapshot and viewport.
///
/// - `selected_idx`: index into `snapshot.nodes` of the currently selected node, if any.
/// - `font_scale`: multiplier applied to node label font size clamp bounds
///   (`rem_size / 16.0` keeps labels proportional to the configured UI font size).
pub(super) fn prepare_scene(
    snapshot: &GraphSnapshot,
    viewport: &Viewport,
    selected_idx: Option<usize>,
    font_scale: f32,
    lens: Option<&Viewpoint>,
    avatars: &crate::avatar::Images,
    by_connections: bool,
) -> PreparedScene {
    let (world_min, world_max) = viewport.world_rect();
    let lod = viewport.lod_level();

    let sizes = IconSizes {
        snapshot,
        viewport,
        lens,
        by_connections,
    };
    let margin = Vec2::splat(sizes.max_world_radius());
    let mut visible_indices = snapshot.nodes_in_viewport(world_min - margin, world_max + margin);
    visible_indices.retain(|&i| {
        let r = Vec2::splat(sizes.radius(i) / viewport.zoom());
        let p = snapshot.nodes[i].position;
        (p + r).cmpge(world_min).all() && (p - r).cmple(world_max).all()
    });

    // Build a visibility bitset for edge culling
    let mut visible_set = vec![false; snapshot.nodes.len()];
    for &idx in &visible_indices {
        visible_set[idx] = true;
    }

    let mut out = PreparedScene {
        use_dots: lod == LodLevel::Dot,
        ..Default::default()
    };

    // Edges first (drawn behind nodes)
    if lod != LodLevel::Dot {
        let mut line = |source: usize, target: usize, emphasis, item| {
            let from = viewport.world_to_screen(snapshot.nodes[source].position);
            let to = viewport.world_to_screen(snapshot.nodes[target].position);
            out.edges.push(LineCmd {
                from,
                to,
                emphasis,
                item,
            });
        };
        if let Some(view) = lens {
            // Draw the strongest coincident stroke last. Inspection retains
            // every sibling; speech never promotes the underlying private row.
            for (key, link) in &view.links {
                if let (Some(&from), Some(&to)) = (
                    snapshot.id_to_idx.get(&key.from),
                    snapshot.id_to_idx.get(&key.to),
                ) && (visible_set[from] || visible_set[to])
                {
                    line(from, to, link.cue.row.availability, key.is_anchored());
                }
            }
            out.edges.sort_unstable_by_key(|e| e.emphasis);
        } else {
            for idx in snapshot.edges_in_viewport(&visible_set) {
                let edge = &snapshot.edges[idx];
                line(
                    edge.source_idx,
                    edge.target_idx,
                    Availability::Background,
                    false,
                );
            }
            for key in &snapshot.item_links {
                let from = snapshot.id_to_idx[&key.from];
                let to = snapshot.id_to_idx[&key.to];
                if visible_set[from] || visible_set[to] {
                    line(from, to, Availability::Background, true);
                }
            }
        }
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
            avatar: if lod == LodLevel::Full {
                avatars.get(&node.id).cloned()
            } else {
                None
            },
            center: screen_pos,
            radius: screen_radius,
            marker,
            selected: is_selected,
            emphasis,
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
    #[cfg(test)]
    fn overlaps(self, other: Self) -> bool {
        (self.center - other.center)
            .abs()
            .cmplt(self.half + other.half)
            .all()
    }

    fn crosses(self, edge: &LineCmd) -> bool {
        // Separating axes: the two box axes and the segment normal.
        let delta = edge.to - edge.from;
        let offset = self.center - (edge.from + edge.to) * 0.5;
        let normal = delta.perp();
        offset.abs().cmple(self.half + delta.abs() * 0.5).all()
            && offset.dot(normal).abs() <= self.half.dot(normal.abs())
    }
}

impl NodeCmd {
    fn clearance(&self) -> LabelBox {
        let r = self.radius * if self.selected { 1.45 } else { 1. };
        let top = if self.emphasis == Availability::Connected {
            self.radius * 1.45 + 5.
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
        if self.labels.is_empty() {
            return RTree::new();
        }
        RTree::bulk_load(self.nodes.iter().map(NodeCmd::clearance).collect())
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
        .filter(|b| {
            b.center.cmpge(half).all()
                && (b.center + half).cmple(canvas_size).all()
                && placed
                    .locate_in_envelope_intersecting(b.envelope())
                    .next()
                    .is_none()
        });
        // In dense views avoid scanning every edge for every candidate.
        // The caption backing still protects text from crossing links.
        if self.nodes.len() > 32 {
            candidates.next()
        } else {
            candidates.min_by_key(|b| {
                let below = b.center.y > node.center.y;
                let crosses = self.edges.iter().any(|edge| b.crosses(edge));
                (!below, crosses)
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

    #[test]
    fn displayed_bounds_follow_degree_not_culling_or_zoom() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, c, isolated] = super::super::viewpoint_fixture::connections(&graph)?;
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
                let [hub, three, one, zero] =
                    [a, b, c, isolated].map(|id| sizes.radius(snap.id_to_idx[&id]));
                assert!(hub > three && three > one && one > zero && zero > 0.);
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
                    hub
                );
                let corner = center + Vec2::splat(hub * 0.95);
                assert_eq!(sizes.hit(corner), Some(snap.id_to_idx[&a]));
                assert_eq!(sizes.hit(center + Vec2::X * (hub + 0.1)), None);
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
    fn count_incident_keys_like_details_and_viewpoint() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let ids @ [a, b, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let snap = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, b)?;
        assert_eq!(snap.edges.len(), 3, "only ordinary layout springs");
        assert_eq!(snap.item_links.len(), 2);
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
        assert_eq!(scene.edges[0].to, Vec2::new(260.0, 100.0));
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
