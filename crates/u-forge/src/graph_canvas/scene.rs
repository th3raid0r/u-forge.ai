//! Owned canvas-local geometry. Painting needs no snapshot borrow.
use glam::Vec2;
use u_forge_graph_view::{GraphSnapshot, LodLevel, Viewport};

use crate::ui::graph_colors::node_type_color;

/// A node primitive (circle / squircle) in screen space.
#[derive(Debug, Clone)]
pub(super) struct NodeCmd {
    pub(super) center: Vec2,
    pub(super) radius: f32,
    pub(super) color: u32,
    /// Whether this node is the currently selected node.
    pub(super) selected: bool,
}

/// An edge primitive (straight line) in screen space.
#[derive(Debug, Clone)]
pub(super) struct LineCmd {
    pub(super) from: Vec2,
    pub(super) to: Vec2,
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
        ..Default::default()
    };

    // Edges first (drawn behind nodes)
    if lod != LodLevel::Dot {
        let visible_edge_indices = snapshot.edges_in_viewport(&visible_set);
        out.edges.reserve(visible_edge_indices.len());
        for idx in visible_edge_indices {
            let edge = &snapshot.edges[idx];
            let from = viewport.world_to_screen(snapshot.nodes[edge.source_idx].position);
            let to = viewport.world_to_screen(snapshot.nodes[edge.target_idx].position);
            out.edges.push(LineCmd { from, to });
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
        let base_color = node_type_color(&node.object_type);
        let color = if is_selected {
            brighten(base_color, 1.45)
        } else {
            base_color
        };

        out.nodes.push(NodeCmd {
            center: screen_pos,
            radius: screen_radius,
            color,
            selected: is_selected,
        });

        // Node label — rendered inside the squircle when the node is large enough on screen.
        if lod != LodLevel::Dot && screen_radius > 10.0 {
            // Font size proportional to node screen size, clamped to a readable range.
            // Clamp bounds scale with font_scale so labels stay proportional to the UI font size.
            let font_size = (screen_radius * 0.75).clamp(7.0 * font_scale, 16.0 * font_scale);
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
                position: screen_pos,
                content: display_name,
                size: font_size,
                // Dark text for contrast against the pastel node fills.
                color: [10, 8, 20, 220],
            });
        }
    }

    out
}

fn brighten(color: u32, factor: f32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes();
    let scale = |channel: u8| (channel as f32 * factor).min(255.0) as u8;
    u32::from_be_bytes([0, scale(r), scale(g), scale(b)])
}
