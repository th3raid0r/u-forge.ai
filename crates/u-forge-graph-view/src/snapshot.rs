use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, ensure};
use glam::{DVec2, Vec2};
use rstar::RTree;
use serde_json::Value as JsonValue;
use u_forge_core::{KnowledgeGraph, ObjectId};

use crate::layout::force_directed_layout_with_fixed;

mod hierarchy;

const NEIGHBOUR_OFFSET: f32 = 60.0;

/// Index by stable object ID rather than node order across snapshot rebuilds.
pub type NodeEntry = rstar::primitives::GeomWithData<[f32; 2], ObjectId>;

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
    /// Incident relationships by node index, including item links. Independent
    /// of layout springs, viewport culling and level of detail.
    pub connections: Vec<usize>,
    /// Enabled arrows lost to a filtered-out endpoint, by displayed node index.
    /// Separate from the visible degree used for icon sizing.
    pub hidden_connections: Vec<usize>,
    /// Item relationships are display-only, not owner-to-owner layout springs.
    pub item_links: Vec<u_forge_core::EdgeKey>,
    pub spatial_index: RTree<NodeEntry>,
    /// Unique node `object_type` values, sorted case-insensitively. Precomputed
    /// at snapshot build time so renderers can draw the color legend without
    /// iterating `nodes` every paint frame.
    pub legend_types: Vec<String>,
    /// Sorted relationship labels in use, including display-only item links.
    pub edge_types: Vec<String>,
    markers: HashMap<String, crate::TypeMarker>,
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
    /// Only positions actually persisted to the world, never generated geometry.
    saved_positions: HashMap<ObjectId, (f32, f32)>,
    /// Unsaved arrivals whose full-graph seed has never been displayed.
    pending_placement: HashSet<ObjectId>,
}

/// Cooling state for a live display snapshot. Gesture and visibility changes
/// wake it; idle canvases need no frames.
#[derive(Default)]
pub struct ForceMotion {
    remaining: u32,
}

impl ForceMotion {
    pub fn wake(&mut self) {
        self.remaining = 150;
    }

    /// Advance only the visible nodes and plain edges. Report whether to
    /// schedule another frame, keeping hit testing in sync with every step.
    pub fn advance(&mut self, view: &mut GraphSnapshot, pinned: impl Fn(ObjectId) -> bool) -> bool {
        if self.remaining == 0 {
            return false;
        }
        let fixed: Vec<_> = view.nodes.iter().map(|n| pinned(n.id)).collect();
        let heat = (f64::from(self.remaining) / 60.).min(1.);
        if !crate::layout::advance(&mut view.nodes, &view.edges, &fixed, heat) {
            self.remaining = 0;
            return false;
        }
        view.spatial_index = build_spatial_index(&view.nodes);
        self.remaining -= 1;
        self.remaining > 0
    }
}

/// Project each enabled arrow once, after combining all node filters. Item
/// selectors distinguish arrows but their owners determine visibility.
struct VisibleEndpoints {
    indices: HashMap<ObjectId, usize>,
    hidden_connections: Vec<usize>,
}

impl VisibleEndpoints {
    fn project(&mut self, from: ObjectId, to: ObjectId) -> Option<(usize, usize)> {
        match (self.indices.get(&from), self.indices.get(&to)) {
            (Some(&a), Some(&b)) => Some((a, b)),
            (Some(&i), None) | (None, Some(&i)) => {
                self.hidden_connections[i] += 1;
                None
            }
            (None, None) => None,
        }
    }
}

impl GraphSnapshot {
    /// A draft or stale search hit may not yet have a row in this snapshot.
    pub fn type_marker(&self, kind: &str) -> crate::TypeMarker {
        self.markers
            .get(kind)
            .copied()
            .unwrap_or(crate::TypeMarker::UNKNOWN)
    }

    fn visible_layout(
        &self,
        visible: impl Fn(&NodeView) -> bool,
        hidden_edges: &HashSet<String>,
    ) -> (Vec<NodeView>, Vec<EdgeView>, VisibleEndpoints) {
        let nodes: Vec<_> = self.nodes.iter().filter(|n| visible(n)).cloned().collect();
        let mut endpoints = VisibleEndpoints {
            indices: nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect(),
            hidden_connections: vec![0; nodes.len()],
        };
        let edges: Vec<_> = self
            .edges
            .iter()
            .filter(|e| !hidden_edges.contains(&e.edge_type))
            .filter_map(|e| {
                let (source_idx, target_idx) =
                    endpoints.project(self.nodes[e.source_idx].id, self.nodes[e.target_idx].id)?;
                Some(EdgeView {
                    source_idx,
                    target_idx,
                    ..e.clone()
                })
            })
            .collect();
        (nodes, edges, endpoints)
    }

    /// Derive a compact canvas without rearranging Custom positions. A filter
    /// change or a metadata patch doesn't introduce any new nodes.
    pub fn filtered(
        &self,
        visible: impl Fn(&NodeView) -> bool,
        hidden_edges: &HashSet<String>,
    ) -> Self {
        let (nodes, edges, mut endpoints) = self.visible_layout(visible, hidden_edges);
        let item_links: Vec<_> = self
            .item_links
            .iter()
            .filter(|key| {
                !hidden_edges.contains(key.edge_type.as_str())
                    && endpoints.project(key.from, key.to).is_some()
            })
            .cloned()
            .collect();
        let id_to_idx = endpoints.indices;
        let saved_positions = self
            .saved_positions
            .iter()
            .filter(|(id, _)| id_to_idx.contains_key(id))
            .map(|(&id, &point)| (id, point))
            .collect();
        let spatial_index = build_spatial_index(&nodes);
        let (connections, edge_types) = link_summary(&id_to_idx, &edges, &item_links);
        let (legend_types, type_counts) = build_legend(&nodes);
        Self {
            nodes,
            edges,
            item_links,
            spatial_index,
            connections,
            hidden_connections: endpoints.hidden_connections,
            edge_types,
            legend_types,
            type_counts,
            id_to_idx,
            saved_positions,
            pending_placement: HashSet::new(),
            // Never reassign a color or icon because another type was hidden.
            markers: self.markers.clone(),
            legend_icons: self.legend_icons.clone(),
        }
    }

    /// Retain Custom geometry across a filtered refresh. A node that arrived
    /// hidden can survive several rebuilds before its first placement.
    pub fn retain_custom_positions(&mut self, previous: &Self) {
        for index in 0..self.nodes.len() {
            let id = self.nodes[index].id;
            if self.saved_positions.contains_key(&id) {
                continue;
            }
            if let Some(&old) = previous.id_to_idx.get(&id)
                && !previous.pending_placement.contains(&id)
            {
                self.move_node(index, previous.nodes[old].position);
            } else {
                self.pending_placement.insert(id);
            }
        }
    }

    /// Place each arrival once, using the graph eligible at first reveal.
    pub fn place_pending_nodes(
        &mut self,
        visible: impl Fn(&NodeView) -> bool,
        hidden_edges: &HashSet<String>,
    ) {
        if !self
            .pending_placement
            .iter()
            .any(|id| visible(&self.nodes[self.id_to_idx[id]]))
        {
            return;
        }
        let (mut nodes, edges, _) = self.visible_layout(visible, hidden_edges);
        // Fix already displayed nodes for this placement only. Don't promote
        // generated positions to saved anchors in either snapshot.
        let fixed = nodes
            .iter()
            .filter(|n| !self.pending_placement.contains(&n.id))
            .map(|n| (n.id, n.position.into()))
            .collect();
        apply_saved_and_layout_new_nodes(&mut nodes, &edges, &fixed);
        for node in nodes {
            if !self.pending_placement.contains(&node.id) {
                continue;
            }
            // A filtered seed can reuse a hidden node's centre. Reserve retained
            // positions and earlier placements only after the visible layout;
            // pending nodes still have provisional, unfiltered coordinates.
            let mut position = node.position;
            // Step toward zero even at coordinates too large for a 60-unit step.
            let step = NEIGHBOUR_OFFSET
                .max(position.y.abs() * f32::EPSILON)
                .copysign(position.y);
            while self
                .spatial_index
                .locate_within_distance(position.to_array(), 1.)
                .any(|entry| !self.pending_placement.contains(&entry.data))
            {
                position.y -= step;
            }
            self.move_node(self.id_to_idx[&node.id], position);
            self.pending_placement.remove(&node.id);
        }
    }

    /// Commit a successful drag or Save All back to the unfiltered snapshot.
    pub fn record_saved_positions(&mut self, positions: &[(ObjectId, f32, f32)]) {
        for &(id, x, y) in positions {
            if let Some(&index) = self.id_to_idx.get(&id) {
                self.move_node(index, Vec2::new(x, y));
                self.pending_placement.remove(&id);
                self.saved_positions.insert(id, (x, y));
            }
        }
    }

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
        let envelope = AABB::from_corners(min.to_array(), max.to_array());
        self.spatial_index
            .locate_in_envelope(envelope)
            .filter_map(|entry| self.id_to_idx.get(&entry.data).copied())
            .collect()
    }

    /// Arrange a display snapshot clockwise from the top.
    pub fn arrange_circle(&mut self) {
        self.arrange_rings(false);
    }

    /// Group by visible incident arrows, including item links. Hidden
    /// connections count toward badges, not toward a node's rank.
    pub fn arrange_concentric(&mut self) {
        self.arrange_rings(true);
    }

    fn arrange_rings(&mut self, by_degree: bool) {
        // Sort indices, not rows: edge endpoints and per-node counts stay valid.
        let degree = |i: usize| if by_degree { self.connections[i] } else { 0 };
        let mut order: Vec<_> = (0..self.nodes.len()).collect();
        order.sort_unstable_by_key(|&i| (std::cmp::Reverse(degree(i)), self.nodes[i].id.0));
        let mut radius = 0.;
        for (level, ring) in order.chunk_by(|&a, &b| degree(a) == degree(b)).enumerate() {
            if level == 0 && ring.len() == 1 {
                self.nodes[ring[0]].position = Vec2::ZERO;
                continue;
            }
            // Allow more room along the rim for names than between rings:
            // widely spaced tiers can push a fitted cast below label zoom.
            let step = std::f32::consts::TAU / ring.len() as f32;
            let minimum = if level == 0 { 120. } else { radius + 112. };
            radius = (160. / step).max(minimum);
            // Stagger the first spoke, particularly for single-node rings.
            let start = level as f32 * std::f32::consts::FRAC_PI_4;
            for (index, &i) in ring.iter().enumerate() {
                let (sin, cos) = (start + index as f32 * step).sin_cos();
                self.nodes[i].position = Vec2::new(sin, -cos) * radius;
            }
        }
        self.spatial_index = build_spatial_index(&self.nodes);
    }

    /// Fill a centered grid in stable ID order without reordering the rows
    /// referenced by edges and hidden-connection counts.
    pub fn arrange_grid(&mut self) {
        let count = self.nodes.len();
        if count == 0 {
            return;
        }
        let columns = (count - 1).isqrt() + 1;
        let rows = count.div_ceil(columns);
        let center = Vec2::new((columns - 1) as f32, (rows - 1) as f32) * 0.5;
        let mut cells: Vec<_> = self.nodes.iter_mut().collect();
        cells.sort_unstable_by_key(|node| node.id.0);
        for (index, node) in cells.into_iter().enumerate() {
            let cell = Vec2::new((index % columns) as f32, (index / columns) as f32);
            node.position = (cell - center) * 160.;
        }
        self.spatial_index = build_spatial_index(&self.nodes);
    }

    /// Move one node without invalidating hit tests or bulk-loading the tree.
    pub fn move_node(&mut self, index: usize, position: Vec2) {
        let node = &mut self.nodes[index];
        if !position.is_finite() || node.position == position {
            return;
        }
        self.spatial_index
            .remove(&NodeEntry::new(node.position.to_array(), node.id));
        node.position = position;
        self.spatial_index
            .insert(NodeEntry::new(position.to_array(), node.id));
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
    /// half-extent `half_size(index)` in each axis) contains `world_pos`.
    ///
    /// Keep the whole icon box clickable, including gaps in the silhouette.
    pub fn node_at_point_aabb(
        &self,
        world_pos: Vec2,
        max_half_size: f32,
        half_size: impl Fn(usize) -> f32,
    ) -> Option<usize> {
        self.nodes_in_viewport(
            world_pos - Vec2::splat(max_half_size),
            world_pos + Vec2::splat(max_half_size),
        )
        .into_iter()
        .filter_map(|idx| {
            let delta = (self.nodes[idx].position - world_pos).abs();
            let extent = half_size(idx);
            if delta.x <= extent && delta.y <= extent {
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
            .map(|n| NodeEntry::new(n.position.to_array(), n.id))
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
    // GM display needs both kinds of link even without narrative rules.
    // Leave classification to Viewpoint so invalid worlds remain repairable.
    let u_forge_core::CanvasRows {
        objects,
        edges: raw_edges,
        positions: saved_positions,
    } = graph.display_rows()?;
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
    let (connections, edge_types) = link_summary(&id_to_idx, &edges, &item_links);
    let markers = crate::palette::markers(
        &legend_types,
        icons
            .values()
            .flatten()
            .filter(|icon| icon.filled)
            .map(|icon| icon.points.as_slice()),
    );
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
        hidden_connections: vec![0; nodes.len()],
        nodes,
        edges,
        item_links,
        connections,
        spatial_index,
        legend_types,
        edge_types,
        saved_positions,
        pending_placement: HashSet::new(),
        markers,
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
    (sorted_types(type_counts.keys().cloned()), type_counts)
}

fn arrows<'a>(
    indices: &'a HashMap<ObjectId, usize>,
    edges: &'a [EdgeView],
    items: &'a [u_forge_core::EdgeKey],
) -> impl Iterator<Item = (usize, usize, &'a str)> {
    let ordinary = edges
        .iter()
        .map(|e| (e.source_idx, e.target_idx, e.edge_type.as_str()));
    let anchored = items
        .iter()
        .map(|k| (indices[&k.from], indices[&k.to], k.edge_type.as_str()));
    ordinary.chain(anchored)
}

fn link_summary(
    indices: &HashMap<ObjectId, usize>,
    edges: &[EdgeView],
    items: &[u_forge_core::EdgeKey],
) -> (Vec<usize>, Vec<String>) {
    let mut counts = vec![0; indices.len()];
    let mut types = HashSet::new();
    for (from, to, kind) in arrows(indices, edges, items) {
        types.insert(kind);
        counts[from] += 1;
        if from != to {
            counts[to] += 1;
        }
    }
    (counts, sorted_types(types.into_iter().map(str::to_owned)))
}

fn sorted_types(types: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut types: Vec<_> = types.into_iter().collect();
    types.sort_by_cached_key(|a| (a.to_lowercase(), a.clone()));
    types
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
    fn retraced_details_stroke_and_starter_silhouettes_fill() -> Result<()> {
        let outline = NodeIcon::new(vec![[0, 0], [20, 0], [10, 10], [20, 0], [20, 20]]);
        assert!(!outline.filled);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology");
        let release = u_forge_core::schema::package::Release::read_snapshot(&std::fs::read(
            dir.join("schema.json"),
        )?)?;
        let schema = u_forge_core::SchemaIngestion::load_import_directory(&dir)?;
        for (label, object) in schema.object_types {
            let icon = NodeIcon::new(object.canvas_icon().unwrap());
            assert_eq!(icon.points, release.resolve_icon(&label).points);
            assert!(icon.filled, "{label}");
        }
        Ok(())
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

        let edge = &snap.edges[0];
        assert_eq!(snap.nodes[edge.source_idx].id, id_a);
        assert_eq!(snap.nodes[edge.target_idx].id, id_b);

        // Nodes should have non-zero positions (layout ran)
        let a_pos = snap.nodes[edge.source_idx].position;
        let b_pos = snap.nodes[edge.target_idx].position;
        assert_ne!(a_pos, b_pos, "connected nodes should not overlap");
    }

    #[test]
    fn force_follows_visible_springs_settles_and_wakes() -> Result<()> {
        let (_dir, graph) = test_graph();
        let add = |name: &str| ObjectBuilder::character(name.into()).add_to_graph(&graph);
        let captain = add("Captain Marn")?;
        let pilot = add("Tess")?;
        let guard = add("Reed")?;
        for id in [pilot, guard] {
            graph.connect_objects_str(captain, id, "hires")?;
        }
        graph.save_layout(&[(captain, 520., 0.), (pilot, 0., 0.), (guard, -200., 0.)])?;
        let mut view = build_snapshot(&graph)?;
        let position = |v: &GraphSnapshot, id| v.nodes[v.id_to_idx[&id]].position;
        let pinned = |id| id != pilot;
        let mut motion = ForceMotion::default();
        motion.wake();
        assert!(motion.advance(&mut view, pinned));
        let first = position(&view, pilot);
        assert!(first.x > 0.);
        assert_eq!(
            view.node_at_position(first, 1.),
            Some(view.id_to_idx[&pilot])
        );
        let settle = |motion: &mut ForceMotion, view: &mut GraphSnapshot| {
            assert!((0..200).any(|_| !motion.advance(view, pinned)));
        };
        settle(&mut motion, &mut view);
        let pulled = position(&view, pilot);
        assert!(pulled.x > 300.);
        assert_eq!(position(&view, captain).x, 520.);
        assert_eq!(position(&view, guard).x, -200.);

        for mut detached in [
            view.filtered(|_| true, &HashSet::from(["hires".into()])),
            view.filtered(|n| n.id != captain, &HashSet::new()),
        ] {
            assert!(!motion.advance(&mut detached, pinned));
            assert_eq!(position(&detached, pilot), pulled);
            motion.wake();
            settle(&mut motion, &mut detached);
            assert!(position(&detached, pilot).length() < 50.);
            assert_eq!(position(&detached, guard).x, -200.);
        }
        Ok(())
    }

    #[test]
    fn hierarchy_separates_chains_and_keeps_merging_sources_together() -> Result<()> {
        let (_dir, graph) = test_graph();
        let add = |name: &str| ObjectBuilder::character(name.into()).add_to_graph(&graph);
        let baron = add("Baron Kel")?;
        let spy = add("Ivo the Whisper")?;
        let courier = add("Linn")?;
        let crier = add("Old Finn")?;
        let baker = add("Mara")?;
        let miller = add("Rilla")?;
        for (from, to, kind) in [
            (baron, courier, "hires"),
            (spy, courier, "bribes"),
            (courier, crier, "informs"),
            (baker, miller, "owes"),
        ] {
            graph.connect_objects_str(from, to, kind)?;
        }
        let mut view = build_snapshot(&graph)?;
        view.arrange_hierarchy();
        let pos = |id| view.nodes[view.id_to_idx[&id]].position;
        assert_eq!(pos(baron).y, pos(spy).y);
        assert_ne!(pos(baron).x, pos(spy).x);
        assert!(pos(baron).y < pos(courier).y && pos(courier).y < pos(crier).y);
        assert!(pos(baker).y < pos(miller).y);
        for id in [baron, spy, courier, crier] {
            assert!(pos(id).x < pos(baker).x.min(pos(miller).x));
        }
        Ok(())
    }

    #[test]
    fn filtering_places_only_remaining_nodes_and_never_moves_saved_anchors() -> Result<()> {
        let (_dir, graph) = test_graph();
        let guild =
            ObjectBuilder::custom("faction".into(), "Ferrymen".into()).add_to_graph(&graph)?;
        let tide =
            ObjectBuilder::custom("omen".into(), "The Red Tide".into()).add_to_graph(&graph)?;
        graph.save_layout(&[(guild, 9000., 50.), (tide, 10., 5.)])?;
        let previous = build_snapshot(&graph)?;
        let visible = |node: &NodeView| node.id != guild;
        let mara = ObjectBuilder::character("Mara".into()).add_to_graph(&graph)?;
        graph.connect_objects(mara, guild, EdgeType::new("member_of"))?;
        let mut full = build_snapshot(&graph)?;
        full.retain_custom_positions(&previous);
        full.place_pending_nodes(visible, &HashSet::new());
        let view = full.filtered(visible, &HashSet::new());
        assert_eq!(view.legend_types, ["character", "omen"]);
        assert_eq!(view.connections, [0, 0]);
        assert!(view.edges.is_empty());
        assert_eq!(view.node_at_position(Vec2::new(9000., 50.), 1.), None);
        assert!(view.nodes[view.id_to_idx[&mara]].position.length() < 1000.);
        assert_eq!(
            view.nodes[view.id_to_idx[&tide]].position,
            Vec2::new(10., 5.)
        );
        assert_eq!(view.type_marker("omen"), full.type_marker("omen"));
        assert_eq!(full.edge_types, ["member_of"]);
        assert_eq!(full.edges.len(), 1);
        assert!(!graph.load_layout()?.contains_key(&mara));

        full.record_saved_positions(&[(mara, 82., -47.)]);
        let restored = full.filtered(|_| true, &HashSet::from(["member_of".to_owned()]));
        assert!(restored.edges.is_empty());
        assert_eq!(restored.connections, [0; 3]);
        for (id, x, y) in [(mara, 82., -47.), (guild, 9000., 50.)] {
            assert_eq!(
                restored.node_at_position(Vec2::new(x, y), 0.),
                Some(restored.id_to_idx[&id])
            );
        }
        Ok(())
    }

    #[test]
    fn moving_one_overlapping_node_preserves_both_hit_targets() -> Result<()> {
        let (_dir, graph) = test_graph();
        for name in ["Alice", "Bob"] {
            ObjectBuilder::character(name.to_string()).add_to_graph(&graph)?;
        }
        let mut snap = build_snapshot(&graph)?;
        snap.move_node(0, Vec2::ZERO);
        snap.move_node(1, Vec2::ZERO);
        let moved = Vec2::new(-12.5, 20.0);
        snap.move_node(1, moved);

        assert_eq!(snap.spatial_index.size(), 2);
        assert_eq!(snap.node_at_position(Vec2::ZERO, 0.0), Some(0));
        let corner = moved + Vec2::splat(2.0);
        assert_eq!(snap.node_at_point_aabb(corner, 2.0, |_| 2.), Some(1));
        assert_eq!(snap.node_at_position(corner, 2.0), None);
        Ok(())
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

        let (a, b) = (Vec2::new(75.0, 25.0), Vec2::new(-75.0, -25.0));
        graph
            .save_layout(&[(id_a, a.x, a.y), (id_b, b.x, b.y)])
            .unwrap();
        let snap = build_snapshot(&graph).unwrap();
        assert_eq!(snap.nodes[snap.id_to_idx[&id_a]].position, a);
        assert_eq!(snap.nodes[snap.id_to_idx[&id_b]].position, b);
        assert_eq!(
            snap.nodes_in_viewport(a - Vec2::ONE, a + Vec2::ONE),
            [snap.id_to_idx[&id_a]]
        );
    }

    #[test]
    fn incremental_add_preserves_positions_and_updates_visible_nodes_and_legend() {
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
        assert_eq!(snap2.legend_types, snap1.legend_types);
        assert_eq!(snap2.type_counts["character"], 3);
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
