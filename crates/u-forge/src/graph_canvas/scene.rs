//! Owned canvas-local geometry. Painting needs no snapshot borrow.
use glam::Vec2;
use std::sync::Arc;
use u_forge_core::graph::viewpoint::Availability;
use u_forge_graph_view::viewpoint::Viewpoint;
use u_forge_graph_view::{GraphSnapshot, LodLevel, Viewport};

use crate::ui::graph_colors::node_type_color;

/// A node primitive (circle / squircle) in screen space.
#[derive(Debug, Clone)]
pub(super) struct NodeCmd {
    pub(super) center: Vec2,
    pub(super) radius: f32,
    pub(super) color: u32,
    pub(super) icon: Option<IconCmd>,
    /// Whether this node is the currently selected node.
    pub(super) selected: bool,
    pub(super) emphasis: Availability,
}

#[derive(Debug, Clone)]
pub(super) struct IconCmd {
    pub(super) center: Vec2,
    pub(super) side: f32,
    pub(super) artwork: Artwork,
}

#[derive(Debug, Clone)]
pub(super) enum Artwork {
    Schema(Arc<u_forge_graph_view::NodeIcon>),
    Avatar(Arc<gpui::RenderImage>),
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
    pub(super) position: Vec2,
    pub(super) content: String,
    pub(super) size: f32,
    pub(super) color: [u8; 4],
}

/// Visible geometry grouped in paint order.
#[derive(Debug, Clone, Default)]
pub(super) struct PreparedScene {
    pub(super) use_dots: bool,
    pub(super) external_labels: bool,
    pub(super) nodes: Vec<NodeCmd>,
    pub(super) edges: Vec<LineCmd>,
    pub(super) labels: Vec<TextCmd>,
}

/// Node radius in world units. Exported so the GPUI renderer can compute hit-test distances.
pub(super) const NODE_RADIUS: f32 = 10.0;
const DOT_RADIUS: f32 = 3.0;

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
) -> PreparedScene {
    let (world_min, world_max) = viewport.world_rect();
    let lod = viewport.lod_level();

    // Determine which nodes are visible using the R-tree spatial index
    let visible_indices = snapshot.nodes_in_viewport(
        world_min - Vec2::splat(NODE_RADIUS),
        world_max + Vec2::splat(NODE_RADIUS),
    );

    // Build a visibility bitset for edge culling
    let mut visible_set = vec![false; snapshot.nodes.len()];
    for &idx in &visible_indices {
        visible_set[idx] = true;
    }

    let mut out = PreparedScene {
        use_dots: lod == LodLevel::Dot,
        // Only do pairwise placement for a small, detailed view.
        external_labels: lod == LodLevel::Full && visible_indices.len() <= 32,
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

    let screen_radius = if out.use_dots {
        DOT_RADIUS
    } else {
        NODE_RADIUS * viewport.zoom()
    };

    out.nodes.reserve(visible_indices.len());
    for &idx in &visible_indices {
        let node = &snapshot.nodes[idx];
        let screen_pos = viewport.world_to_screen(node.position);
        let is_selected = selected_idx == Some(idx);
        let emphasis = lens
            .and_then(|view| view.nodes.get(&node.id))
            .map_or(Availability::Background, |n| n.cue.strongest.availability);
        let base_color = if emphasis == Availability::Unavailable {
            0x9395a4
        } else {
            node_type_color(&node.object_type)
        };
        let color = if is_selected {
            brighten(base_color, 1.45)
        } else {
            base_color
        };

        // Keep artwork geometry independent of external caption placement.
        let close_up = !out.use_dots && screen_radius > 10.;
        let icon = (lod == LodLevel::Full)
            .then(|| {
                avatars
                    .get(&node.id)
                    .cloned()
                    .map(Artwork::Avatar)
                    .or_else(|| node.icon.clone().map(Artwork::Schema))
            })
            .flatten()
            .map(|artwork| {
                let (offset, side) = if close_up { (-0.37, 1.) } else { (0., 1.6) };
                IconCmd {
                    center: screen_pos + Vec2::Y * (offset * screen_radius),
                    side: side * screen_radius,
                    artwork,
                }
            });
        let has_icon = icon.is_some();
        out.nodes.push(NodeCmd {
            icon,
            center: screen_pos,
            radius: screen_radius,
            color,
            selected: is_selected,
            emphasis,
        });

        if out.external_labels {
            out.labels.push(TextCmd {
                position: screen_pos,
                content: node.name.clone(),
                size: (screen_radius * 0.75).clamp(14. * font_scale, 16. * font_scale),
                color: [205, 214, 244, 255],
            });
        } else if close_up {
            // Font size proportional to node screen size, clamped to a readable range.
            // Clamp bounds scale with font_scale so labels stay proportional to the UI font size.
            let mut font_size = (screen_radius * 0.75).clamp(7.0 * font_scale, 16.0 * font_scale);
            let mut position = screen_pos;
            if has_icon {
                position.y += screen_radius * 0.5;
                font_size = font_size.min(screen_radius * 0.6);
            }
            // Approximate max chars that fit horizontally inside the squircle.
            let max_chars = ((screen_radius * 2.0 * 0.8) / (font_size * 0.55)) as usize;
            let max_chars = max_chars.max(2);
            let display_name = if node.name.chars().count() > max_chars {
                let mut s: String = node
                    .name
                    .chars()
                    .take(max_chars.saturating_sub(1))
                    .collect();
                s.push('…');
                s
            } else {
                node.name.clone()
            };
            out.labels.push(TextCmd {
                // Center position — the renderer centers the text here.
                position,
                content: display_name,
                size: font_size,
                // Dark text for contrast against the pastel node fills.
                color: [10, 8, 20, 220],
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

impl LabelBox {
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
    /// Prefer a centered caption, moving around the node to avoid crossing
    /// links. Never cover another caption, icon or selection cue.
    pub(super) fn place_label(
        &self,
        index: usize,
        text_size: Vec2,
        canvas_size: Vec2,
        placed: &[LabelBox],
    ) -> Option<LabelBox> {
        let node = self.nodes[index].clearance();
        let half = text_size * 0.5 + Vec2::new(3., 2.);
        let gap = node.half + half + Vec2::splat(2.);
        let shift = (half.x - node.half.x).max(0.);
        [
            Vec2::Y * gap.y,
            -Vec2::Y * gap.y,
            Vec2::X * gap.x,
            -Vec2::X * gap.x,
            Vec2::new(shift, gap.y),
            Vec2::new(-shift, gap.y),
            Vec2::new(shift, -gap.y),
            Vec2::new(-shift, -gap.y),
        ]
        .into_iter()
        .map(|offset| LabelBox {
            center: node.center + offset,
            half,
        })
        .filter(|b| {
            b.center.cmpge(half).all()
                && (b.center + half).cmple(canvas_size).all()
                && !self.nodes.iter().any(|n| b.overlaps(n.clearance()))
                && !placed.iter().any(|p| b.overlaps(*p))
        })
        .min_by_key(|b| self.edges.iter().filter(|edge| b.crosses(edge)).count())
    }
}

fn brighten(color: u32, factor: f32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes();
    let scale = |channel: u8| (channel as f32 * factor).min(255.0) as u8;
    u32::from_be_bytes([0, scale(r), scale(g), scale(b)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use u_forge_core::{EdgeType, KnowledgeGraph, ObjectBuilder};
    use u_forge_graph_view::build_snapshot;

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
            prepare_scene(&snap, &viewport, None, 1., None, &avatars)
        };
        assert!(at(0.2).nodes.iter().all(|n| n.icon.is_none()));
        let normal = at(1.);
        assert_eq!(normal.nodes.len(), 9);
        assert_eq!(normal.labels.len(), 9);
        for (index, (id, x, _)) in positions.iter().take(2).enumerate() {
            let viewport = Viewport::new(Vec2::new(120., 0.), Vec2::splat(800.), 1.)?;
            let center = viewport.world_to_screen(Vec2::new(*x, 0.));
            let icon = normal
                .nodes
                .iter()
                .find(|n| n.center == center)
                .unwrap()
                .icon
                .as_ref()
                .unwrap();
            match &icon.artwork {
                Artwork::Avatar(image) => assert!(index == 0 && Arc::ptr_eq(image, &avatar)),
                Artwork::Schema(shape) => {
                    assert!(index == 1 && Arc::ptr_eq(shape, &snap.legend_icons["actor"]))
                }
            }
            assert_eq!(snap.nodes[snap.id_to_idx[id]].object_type, "actor");
        }
        for node in normal.nodes {
            assert_eq!(node.icon.unwrap().center, node.center);
        }
        let close = at(2.);
        assert_eq!(close.labels.len(), 9);
        let mut placed = Vec::new();
        for (i, node) in close.nodes.iter().enumerate() {
            let icon = node.icon.as_ref().unwrap();
            let label = close
                .place_label(i, Vec2::new(44., 18.), Vec2::splat(800.), &placed)
                .unwrap();
            assert!(icon.center.y + icon.side / 2. <= label.center.y - label.half.y);
            placed.push(label);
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
            let scene = prepare_scene(&snap, &viewport, None, 1., None, &Default::default());
            assert_eq!(scene.edges.len(), 12);
            assert_eq!(scene.labels.len(), cast.len());
            let mut placed = Vec::new();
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
                    // The default position below the station would hide its link.
                    assert!(!scene.edges.iter().any(|edge| rect.crosses(edge)));
                }
                assert!(!placed.iter().any(|other| rect.overlaps(*other)));
                assert!(
                    !scene
                        .nodes
                        .iter()
                        .any(|node| rect.overlaps(node.clearance()))
                );
                placed.push(rect);
            }
        }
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
        let scene = prepare_scene(&snapshot, &viewport, None, 1.0, None, &Default::default());
        // The circle crosses the right clip boundary. Both endpoints of
        // the second edge are outside, even though it crosses the viewport.
        assert_eq!(scene.nodes.len(), 1);
        let node = &scene.nodes[0];
        assert_eq!(node.center, Vec2::new(210.0, 100.0));
        assert_eq!(node.radius, 20.0);
        assert!(node.icon.is_none());
        assert_eq!(node.color, 0x94f0ac);
        assert_eq!(node.color, node_type_color("character"));
        assert_eq!(scene.edges.len(), 1);
        assert_eq!(scene.edges[0].from, node.center);
        assert_eq!(scene.edges[0].to, Vec2::new(260.0, 100.0));
        assert_eq!(scene.labels.len(), 1);
        let label = scene
            .place_label(0, Vec2::new(50., 18.), viewport.size(), &[])
            .unwrap();
        assert!(label.center.x + label.half.x <= node.center.x - node.radius);
        assert_eq!(scene.labels[0].content, "Éowyn");
        assert_eq!(scene.labels[0].size, 15.0);

        let hit = snapshot.node_at_point_aabb(
            viewport.screen_to_world(Vec2::new(195.0, 100.0)),
            NODE_RADIUS * 1.5,
        );
        assert_eq!(hit, Some(snapshot.id_to_idx[&near]));
        let selected = prepare_scene(&snapshot, &viewport, hit, 1.0, None, &Default::default());
        assert!(selected.nodes[0].selected);
        assert_ne!(selected.nodes[0].color, node.color);

        let zoomed_out = |zoom| {
            let vp = Viewport::new(Vec2::ZERO, Vec2::splat(200.0), zoom).unwrap();
            prepare_scene(&snapshot, &vp, None, 1.0, None, &Default::default())
        };
        let normal = zoomed_out(1.0);
        assert_eq!(normal.edges.len(), 2);
        assert_eq!(normal.labels.len(), 3);
        let dots = zoomed_out(0.2);
        assert!(dots.use_dots);
        assert_eq!(dots.nodes.len(), 3);
        assert!(dots.nodes.iter().all(|node| node.radius == 3.0));
        assert!(dots.edges.is_empty() && dots.labels.is_empty());
    }
}
