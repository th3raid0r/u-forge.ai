//! Route in canvas pixels, after resolving the active set of directed links.
use super::{AVATAR_CORNER, BADGE_OFFSET, BADGE_PADDING, layout, scene::IconSizes};
use glam::Vec2;
use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, SQRT_2, TAU};
use u_forge_core::graph::viewpoint::Availability;

#[derive(Debug, Clone)]
pub(super) struct Arrow {
    pub edge_type: String,
    pub from: Vec2,
    pub controls: Option<[Vec2; 2]>,
    pub to: Vec2,
    pub item: bool,
    pub emphasis: Availability,
}

impl Arrow {
    /// Position and tangent on the actual shaft, for ticks and label clearance.
    pub fn sample(&self, t: f32) -> (Vec2, Vec2) {
        let Some([a, b]) = self.controls else {
            return (self.from.lerp(self.to, t), self.to - self.from);
        };
        let mid = a.lerp(b, t);
        let left = self.from.lerp(a, t).lerp(mid, t);
        let right = mid.lerp(b.lerp(self.to, t), t);
        (left.lerp(right, t), right - left)
    }

    pub fn marker_radius(&self) -> f32 {
        if self.controls.is_some() {
            super::ANCHOR_RADIUS
        } else {
            super::ANCHOR_RADIUS.min(self.from.distance(self.to) * 0.28)
        }
    }

    pub fn head(&self) -> [Vec2; 2] {
        let tangent = self.to - self.controls.map_or(self.from, |[_, b]| b);
        let length = if self.controls.is_some() {
            8.
        } else {
            8_f32.min(tangent.length() * 0.45)
        };
        let back = tangent.normalize_or_zero() * length;
        let wing = back.perp() * 0.5;
        [self.to - back + wing, self.to - back - wing]
    }
}

#[derive(Clone, Copy)]
struct Link<'a> {
    edge_type: &'a str,
    source: usize,
    target: usize,
    item: bool,
    emphasis: Availability,
}

/// Last intersection of the outward unit ray with the portrait or badge.
/// Expand both outlines by `padding` to clear a circular source marker.
fn portrait_exit(radius: f32, axis: Vec2, padding: f32) -> f32 {
    let circle_exit = |ray: Vec2, center: Vec2, r: f32| {
        let across = ray.perp_dot(center);
        let chord = (r + padding).powi(2) - across * across;
        if chord < 0. {
            0.
        } else {
            ray.dot(center) + chord.sqrt()
        }
    };
    // Fold the rounded square into one quadrant. If the ray misses the
    // flat part of the side, it leaves through the circular corner.
    let ray = axis.abs();
    let corner = radius * AVATAR_CORNER;
    let inner = radius - corner;
    let side = (radius + padding) / ray.max_element();
    let portrait = if side * ray.min_element() <= inner {
        side
    } else {
        circle_exit(ray, Vec2::splat(inner), corner)
    };
    let badge = circle_exit(
        axis,
        Vec2::splat(radius * BADGE_OFFSET),
        radius * (0.5 + BADGE_PADDING),
    );
    portrait.max(badge)
}

impl Link<'_> {
    fn pair(self) -> (usize, usize) {
        (self.source.min(self.target), self.source.max(self.target))
    }

    fn route_loop(self, sizes: &IconSizes, turn: Vec2) -> Arrow {
        let center = sizes
            .viewport
            .world_to_screen(sizes.snapshot.nodes[self.source].position);
        let radius = sizes.radius(self.source);
        let end = radius * super::RING_SCALE + 2.;
        let reach = end + 22.;
        Arrow {
            edge_type: self.edge_type.to_owned(),
            from: if self.item {
                center + turn.rotate(Vec2::new(0.8, -0.6)) * radius * SQRT_2
            } else {
                center
            },
            to: center + turn.rotate(Vec2::new(-0.8, -0.6)) * end,
            controls: Some([
                center + turn.rotate(Vec2::new(reach, -1.6 * reach)),
                center + turn.rotate(Vec2::new(-reach, -1.6 * reach)),
            ]),
            item: self.item,
            emphasis: self.emphasis,
        }
    }

    fn route(
        self,
        sizes: &IconSizes,
        lane: usize,
        siblings: usize,
        multiple: bool,
        layout: layout::Layout,
        has_avatar: &impl Fn(usize) -> bool,
    ) -> Arrow {
        let center = |i: usize| {
            sizes
                .viewport
                .world_to_screen(sizes.snapshot.nodes[i].position)
        };
        let source = center(self.source);
        let target = center(self.target);
        // The icon box (including a portrait) fits inside this circle. Keep
        // heads outside the selection ring even as the selection changes.
        let source_radius = sizes.radius(self.source);
        let target_radius = sizes.radius(self.target);
        let start = source_radius * SQRT_2;
        let end = target_radius * super::RING_SCALE + 2.;
        let lane = lane as f32;
        let mut arrow = Arrow {
            edge_type: self.edge_type.to_owned(),
            from: source,
            controls: None,
            to: target,
            item: self.item,
            emphasis: self.emphasis,
        };
        let delta = target - source;
        let axis = delta.normalize_or_zero();
        if !multiple {
            if layout.name == layout::HIERARCHY.name
                && sizes
                    .snapshot
                    .spans_hierarchy_siblings(self.source, self.target)
            {
                // Bow into the space between levels, scaling with the row.
                // Aim the tip away from an adjacent sibling's straight arrow.
                let bend = axis.perp() * (60. * sizes.viewport.zoom());
                let along = axis * (32. * sizes.viewport.zoom());
                if self.item {
                    arrow.from += (along + bend).normalize() * start;
                }
                arrow.to += (bend - along).normalize() * end;
                arrow.controls = Some([arrow.from + along + bend, arrow.to - along + bend]);
                return arrow;
            }

            // Clip against the facing sides of the two portraits, not
            // their inscribed circles. The badge is not centered.
            let source_avatar = has_avatar(self.source);
            let source_extent = if source_avatar {
                portrait_exit(source_radius, axis, 0.)
            } else {
                source_radius
            };
            let target_extent = if has_avatar(self.target) {
                portrait_exit(target_radius, -axis, 0.)
            } else {
                target_radius
            };
            let distance = delta.length();
            let gap = (distance - source_extent - target_extent).max(0.);
            let inset = gap * 0.1;
            let clip = end.min(target_extent + inset).min(distance);
            arrow.to -= axis * clip;
            if self.item {
                let mut marker = start.min(source_extent + inset);
                if source_avatar {
                    // Leave the hollow marker outside the portrait when
                    // possible, reserving most of a short gap for the head.
                    let padding = super::ANCHOR_RADIUS.min(gap * 0.25);
                    marker = marker.max(portrait_exit(source_radius, axis, padding));
                }
                arrow.from += axis * marker.min(distance - clip);
            }
            return arrow;
        }
        if self.item {
            arrow.from += axis * start;
        }

        // Using the directed normal puts reciprocal lanes on opposite sides.
        // Fan out the tips too: parallel arcs ending at one point hide heads.
        let normal = axis.perp();
        let angle = (lane + 1.) * (1.24 / siblings as f32).min(0.52);
        let (sin, cos) = angle.sin_cos();
        arrow.to += (normal * sin - axis * cos) * end;
        let along = axis * (delta.length() * 0.28);
        let rise = normal * ((lane + 1.) * 17. + start * 0.4);
        arrow.controls = Some([arrow.from + along + rise, arrow.to - along + rise]);
        arrow
    }
}

/// Rotate the upward loop into the widest gap between incident lanes.
fn loop_turn(angles: &mut [f32]) -> Vec2 {
    if angles.is_empty() {
        return Vec2::X;
    }
    angles.sort_unstable_by(f32::total_cmp);
    let mut previous = angles[angles.len() - 1] - TAU;
    let mut widest = 0.;
    let mut middle = 0.;
    for &angle in angles.iter() {
        if angle - previous > widest {
            widest = angle - previous;
            middle = (previous + angle) * 0.5;
        }
        previous = angle;
    }
    Vec2::from_angle(middle + FRAC_PI_2)
}

pub(super) fn route(
    sizes: &IconSizes,
    layout: layout::Layout,
    visible: &[bool],
    has_avatar: impl Fn(usize) -> bool,
) -> Vec<Arrow> {
    let snap = sizes.snapshot;
    let mut links = Vec::new();
    let mut add = |source: usize, target: usize, edge_type, emphasis, item| {
        if visible[source] || visible[target] {
            links.push(Link {
                edge_type,
                source,
                target,
                emphasis,
                item,
            });
        }
    };
    // The lens supplies cues, not an independent set of arrows. Use the full
    // directed key: speech is not evidence that the underlying row is visible.
    for edge in &snap.edges {
        let (a, b) = (edge.source_idx, edge.target_idx);
        if !visible[a] && !visible[b] {
            continue;
        }
        let emphasis = if let Some(view) = sizes.lens {
            let key = u_forge_core::EdgeKey::plain(
                snap.nodes[a].id,
                snap.nodes[b].id,
                u_forge_core::EdgeType::new(&edge.edge_type),
            );
            let Some(link) = view.links.get(&key) else {
                continue;
            };
            link.cue.row.availability
        } else {
            Availability::Background
        };
        add(a, b, edge.edge_type.as_str(), emphasis, false);
    }
    for key in &snap.item_links {
        let emphasis = if let Some(view) = sizes.lens {
            let Some(link) = view.links.get(key) else {
                continue;
            };
            link.cue.row.availability
        } else {
            Availability::Background
        };
        add(
            snap.id_to_idx[&key.from],
            snap.id_to_idx[&key.to],
            key.edge_type.as_str(),
            emphasis,
            true,
        );
    }
    // Keep the item path nearest its marker and break cue ties by type
    // so parallel captions keep their lanes across snapshot refreshes.
    links.sort_unstable_by_key(|l| {
        (
            l.source == l.target,
            l.pair(),
            l.source,
            !l.item,
            l.emphasis,
            l.edge_type,
        )
    });
    let (lanes, loops) = links.split_at(links.partition_point(|l| l.source != l.target));
    // Only collect angles for icons that need a loop. Use actual incoming
    // tips and departure tangents, not just the line between icon centers.
    let mut occupied = HashMap::new();
    for link in loops {
        occupied.entry(link.source).or_insert_with(Vec::new);
    }
    let mut arrows = Vec::with_capacity(links.len());
    for pair in lanes.chunk_by(|a, b| a.pair() == b.pair()) {
        for direction in pair.chunk_by(|a, b| a.source == b.source) {
            for (lane, link) in direction.iter().enumerate() {
                let arrow = link.route(
                    sizes,
                    lane,
                    direction.len(),
                    pair.len() > 1,
                    layout,
                    &has_avatar,
                );
                if !occupied.is_empty() {
                    if let Some(angles) = occupied.get_mut(&link.source) {
                        angles.push(arrow.sample(0.).1.to_angle());
                    }
                    if let Some(angles) = occupied.get_mut(&link.target) {
                        let center = sizes
                            .viewport
                            .world_to_screen(snap.nodes[link.target].position);
                        angles.push((arrow.to - center).to_angle());
                    }
                }
                arrows.push(arrow);
            }
        }
    }
    for siblings in loops.chunk_by(|a, b| a.source == b.source) {
        let turn = loop_turn(occupied.get_mut(&siblings[0].source).unwrap());
        for (lane, link) in siblings.iter().enumerate() {
            let offset = Vec2::from_angle(TAU * lane as f32 / siblings.len() as f32);
            arrows.push(link.route_loop(sizes, turn.rotate(offset)));
        }
    }
    if sizes.lens.is_some() {
        arrows.sort_unstable_by_key(|e| e.emphasis);
    }
    arrows
}

#[cfg(test)]
mod tests {
    use super::*;
    use u_forge_core::{Edge, EdgeEdit, EdgeType, KnowledgeGraph, queue::CancellationToken};
    use u_forge_graph_view::{Viewport, build_snapshot, viewpoint::Viewpoint};

    #[test]
    fn parallel_anchors_reciprocal_single_and_loop_follow_the_icons() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, c, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let mut snap = build_snapshot(&graph)?;
        let view = Viewpoint::read(&graph, b)?;
        let (i, j, k) = (snap.id_to_idx[&a], snap.id_to_idx[&b], snap.id_to_idx[&c]);
        for (position, zoom) in [(Vec2::new(180., 0.), 1.), (Vec2::new(-70., -95.), 2.)] {
            snap.move_node(j, position);
            let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(1000.), zoom)?;
            let source = viewport.world_to_screen(Vec2::ZERO);
            let target = viewport.world_to_screen(position);
            let axis = position.normalize();
            for lens in [None, Some(&view)] {
                for by_connections in [false, true] {
                    let sizes = IconSizes {
                        snapshot: &snap,
                        viewport: &viewport,
                        lens,
                        by_connections,
                    };
                    let arrows = route(&sizes, layout::CUSTOM, &[true; 4], |_| false);
                    assert_eq!(arrows.len(), 5);
                    let forward: Vec<_> = arrows.iter().filter(|e| e.item).collect();
                    assert_eq!(forward.len(), 2);
                    for edge in &forward {
                        let marker = source + axis * sizes.radius(i) * SQRT_2;
                        assert!(edge.from.distance(marker) < 0.001);
                        assert!((edge.sample(0.5).0 - source).dot(axis.perp()) > 0.);
                        assert!(
                            edge.to.distance(target) > sizes.radius(j) * super::super::RING_SCALE
                        );
                        assert!(edge.sample(1.).1.dot(target - edge.to) > 0.);
                    }
                    assert!(forward[0].to.distance(forward[1].to) > 7.);
                    assert!(forward[0].sample(0.5).0.distance(forward[1].sample(0.5).0) > 10.);
                    let back = arrows.iter().find(|e| e.from == target).unwrap();
                    assert!((back.sample(0.5).0 - source).dot(axis.perp()) < 0.);
                    assert!(back.sample(1.).1.dot(source - back.to) > 0.);
                    let straight: Vec<_> = arrows.iter().filter(|e| e.controls.is_none()).collect();
                    assert_eq!(straight.len(), 1);
                    assert_eq!(straight[0].from, source);
                    assert!(
                        straight[0]
                            .to
                            .distance(viewport.world_to_screen(snap.nodes[k].position))
                            < sizes.radius(k) * 2.
                    );
                    let looped = arrows
                        .iter()
                        .find(|e| e.from == source && e.controls.is_some())
                        .unwrap();
                    assert!(looped.sample(0.5).0.distance(source) > sizes.radius(i) * 2.);
                    assert!(looped.sample(1.).1.dot(source - looped.to) > 0.);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn loop_tip_stays_apart_from_incoming_lane_during_drag() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, ..] = super::super::viewpoint_fixture::connections(&graph)?;
        let mut snap = build_snapshot(&graph)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(600.), 1.)?;
        let source = viewport.world_to_screen(snap.nodes[snap.id_to_idx[&a]].position);
        let mut distances = Vec::new();
        for x in [-71., -72.] {
            let position = Vec2::new(x, -165.);
            snap.move_node(snap.id_to_idx[&b], position);
            let sizes = IconSizes {
                snapshot: &snap,
                viewport: &viewport,
                lens: None,
                by_connections: true,
            };
            let arrows = route(&sizes, layout::CUSTOM, &[true; 4], |_| false);
            let looped = arrows
                .iter()
                .find(|e| e.from == source && e.controls.is_some())
                .unwrap();
            let back = arrows
                .iter()
                .find(|e| e.from == viewport.world_to_screen(position))
                .unwrap();
            distances.push(looped.to.distance(back.to));
        }
        assert!(
            distances.iter().all(|&d| d > 16.),
            "tip distances: {distances:?}"
        );
        Ok(())
    }

    #[test]
    fn hierarchy_cross_link_clears_the_middle_crew_and_has_its_own_tip() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let add = |kind: &str, name: &str| {
            u_forge_core::ObjectBuilder::custom(kind.into(), name.into()).add_to_graph(&graph)
        };
        let captain = add("actor", "Captain Mara")?;
        let mut crews = [
            add("crew", "Breakwater Watch")?,
            add("crew", "Dusk Watch")?,
            add("crew", "Dawn Watch")?,
        ];
        // Hierarchy orders the captain's branches by stable ID.
        crews.sort_by_key(|id| id.0);
        let [a, b, c] = crews;
        for crew in crews {
            graph.connect_objects_str(captain, crew, "directs")?;
        }
        graph.connect_objects_str(a, c, "supplies")?;
        graph.connect_objects_str(b, c, "relieves")?;
        let mut snap = build_snapshot(&graph)?;
        snap.arrange_hierarchy();
        let points: Vec<_> = snap.nodes.iter().map(|n| n.position).collect();
        let size = Vec2::new(880., 600.);
        let viewport = Viewport::fit_points(&points, size, layout::HIERARCHY.fit_padding(size))?;
        let sizes = IconSizes {
            snapshot: &snap,
            viewport: &viewport,
            lens: None,
            by_connections: true,
        };
        let [left, middle, right] =
            crews.map(|id| viewport.world_to_screen(points[snap.id_to_idx[&id]]));
        assert_eq!(left.y, middle.y);
        assert_eq!(middle.y, right.y);
        let custom = route(&sizes, layout::CUSTOM, &[true; 4], |_| false);
        assert!(custom.iter().all(|e| e.controls.is_none()));
        let arrows = route(&sizes, layout::HIERARCHY, &[true; 4], |_| false);
        let supplies = arrows.iter().find(|e| e.edge_type == "supplies").unwrap();
        let relieves = arrows.iter().find(|e| e.edge_type == "relieves").unwrap();
        assert_eq!(supplies.from, left);
        assert_eq!(relieves.from, middle);
        let target_ring = sizes.radius(snap.id_to_idx[&c]) * super::super::RING_SCALE;
        for edge in [supplies, relieves] {
            assert!((edge.to.distance(right) - target_ring).abs() < 3.);
        }
        let clearance = (0..=100)
            .map(|step| supplies.sample(step as f32 / 100.).0.distance(middle))
            .fold(f32::INFINITY, f32::min);
        let tips = supplies.to.distance(relieves.to);
        assert!(
            clearance > sizes.radius(snap.id_to_idx[&b]) && tips > 8.,
            "shaft to middle: {clearance}px; tip separation: {tips}px"
        );
        Ok(())
    }

    #[test]
    fn short_straight_head_clears_the_painted_marker() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, ..] = super::super::viewpoint_fixture::seed(&graph)?;
        let mut snap = build_snapshot(&graph)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(400.), 1.)?;
        let mut clearances = Vec::new();
        for gap in [30., 32.] {
            snap.move_node(snap.id_to_idx[&b], Vec2::X * gap);
            let sizes = IconSizes {
                snapshot: &snap,
                viewport: &viewport,
                lens: None,
                by_connections: false,
            };
            let arrows = route(&sizes, layout::CUSTOM, &[true; 5], |_| false);
            let arrow = arrows.iter().find(|edge| edge.item).unwrap();
            assert!(arrow.controls.is_none());
            let clearance = arrow.to.x - arrow.from.x - arrow.marker_radius();
            clearances.push(clearance);
            assert!(arrow.marker_radius() >= 2.);
            assert!(arrow.from.x >= viewport.size().x * 0.5 + sizes.radius(snap.id_to_idx[&a]));
            assert!(arrow.to.x <= viewport.size().x * 0.5 + gap - sizes.radius(snap.id_to_idx[&b]));
            for wing in arrow.head() {
                assert!(wing.x > arrow.from.x + arrow.marker_radius());
                assert!(wing.x < arrow.to.x - 3.);
            }
            assert_eq!(arrow.from.y, arrow.to.y);
            assert_eq!(snap.nodes[snap.id_to_idx[&a]].position, Vec2::ZERO);
        }
        assert!(
            clearances.iter().all(|&px| px >= 4.),
            "tip clearances: {clearances:?}"
        );
        Ok(())
    }

    #[test]
    fn only_the_item_path_starts_at_the_marker() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let [a, b, ..] = super::super::viewpoint_fixture::seed(&graph)?;
        for (from, to) in [(a, b), (b, a)] {
            let mut patch = graph.begin_patch(a)?;
            patch.edges.push(EdgeEdit::Put(
                Edge::new(from, to, EdgeType::new("stance_toward"))
                    .with_metadata("stance".into(), "respect".into()),
            ));
            graph.commit_edit(&patch, &CancellationToken::new())?;
        }
        let snap = build_snapshot(&graph)?;
        let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(600.), 1.)?;
        let sizes = IconSizes {
            snapshot: &snap,
            viewport: &viewport,
            lens: None,
            by_connections: true,
        };
        let mut visible = vec![false; snap.nodes.len()];
        visible[snap.id_to_idx[&a]] = true;
        let arrows = route(&sizes, layout::CUSTOM, &visible, |_| false);
        assert_eq!(arrows.len(), 3);
        let source = viewport.world_to_screen(Vec2::ZERO);
        let target = viewport.world_to_screen(snap.nodes[snap.id_to_idx[&b]].position);
        let normal = (target - source).normalize().perp();
        let side = |e: &Arrow| (e.sample(0.5).0 - source).dot(normal);
        let item = arrows.iter().find(|e| e.item).unwrap();
        let plain = arrows.iter().find(|e| e.from == source).unwrap();
        let back = arrows.iter().find(|e| e.from == target).unwrap();
        assert_eq!(item.edge_type, "shared_with");
        assert_eq!(plain.edge_type, "stance_toward");
        assert_eq!(back.edge_type, "stance_toward");
        assert!(item.from.distance(source) > sizes.radius(snap.id_to_idx[&a]));
        assert!(side(back) < 0. && side(item) > 0. && side(plain) > side(item) + 10.);
        assert_eq!(graph.begin_patch(a)?.original().unwrap().edges().len(), 3);
        Ok(())
    }
}
