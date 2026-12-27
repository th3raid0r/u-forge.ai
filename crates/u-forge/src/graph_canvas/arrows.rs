//! Route in canvas pixels, after resolving the active set of directed links.
use super::scene::IconSizes;
use glam::Vec2;
use std::f32::consts::SQRT_2;
use u_forge_core::graph::viewpoint::Availability;

#[derive(Debug, Clone)]
pub(super) struct Arrow {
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
struct Link {
    source: usize,
    target: usize,
    item: bool,
    emphasis: Availability,
}

impl Link {
    fn pair(self) -> (usize, usize) {
        (self.source.min(self.target), self.source.max(self.target))
    }

    fn route(self, sizes: &IconSizes, lane: usize, siblings: usize, multiple: bool) -> Arrow {
        let center = |i: usize| {
            sizes
                .viewport
                .world_to_screen(sizes.snapshot.nodes[i].position)
        };
        let source = center(self.source);
        let target = center(self.target);
        // The icon box (including a portrait) fits inside this circle. Keep
        // heads outside the selection ring even as the selection changes.
        let start = sizes.radius(self.source) * SQRT_2;
        let end = sizes.radius(self.target) * super::RING_SCALE + 2.;
        let lane = lane as f32;
        let mut arrow = Arrow {
            from: source,
            controls: None,
            to: target,
            item: self.item,
            emphasis: self.emphasis,
        };
        if self.source == self.target {
            // Return on the left, clear of the incoming lane from a
            // right-hand neighbor. Give sibling loops separate tips.
            let turn = Vec2::from_angle(std::f32::consts::TAU * lane / siblings as f32);
            let reach = end + 22.;
            if self.item {
                arrow.from += turn.rotate(Vec2::new(0.8, -0.6)) * start;
            }
            arrow.to += turn.rotate(Vec2::new(-0.8, -0.6)) * end;
            arrow.controls = Some([
                source + turn.rotate(Vec2::new(reach, -1.6 * reach)),
                source + turn.rotate(Vec2::new(-reach, -1.6 * reach)),
            ]);
            return arrow;
        }

        let delta = target - source;
        let axis = delta.normalize_or_zero();
        if !multiple {
            // Close icons can leave less room than the usual enclosing
            // circles. Spend at most 10% of the free gap on each inset,
            // leaving the rest for the marker, shaft and head.
            let distance = delta.length();
            let source_radius = sizes.radius(self.source);
            let target_radius = sizes.radius(self.target);
            let gap = (distance - source_radius - target_radius).max(0.);
            let inset = gap * 0.1;
            let clip = end.min(target_radius + inset).min(distance);
            arrow.to -= axis * clip;
            if self.item {
                arrow.from += axis * start.min(source_radius + inset).min(distance - clip);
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

pub(super) fn route(sizes: &IconSizes, visible: &[bool]) -> Vec<Arrow> {
    let snap = sizes.snapshot;
    let mut links = Vec::new();
    let mut add = |source: usize, target: usize, emphasis, item| {
        if visible[source] || visible[target] {
            links.push(Link {
                source,
                target,
                emphasis,
                item,
            });
        }
    };
    if let Some(view) = sizes.lens {
        for (key, link) in &view.links {
            if let (Some(&a), Some(&b)) =
                (snap.id_to_idx.get(&key.from), snap.id_to_idx.get(&key.to))
            {
                // Speech is not evidence that the underlying row is visible.
                add(a, b, link.cue.row.availability, key.is_anchored());
            }
        }
    } else {
        for edge in &snap.edges {
            add(
                edge.source_idx,
                edge.target_idx,
                Availability::Background,
                false,
            );
        }
        for key in &snap.item_links {
            add(
                snap.id_to_idx[&key.from],
                snap.id_to_idx[&key.to],
                Availability::Background,
                true,
            );
        }
    }
    // Keep the item path nearest its marker. Identical cues are interchangeable,
    // so the result is independent of Viewpoint's hash iteration order.
    links.sort_unstable_by_key(|l| (l.pair(), l.source, !l.item, l.emphasis));
    let mut arrows = Vec::with_capacity(links.len());
    for pair in links.chunk_by(|a, b| a.pair() == b.pair()) {
        for direction in pair.chunk_by(|a, b| a.source == b.source) {
            for (lane, link) in direction.iter().enumerate() {
                arrows.push(link.route(sizes, lane, direction.len(), pair.len() > 1));
            }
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
                    let arrows = route(&sizes, &[true; 4]);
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
                    assert!(looped.sample(0.5).0.y < source.y - sizes.radius(i) * 2.);
                    assert!(looped.sample(1.).1.dot(source - looped.to) > 0.);
                }
            }
        }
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
            let arrows = route(&sizes, &[true; 5]);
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
        let arrows = route(&sizes, &visible);
        assert_eq!(arrows.len(), 3);
        let source = viewport.world_to_screen(Vec2::ZERO);
        let target = viewport.world_to_screen(snap.nodes[snap.id_to_idx[&b]].position);
        let normal = (target - source).normalize().perp();
        let side = |e: &Arrow| (e.sample(0.5).0 - source).dot(normal);
        let item = arrows.iter().find(|e| e.item).unwrap();
        let plain = arrows.iter().find(|e| e.from == source).unwrap();
        let back = arrows.iter().find(|e| e.from == target).unwrap();
        assert!(item.from.distance(source) > sizes.radius(snap.id_to_idx[&a]));
        assert!(side(back) < 0. && side(item) > 0. && side(plain) > side(item) + 10.);
        assert_eq!(graph.begin_patch(a)?.original().unwrap().edges().len(), 3);
        Ok(())
    }
}
