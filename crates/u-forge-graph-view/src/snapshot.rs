use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, ensure};
use glam::{DVec2, Vec2};
use rstar::RTree;
use serde_json::Value as JsonValue;
use u_forge_core::{KnowledgeGraph, ObjectId};

use crate::layout::force_directed_layout_with_fixed;
use crate::spatial::NodeEntry;

/// The package format also accepts line art. A return to an earlier
/// vertex can trace interior details that would disappear inside a fill.
#[derive(Debug, PartialEq, Eq)]
pub struct NodeIcon {
    pub points: Vec<[u8; 2]>,
    pub filled: bool,
}

impl NodeIcon {
    fn new(points: Vec<[u8; 2]>) -> Arc<Self> {
        let mut seen = HashSet::new();
        let filled = points.iter().all(|p| seen.insert(*p));
        Arc::new(Self { points, filled })
    }
}

/// A single node ready for rendering.
#[derive(Debug, Clone)]
pub struct NodeView {
    pub id: ObjectId,
    pub name: String,
    pub object_type: String,
    /// Shared by nodes of the same type in the same schema revision.
    pub icon: Option<Arc<NodeIcon>>,
    pub position: Vec2,
    /// All schema-defined properties, including `"description"` and `"tags"`.
    pub properties: JsonValue,
}

/// An edge between two nodes, stored as indices into `GraphSnapshot::nodes`.
///
/// Using `usize` indices instead of `ObjectId` avoids a hashmap lookup per
/// edge per frame in the render hot path.
#[derive(Debug, Clone)]
pub struct EdgeView {
    pub source_idx: usize,
    pub target_idx: usize,
    pub edge_type: String,
    pub weight: f32,
}

/// In-memory snapshot of the graph, optimized for rendering.
pub struct GraphSnapshot {
    pub nodes: Vec<NodeView>,
    pub edges: Vec<EdgeView>,
    /// Item relationships are display-only, not owner-to-owner layout springs.
    pub item_links: Vec<u_forge_core::EdgeKey>,
    pub spatial_index: RTree<NodeEntry>,
    /// Unique node `object_type` values, sorted case-insensitively. Precomputed
    /// at snapshot build time so renderers can draw the color legend without
    /// iterating `nodes` every paint frame.
    pub legend_types: Vec<String>,
    /// Only show a type-wide symbol when its label is unambiguous.
    pub legend_icons: HashMap<String, Arc<NodeIcon>>,
    /// Maps each node's `ObjectId` to its index in `nodes`. Used by
    /// `nodes_in_viewport` to resolve spatial-index entries to `nodes` indices,
    /// and by `refresh_node_metadata` to locate existing nodes cheaply.
    pub id_to_idx: HashMap<ObjectId, usize>,
    /// Count of nodes per `object_type`. Maintained alongside `legend_types` so
    /// incremental updates can detect when a type is fully removed (count → 0)
    /// without a full O(N) scan.
    pub type_counts: HashMap<String, usize>,
}

impl GraphSnapshot {
    /// Refresh names and properties for a deduplicated set of existing nodes.
    ///
    /// The caller must establish that no structural changes were missed. Returns
    /// `Ok(false)` if an ID is unknown, a row has disappeared, or a type has
    /// changed, in which case the caller should rebuild from storage. No part
    /// of the snapshot is changed unless the whole patch succeeds.
    pub fn refresh_node_metadata(
        &mut self,
        graph: &KnowledgeGraph,
        ids: &HashSet<ObjectId>,
    ) -> Result<bool> {
        let ontology = graph.ontology();
        let mut updates = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(&idx) = self.id_to_idx.get(id) else {
                return Ok(false);
            };
            tracing::trace!(name: "graph_snapshot_metadata_read", %id, "Read node by ID");
            let Some(metadata) = graph.get_object(*id)? else {
                return Ok(false);
            };
            let icon = ontology
                .object(&metadata.object_type, metadata.schema_name.as_deref())
                .and_then(|selected| selected.definition.canvas_icon());
            if self.nodes[idx].object_type != metadata.object_type
                || self.nodes[idx].icon.as_ref().map(|i| &i.points) != icon.as_ref()
            {
                return Ok(false);
            }
            updates.push((idx, metadata.name, metadata.properties));
        }
        for (idx, name, properties) in updates {
            self.nodes[idx].name = name;
            self.nodes[idx].properties = properties;
        }
        Ok(true)
    }

    /// Return indices of nodes whose positions fall within the given rectangle.
    pub fn nodes_in_viewport(&self, min: Vec2, max: Vec2) -> Vec<usize> {
        use rstar::AABB;
        let envelope = AABB::from_corners([min.x, min.y], [max.x, max.y]);
        self.spatial_index
            .locate_in_envelope(envelope)
            .filter_map(|entry| self.id_to_idx.get(&entry.id).copied())
            .collect()
    }

    /// Move one node without invalidating hit tests or bulk-loading the tree.
    pub fn move_node(&mut self, index: usize, position: Vec2) {
        let node = &mut self.nodes[index];
        if !position.is_finite() || node.position == position {
            return;
        }
        let mut entry = NodeEntry {
            id: node.id,
            position: node.position.to_array(),
        };
        self.spatial_index.remove(&entry);
        node.position = position;
        entry.position = position.to_array();
        self.spatial_index.insert(entry);
    }

    /// Return the index of the node closest to `world_pos` within `max_dist` world units,
    /// or `None` if no node is within range.
    pub fn node_at_position(&self, world_pos: Vec2, max_dist: f32) -> Option<usize> {
        self.nodes_in_viewport(
            world_pos - Vec2::splat(max_dist),
            world_pos + Vec2::splat(max_dist),
        )
        .into_iter()
        .filter_map(|idx| {
            let dist = (self.nodes[idx].position - world_pos).length();
            if dist <= max_dist {
                Some((idx, dist))
            } else {
                None
            }
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(idx, _)| idx)
    }

    /// Return the index of the closest node whose AABB (centered on the node,
    /// half-extent `half_size` in each axis) contains `world_pos`.
    ///
    /// Prefer this over [`node_at_position`] for hit-testing squircle nodes —
    /// the rectangular test matches the visual footprint of a rounded square.
    pub fn node_at_point_aabb(&self, world_pos: Vec2, half_size: f32) -> Option<usize> {
        self.nodes_in_viewport(
            world_pos - Vec2::splat(half_size),
            world_pos + Vec2::splat(half_size),
        )
        .into_iter()
        .filter_map(|idx| {
            let delta = (self.nodes[idx].position - world_pos).abs();
            if delta.x <= half_size && delta.y <= half_size {
                // Use L∞ distance so the closest node in AABB sense is preferred.
                let dist = delta.x.max(delta.y);
                Some((idx, dist))
            } else {
                None
            }
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(idx, _)| idx)
    }

    /// Return indices of edges where at least one endpoint is visible.
    pub fn edges_in_viewport(&self, visible_nodes: &[bool]) -> Vec<usize> {
        self.edges
            .iter()
            .enumerate()
            .filter(|(_, e)| visible_nodes[e.source_idx] || visible_nodes[e.target_idx])
            .map(|(i, _)| i)
            .collect()
    }
}

fn build_spatial_index(nodes: &[NodeView]) -> RTree<NodeEntry> {
    tracing::trace!(
        name: "graph_snapshot_spatial_build",
        entries = nodes.len(),
        "Bulk-load spatial index"
    );
    RTree::bulk_load(
        nodes
            .iter()
            .map(|n| NodeEntry {
                id: n.id,
                position: [n.position.x, n.position.y],
            })
            .collect(),
    )
}

/// Build a `GraphSnapshot` from a `KnowledgeGraph`.
///
/// 1. Fetches all objects, edges, and any previously saved canvas positions
/// 2. Builds an ObjectId → index map
/// 3. Converts edges to index-based EdgeViews
/// 4. Restores saved positions and seeds new nodes near stable graph anchors
/// 5. Relaxes only nodes without a saved position
/// 6. Builds the R-tree spatial index
pub fn build_snapshot(graph: &KnowledgeGraph) -> Result<GraphSnapshot> {
    let total_start = std::time::Instant::now();
    let read_start = std::time::Instant::now();
    let ontology = graph.ontology();
    let u_forge_core::CanvasRows {
        objects,
        edges: raw_edges,
        positions: saved_positions,
    } = {
        // Use one transaction for both kinds of line in narrative worlds.
        // Do not require classification for legacy or invalid worlds: the
        // GM must still be able to open them and repair their definitions.
        let narrative = ontology.edge_names().any(|name| {
            ontology
                .edge(name)
                .is_some_and(|edge| edge.definition.rule.is_some())
        });
        if narrative {
            graph
                .viewpoint_canvas(None)
                .map(|(rows, _)| rows)
                .or_else(|error| {
                    tracing::warn!(%error, "Showing ordinary canvas without item links");
                    graph.canvas_rows()
                })?
        } else {
            graph.canvas_rows()?
        }
    };
    let read_duration_us = read_start.elapsed().as_micros() as u64;

    // Build ObjectId → usize index map
    let id_to_idx: HashMap<ObjectId, usize> = objects
        .iter()
        .enumerate()
        .map(|(i, obj)| (obj.id, i))
        .collect();

    // Convert to NodeViews (positions will be set below)
    let mut icons = HashMap::new();
    let mut nodes: Vec<NodeView> = objects
        .into_iter()
        .map(|obj| NodeView {
            icon: ontology
                .object(&obj.object_type, obj.schema_name.as_deref())
                .and_then(|selected| {
                    icons
                        .entry((
                            selected.schema.name.as_str(),
                            selected.definition.name.as_str(),
                        ))
                        .or_insert_with(|| selected.definition.canvas_icon().map(NodeIcon::new))
                        .clone()
                }),
            id: obj.id,
            name: obj.name,
            object_type: obj.object_type,
            position: Vec2::ZERO,
            properties: obj.properties,
        })
        .collect();

    // Convert edges — skip any referencing unknown nodes
    let mut item_links = Vec::new();
    let edges: Vec<EdgeView> = raw_edges
        .into_iter()
        .filter_map(|e| {
            let src = *id_to_idx.get(&e.from)?;
            let tgt = *id_to_idx.get(&e.to)?;
            if e.is_anchored() {
                item_links.push(u_forge_core::EdgeKey::from(&e));
                return None;
            }
            Some(EdgeView {
                source_idx: src,
                target_idx: tgt,
                edge_type: e.edge_type.into_inner(),
                weight: e.weight,
            })
        })
        .collect();

    let layout_start = std::time::Instant::now();
    apply_saved_and_layout_new_nodes(&mut nodes, &edges, &saved_positions);
    ensure_finite_positions(&nodes)?;
    let layout_duration_us = layout_start.elapsed().as_micros() as u64;

    // Build R-tree spatial index from final positions
    let index_start = std::time::Instant::now();
    let spatial_index = build_spatial_index(&nodes);
    let index_duration_us = index_start.elapsed().as_micros() as u64;

    // Precompute type counts and the sorted unique type list for the legend.
    let legend_start = std::time::Instant::now();
    let (legend_types, type_counts) = build_legend(&nodes);
    let legend_icons = icons
        .into_iter()
        .filter_map(|((_, label), icon)| Some((label, icon?)))
        .filter(|(label, _)| ontology.object_variants(label).len() == 1)
        .map(|(label, icon)| (label.to_owned(), icon))
        .collect();
    let legend_duration_us = legend_start.elapsed().as_micros() as u64;

    tracing::info!(
        nodes = nodes.len(),
        edges = edges.len(),
        saved_positions = saved_positions.len(),
        read_duration_us,
        layout_duration_us,
        index_duration_us,
        legend_duration_us,
        duration_us = total_start.elapsed().as_micros() as u64,
        "Graph snapshot built"
    );

    Ok(GraphSnapshot {
        nodes,
        edges,
        item_links,
        spatial_index,
        legend_types,
        legend_icons,
        id_to_idx,
        type_counts,
    })
}

/// Compatibility entry point for callers without an identified metadata delta.
/// Always derive counts and legend from the same rows as the spatial index:
/// an ID-only diff cannot detect type changes or removal of a whole group.
pub fn build_snapshot_incremental(
    graph: &KnowledgeGraph,
    _prev: &GraphSnapshot,
) -> Result<GraphSnapshot> {
    build_snapshot(graph)
}

fn ensure_finite_positions(nodes: &[NodeView]) -> Result<()> {
    ensure!(
        nodes.iter().all(|node| node.position.is_finite()),
        "Graph snapshot contains a non-finite node position"
    );
    Ok(())
}

/// Restore fixed saved positions, deterministically seed new nodes, then relax
/// only the new portion of the graph.
fn apply_saved_and_layout_new_nodes(
    nodes: &mut [NodeView],
    edges: &[EdgeView],
    saved_positions: &HashMap<ObjectId, (f32, f32)>,
) {
    const RING_GAP: f32 = 120.0;
    const NEIGHBOUR_OFFSET: f32 = 60.0;

    let fixed = nodes
        .iter()
        .map(|node| saved_positions.contains_key(&node.id))
        .collect::<Vec<_>>();
    for node in nodes.iter_mut() {
        if let Some(&(x, y)) = saved_positions.get(&node.id) {
            node.position = Vec2::new(x, y);
        }
    }
    if fixed.iter().all(|is_fixed| *is_fixed) {
        return;
    }

    let saved_points = nodes
        .iter()
        .zip(&fixed)
        .filter_map(|(node, fixed)| {
            fixed.then_some(DVec2::new(
                f64::from(node.position.x),
                f64::from(node.position.y),
            ))
        })
        .collect::<Vec<_>>();
    let center = if saved_points.is_empty() {
        DVec2::ZERO
    } else {
        let min = saved_points
            .iter()
            .copied()
            .reduce(DVec2::min)
            .unwrap_or(DVec2::ZERO);
        let max = saved_points
            .iter()
            .copied()
            .reduce(DVec2::max)
            .unwrap_or(DVec2::ZERO);
        (min + max) * 0.5
    };
    let base_radius = saved_points
        .iter()
        .map(|point| (*point - center).length())
        .fold(0.0_f64, f64::max)
        + f64::from(RING_GAP);

    let mut unsaved = fixed
        .iter()
        .enumerate()
        .filter_map(|(index, fixed)| (!fixed).then_some(index))
        .collect::<Vec<_>>();
    unsaved.sort_by_key(|index| nodes[*index].id.to_string());
    let count = unsaved.len();
    let ring_radius = base_radius.max(f64::from(RING_GAP) + count as f64 * 8.0);

    for (rank, index) in unsaved.into_iter().enumerate() {
        let angle = std::f32::consts::TAU * rank as f32 / count.max(1) as f32;
        let direction = DVec2::new(f64::from(angle.cos()), f64::from(angle.sin()));
        let saved_neighbours = edges
            .iter()
            .filter_map(|edge| {
                let other = if edge.source_idx == index {
                    edge.target_idx
                } else if edge.target_idx == index {
                    edge.source_idx
                } else {
                    return None;
                };
                fixed[other].then_some(DVec2::new(
                    f64::from(nodes[other].position.x),
                    f64::from(nodes[other].position.y),
                ))
            })
            .collect::<Vec<_>>();
        let seeded = if saved_neighbours.is_empty() {
            center + direction * ring_radius
        } else {
            let neighbour_center =
                saved_neighbours.iter().copied().sum::<DVec2>() / saved_neighbours.len() as f64;
            neighbour_center + direction * f64::from(NEIGHBOUR_OFFSET)
        };
        nodes[index].position = finite_vec2(seeded);
    }

    force_directed_layout_with_fixed(nodes, edges, &fixed);
}

fn finite_vec2(value: DVec2) -> Vec2 {
    debug_assert!(value.is_finite());
    Vec2::new(
        value.x.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32,
        value.y.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32,
    )
}

/// Build `(legend_types, type_counts)` from a node slice in O(N).
fn build_legend(nodes: &[NodeView]) -> (Vec<String>, HashMap<String, usize>) {
    let mut type_counts: HashMap<String, usize> = HashMap::new();
    for n in nodes {
        *type_counts.entry(n.object_type.clone()).or_insert(0) += 1;
    }
    let mut legend_types: Vec<String> = type_counts.keys().cloned().collect();
    legend_types.sort_by_cached_key(|a| (a.to_lowercase(), a.clone()));
    (legend_types, type_counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use u_forge_core::{EdgeType, KnowledgeGraph, ObjectBuilder};

    fn test_graph() -> (TempDir, KnowledgeGraph) {
        let dir = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        (dir, graph)
    }

    #[test]
    fn draft_line_details_survive_but_new_silhouettes_fill() -> Result<()> {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/drafts/sine-nomine");
        let draft = u_forge_core::SchemaIngestion::load_import_directory(&dir.join("package"))?;
        for label in ["asset", "rule", "homebrew"] {
            let icon = NodeIcon::new(draft.object_types[label].canvas_icon().unwrap());
            assert!(!icon.filled, "{label}");
        }
        let release = u_forge_core::schema::package::load_chain(
            &dir.join("proposal/package"),
            "sine-nomine",
            1,
        )?;
        let schema =
            u_forge_core::SchemaIngestion::load_import_directory(&dir.join("proposal/package"))?;
        for (label, object) in schema.object_types {
            let icon = NodeIcon::new(object.canvas_icon().unwrap());
            assert_eq!(icon.points, release[0].resolve_icon(&label).points);
            assert!(icon.filled, "{label}");
        }
        Ok(())
    }

    #[test]
    fn build_snapshot_empty_graph() {
        let (_dir, graph) = test_graph();
        let snap = build_snapshot(&graph).unwrap();
        assert!(snap.nodes.is_empty());
        assert!(snap.edges.is_empty());
    }

    #[test]
    fn build_snapshot_with_nodes_and_edges() {
        let (_dir, graph) = test_graph();

        let id_a = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let id_b = ObjectBuilder::character("Bob".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .connect_objects(id_a, id_b, EdgeType::new("knows"))
            .unwrap();

        let snap = build_snapshot(&graph).unwrap();
        assert_eq!(snap.nodes.len(), 2);
        assert_eq!(snap.edges.len(), 1);

        // Edge indices should be valid
        let edge = &snap.edges[0];
        assert!(edge.source_idx < snap.nodes.len());
        assert!(edge.target_idx < snap.nodes.len());

        // Nodes should have non-zero positions (layout ran)
        let a_pos = snap.nodes[edge.source_idx].position;
        let b_pos = snap.nodes[edge.target_idx].position;
        assert_ne!(a_pos, b_pos, "connected nodes should not overlap");
    }

    #[test]
    fn build_snapshot_skips_layout_when_all_positions_saved() {
        let (_dir, graph) = test_graph();

        let id_a = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let id_b = ObjectBuilder::character("Bob".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .connect_objects(id_a, id_b, EdgeType::new("knows"))
            .unwrap();

        // First build assigns layout-computed positions.
        let snap1 = build_snapshot(&graph).unwrap();
        let pos_a = snap1.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let pos_b = snap1.nodes.iter().find(|n| n.id == id_b).unwrap().position;

        // Save those positions — simulates a user who has arranged the graph.
        graph
            .save_layout(&[(id_a, pos_a.x, pos_a.y), (id_b, pos_b.x, pos_b.y)])
            .unwrap();

        // Second build must skip layout and use the saved positions exactly.
        let snap2 = build_snapshot(&graph).unwrap();
        let p2_a = snap2.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let p2_b = snap2.nodes.iter().find(|n| n.id == id_b).unwrap().position;

        assert_eq!(
            p2_a, pos_a,
            "saved position for Alice must be restored exactly"
        );
        assert_eq!(
            p2_b, pos_b,
            "saved position for Bob must be restored exactly"
        );
    }

    #[test]
    fn viewport_culling() {
        let (_dir, graph) = test_graph();

        for i in 0..10 {
            ObjectBuilder::character(format!("Node{i}"))
                .add_to_graph(&graph)
                .unwrap();
        }

        let snap = build_snapshot(&graph).unwrap();
        assert_eq!(snap.nodes.len(), 10);

        // Query the full bounding box — should return all nodes
        let all = snap.nodes_in_viewport(Vec2::splat(-10000.0), Vec2::splat(10000.0));
        assert_eq!(all.len(), 10);

        // Query a tiny box at the origin — should return fewer
        let near_origin = snap.nodes_in_viewport(Vec2::splat(-1.0), Vec2::splat(1.0));
        assert!(near_origin.len() <= 10);
    }

    #[test]
    fn incremental_snapshot_add_node_reuses_rtree() {
        let (_dir, graph) = test_graph();

        let id_a = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let id_b = ObjectBuilder::character("Bob".to_string())
            .add_to_graph(&graph)
            .unwrap();

        // Build initial snapshot and save positions so layout is skipped next time.
        let snap1 = build_snapshot(&graph).unwrap();
        let pos_a = snap1.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let pos_b = snap1.nodes.iter().find(|n| n.id == id_b).unwrap().position;
        graph
            .save_layout(&[(id_a, pos_a.x, pos_a.y), (id_b, pos_b.x, pos_b.y)])
            .unwrap();

        // Add a third node (no saved position yet).
        let id_c = ObjectBuilder::character("Carol".to_string())
            .add_to_graph(&graph)
            .unwrap();

        // Incremental rebuild must include all three nodes.
        let snap2 = build_snapshot_incremental(&graph, &snap1).unwrap();
        assert_eq!(snap2.nodes.len(), 3);
        assert!(snap2.id_to_idx.contains_key(&id_a));
        assert!(snap2.id_to_idx.contains_key(&id_b));
        assert!(snap2.id_to_idx.contains_key(&id_c));

        // Existing nodes must retain their saved positions.
        let p2_a = snap2.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let p2_b = snap2.nodes.iter().find(|n| n.id == id_b).unwrap().position;
        assert_eq!(p2_a, pos_a, "Alice's saved position must be preserved");
        assert_eq!(p2_b, pos_b, "Bob's saved position must be preserved");

        // All nodes must be in the spatial index.
        let all = snap2.nodes_in_viewport(Vec2::splat(-100_000.0), Vec2::splat(100_000.0));
        assert_eq!(all.len(), 3, "all three nodes must be in the spatial index");
    }

    #[test]
    fn incremental_snapshot_remove_node_updates_rtree() {
        let (_dir, graph) = test_graph();

        let id_a = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let id_b = ObjectBuilder::character("Bob".to_string())
            .add_to_graph(&graph)
            .unwrap();

        let snap1 = build_snapshot(&graph).unwrap();
        let pos_a = snap1.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let pos_b = snap1.nodes.iter().find(|n| n.id == id_b).unwrap().position;
        graph
            .save_layout(&[(id_a, pos_a.x, pos_a.y), (id_b, pos_b.x, pos_b.y)])
            .unwrap();

        // Delete Bob.
        graph.delete_object(id_b).unwrap();

        let snap2 = build_snapshot_incremental(&graph, &snap1).unwrap();
        assert_eq!(snap2.nodes.len(), 1);
        assert!(snap2.id_to_idx.contains_key(&id_a));
        assert!(!snap2.id_to_idx.contains_key(&id_b));

        // Spatial index must reflect the deletion.
        let all = snap2.nodes_in_viewport(Vec2::splat(-100_000.0), Vec2::splat(100_000.0));
        assert_eq!(
            all.len(),
            1,
            "only Alice should remain in the spatial index"
        );
    }

    #[test]
    fn saved_node_type_change_updates_legend_and_revision() {
        let (_dir, graph) = test_graph();
        let id = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let before = graph.canvas_revision();
        graph.save_layout(&[(id, 11.0, 22.0)]).unwrap();
        let saved = graph.canvas_revision();
        assert_ne!(before, saved);
        let original = build_snapshot(&graph).unwrap();
        let mut node = graph.get_object(id).unwrap().unwrap();
        node.object_type = "location".into();
        graph.update_object(node).unwrap();
        assert_ne!(saved, graph.canvas_revision());
        let updated = build_snapshot_incremental(&graph, &original).unwrap();
        assert_eq!(updated.legend_types, ["location"]);
        assert_eq!(updated.type_counts, HashMap::from([("location".into(), 1)]));
        assert_eq!(updated.nodes[0].position, Vec2::new(11.0, 22.0));
    }

    #[test]
    fn incremental_snapshot_legend_unchanged_when_types_unchanged() {
        let (_dir, graph) = test_graph();

        let id_a = ObjectBuilder::character("Alice".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let id_b = ObjectBuilder::character("Bob".to_string())
            .add_to_graph(&graph)
            .unwrap();

        let snap1 = build_snapshot(&graph).unwrap();
        let pos_a = snap1.nodes.iter().find(|n| n.id == id_a).unwrap().position;
        let pos_b = snap1.nodes.iter().find(|n| n.id == id_b).unwrap().position;
        graph
            .save_layout(&[(id_a, pos_a.x, pos_a.y), (id_b, pos_b.x, pos_b.y)])
            .unwrap();

        // Add another character — same type, no new type in legend.
        let id_c = ObjectBuilder::character("Carol".to_string())
            .add_to_graph(&graph)
            .unwrap();
        // Carol needs a saved position so all_saved stays true on next build.
        // (We give her Alice's position; spatial index handles them as distinct entries.)
        graph
            .save_layout(&[
                (id_a, pos_a.x, pos_a.y),
                (id_b, pos_b.x, pos_b.y),
                (id_c, 10.0, 10.0),
            ])
            .unwrap();

        let snap2 = build_snapshot_incremental(&graph, &snap1).unwrap();

        // Legend must still contain exactly the same type(s).
        assert_eq!(
            snap1.legend_types, snap2.legend_types,
            "legend must be identical when no type change"
        );
        // But count for that type should have increased.
        let char_type = snap1.legend_types[0].as_str();
        assert_eq!(snap2.type_counts[char_type], 3);
    }

    #[test]
    fn new_connected_node_relaxes_near_saved_neighbour_without_moving_it() {
        let (_dir, graph) = test_graph();
        let anchor = ObjectBuilder::character("Anchor".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let distant = ObjectBuilder::character("Distant".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .save_layout(&[(anchor, 500.0, 0.0), (distant, -500.0, 0.0)])
            .unwrap();
        let before = build_snapshot(&graph).unwrap();

        let newcomer = ObjectBuilder::character("Newcomer".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .connect_objects(newcomer, anchor, EdgeType::new("knows"))
            .unwrap();
        let after = build_snapshot_incremental(&graph, &before).unwrap();

        let anchor_position = after.nodes[after.id_to_idx[&anchor]].position;
        let distant_position = after.nodes[after.id_to_idx[&distant]].position;
        let newcomer_position = after.nodes[after.id_to_idx[&newcomer]].position;
        assert_eq!(anchor_position, Vec2::new(500.0, 0.0));
        assert_eq!(distant_position, Vec2::new(-500.0, 0.0));
        assert!(
            (newcomer_position - anchor_position).length()
                < (newcomer_position - distant_position).length()
        );
    }

    #[test]
    fn isolated_new_node_is_seeded_outside_saved_extent() {
        let (_dir, graph) = test_graph();
        let anchor = ObjectBuilder::character("Anchor".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph.save_layout(&[(anchor, 0.0, 0.0)]).unwrap();
        let before = build_snapshot(&graph).unwrap();

        let isolated = ObjectBuilder::character("Isolated".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let after = build_snapshot_incremental(&graph, &before).unwrap();
        let anchor_position = after.nodes[after.id_to_idx[&anchor]].position;
        let isolated_position = after.nodes[after.id_to_idx[&isolated]].position;

        assert_eq!(anchor_position, Vec2::ZERO);
        assert!((isolated_position - anchor_position).length() >= 100.0);
    }

    #[test]
    fn extreme_finite_saved_position_keeps_snapshot_finite() {
        let (_dir, graph) = test_graph();
        let anchor = ObjectBuilder::character("Extreme anchor".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph.save_layout(&[(anchor, f32::MAX, 0.0)]).unwrap();
        let newcomer = ObjectBuilder::character("Newcomer".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .connect_objects(newcomer, anchor, EdgeType::new("knows"))
            .unwrap();

        let snapshot = build_snapshot(&graph).unwrap();

        assert_eq!(
            snapshot.nodes[snapshot.id_to_idx[&anchor]].position,
            Vec2::new(f32::MAX, 0.0)
        );
        assert!(snapshot.nodes.iter().all(|node| node.position.is_finite()));
    }
}
