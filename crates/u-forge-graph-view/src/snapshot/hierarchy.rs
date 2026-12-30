use super::{GraphSnapshot, Vec2, arrows, build_spatial_index};
use std::cmp::Reverse;
use std::collections::VecDeque;

const COLUMN_STEP: f32 = 184.;

impl GraphSnapshot {
    /// In Hierarchy a horizontal link longer than one step spans other siblings.
    pub fn spans_hierarchy_siblings(&self, source: usize, target: usize) -> bool {
        let span = self.nodes[target].position - self.nodes[source].position;
        span.y == 0. && span.x.abs() > COLUMN_STEP
    }

    /// Arrange the displayed relationships without changing any arrow or row index.
    pub fn arrange_hierarchy(&mut self) {
        let count = self.nodes.len();
        let mut outgoing = vec![Vec::new(); count];
        let mut incoming = vec![Vec::new(); count];
        for (from, to, _) in arrows(&self.id_to_idx, &self.edges, &self.item_links) {
            if from != to {
                outgoing[from].push(to);
            }
        }
        // Count distinct branches, not the number of parallel arrows.
        for (from, targets) in outgoing.iter_mut().enumerate() {
            targets.sort_unstable_by_key(|&i| self.nodes[i].id.0);
            targets.dedup();
            for &to in targets.iter() {
                incoming[to].push(from);
            }
        }

        // Start from sources. If a cycle has no source, prefer a hub with
        // broad first and second levels, then break ties by stable object ID.
        let mut order: Vec<_> = (0..count).collect();
        order.sort_by_cached_key(|&i| {
            let next = outgoing[i]
                .iter()
                .map(|&j| outgoing[j].len())
                .sum::<usize>();
            (
                !incoming[i].is_empty(),
                Reverse(outgoing[i].len()),
                Reverse(next),
                self.nodes[i].id.0,
            )
        });
        let groups = components(&order, &outgoing, &incoming);
        let mut depths = vec![None; count];
        let mut left = 0.;
        for group in groups {
            let (rows, returns) = levels(&group, &outgoing, &incoming, &mut depths);
            let width = rows.iter().map(Vec::len).max().unwrap();
            for (depth, row) in rows.iter().enumerate() {
                let mut offset = left + (width - row.len()) as f32 * 0.5;
                // Leave a gap through the middle for long return arrows.
                // Filtering a cycle down to a single column would otherwise
                // draw the return path straight through intervening icons.
                if returns && depth > 0 && depth + 1 < rows.len() && row.len() % 2 == 1 {
                    offset += 0.5;
                }
                for (column, &i) in row.iter().enumerate() {
                    self.nodes[i].position =
                        Vec2::new((offset + column as f32) * COLUMN_STEP, depth as f32 * 112.);
                }
            }
            left += width as f32 + 0.5;
        }
        self.spatial_index = build_spatial_index(&self.nodes);
    }
}

/// Follow both directions so branches that converge share one drawing.
/// Keep seed priority within each group and put isolates after larger groups.
fn components(
    order: &[usize],
    outgoing: &[Vec<usize>],
    incoming: &[Vec<usize>],
) -> Vec<Vec<usize>> {
    let mut membership = vec![None::<usize>; order.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &start in order {
        if let Some(group) = membership[start] {
            groups[group].push(start);
            continue;
        }
        let group = groups.len();
        groups.push(vec![start]);
        membership[start] = Some(group);
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            for &j in outgoing[i].iter().chain(&incoming[i]) {
                if membership[j].is_none() {
                    membership[j] = Some(group);
                    stack.push(j);
                }
            }
        }
    }
    groups.sort_by_key(|g| Reverse(g.len()));
    groups
}

/// Breadth-first discovery keeps siblings together and visits a shared
/// descendant only once. A source may not reach every cycle in its group.
fn levels(
    group: &[usize],
    outgoing: &[Vec<usize>],
    incoming: &[Vec<usize>],
    depths: &mut [Option<usize>],
) -> (Vec<Vec<usize>>, bool) {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut returns = false;
    let mut queue = VecDeque::new();
    for &i in group {
        if incoming[i].is_empty() {
            depths[i] = Some(0);
            queue.push_back((i, 0));
        }
    }
    for &seed in group {
        if depths[seed].is_none() {
            depths[seed] = Some(0);
            queue.push_back((seed, 0));
        }
        while let Some((i, depth)) = queue.pop_front() {
            if rows.len() == depth {
                rows.push(Vec::new());
            }
            rows[depth].push(i);
            for &j in &outgoing[i] {
                if let Some(to) = depths[j] {
                    returns |= to + 1 < depth;
                } else {
                    depths[j] = Some(depth + 1);
                    queue.push_back((j, depth + 1));
                }
            }
        }
    }
    (rows, returns)
}
