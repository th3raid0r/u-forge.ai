use super::{GraphSnapshot, Vec2, build_spatial_index};
use std::cmp::Reverse;
use std::collections::VecDeque;

impl GraphSnapshot {
    /// Lay out each connected group independently. Only the traversal uses
    /// unique neighbours: parallel arrows, loops and item links stay intact.
    pub fn arrange_hierarchy(&mut self) {
        let count = self.nodes.len();
        let mut outgoing = vec![Vec::new(); count];
        let mut incoming = vec![Vec::new(); count];
        let arrows = self.edges.iter().map(|e| (e.source_idx, e.target_idx));
        let items = self
            .item_links
            .iter()
            .map(|k| (self.id_to_idx[&k.from], self.id_to_idx[&k.to]));
        for (from, to) in arrows.chain(items) {
            if from != to {
                outgoing[from].push(to);
            }
        }
        for (from, targets) in outgoing.iter_mut().enumerate() {
            targets.sort_unstable_by_key(|&i| self.nodes[i].id.0);
            targets.dedup();
            for &to in targets.iter() {
                incoming[to].push(from);
            }
        }

        // Find weak components first so merging branches share a drawing
        // and disconnected groups never interleave on a row.
        let mut seen = vec![false; count];
        let mut groups = Vec::new();
        for start in 0..count {
            if seen[start] {
                continue;
            }
            seen[start] = true;
            let mut group = vec![start];
            let mut cursor = 0;
            while cursor < group.len() {
                let i = group[cursor];
                cursor += 1;
                for &j in outgoing[i].iter().chain(&incoming[i]) {
                    if !seen[j] {
                        seen[j] = true;
                        group.push(j);
                    }
                }
            }
            group.sort_unstable_by_key(|&i| self.nodes[i].id.0);
            groups.push(group);
        }
        groups.sort_unstable_by_key(|g| (Reverse(g.len()), self.nodes[g[0]].id.0));

        let mut placed = vec![false; count];
        let mut left = 0.;
        for mut group in groups {
            // Start all sources together. In a cycle without a source, fan
            // out from the widest hub, breaking ties by stable object ID.
            group.sort_unstable_by_key(|&i| {
                (
                    !incoming[i].is_empty(),
                    Reverse(outgoing[i].len()),
                    incoming[i].len(),
                    self.nodes[i].id.0,
                )
            });
            let mut queue = VecDeque::new();
            for &i in &group {
                if incoming[i].is_empty() {
                    placed[i] = true;
                    queue.push_back((i, 0));
                }
            }
            let mut rows: Vec<Vec<usize>> = Vec::new();
            let mut seeds = group.into_iter();
            loop {
                if queue.is_empty() {
                    let Some(i) = seeds.find(|&i| !placed[i]) else {
                        break;
                    };
                    placed[i] = true;
                    queue.push_back((i, 0));
                }
                let (i, depth) = queue.pop_front().unwrap();
                if rows.len() == depth {
                    rows.push(Vec::new());
                }
                rows[depth].push(i);
                for &j in &outgoing[i] {
                    if !placed[j] {
                        placed[j] = true;
                        queue.push_back((j, depth + 1));
                    }
                }
            }

            let width = rows.iter().map(Vec::len).max().unwrap();
            for (depth, row) in rows.iter().enumerate() {
                let offset = left + (width - row.len()) as f32 * 0.5;
                for (column, &i) in row.iter().enumerate() {
                    self.nodes[i].position =
                        Vec2::new((offset + column as f32) * 184., depth as f32 * 144.);
                }
            }
            left += width as f32 + 0.5;
        }
        self.spatial_index = build_spatial_index(&self.nodes);
    }
}
