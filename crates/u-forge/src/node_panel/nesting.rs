//! Presentation only: use plain links from the full snapshot, never canvas filters.
use super::*;
use std::collections::HashMap;
use u_forge_core::{EffectiveOntology, schema::ParentDirection};

#[derive(Default)]
pub(super) struct Relationships {
    parents: HashMap<ObjectId, Vec<ObjectId>>,
    factions: HashMap<ObjectId, Vec<ObjectId>>,
}

impl Relationships {
    pub(super) fn new(snapshot: &GraphSnapshot, ontology: &EffectiveOntology) -> Self {
        let mut links = Self::default();
        for edge in &snapshot.edges {
            let from = &snapshot.nodes[edge.source_idx];
            let to = &snapshot.nodes[edge.target_idx];
            let label = edge.edge_type.as_str();
            if from.object_type == "actor" {
                if label == "member_of" && to.object_type == "faction" {
                    links.factions.entry(from.id).or_default().push(to.id);
                }
                continue;
            }
            if from.object_type != to.object_type || from.id == to.id {
                continue;
            }
            let Some(selected) = ontology.edge(label) else {
                continue;
            };
            let direction = selected
                .definition
                .rule
                .as_ref()
                .and_then(|rule| rule.parent_direction)
                .or_else(|| (label == "within").then_some(ParentDirection::Target));
            let Some(direction) = direction else { continue };
            if !selected.allows_endpoints(&from.object_type, &to.object_type) {
                continue;
            }
            let (child, parent) = match direction {
                ParentDirection::Source => (to.id, from.id),
                ParentDirection::Target => (from.id, to.id),
            };
            links.parents.entry(child).or_default().push(parent);
        }
        links
    }
}

impl WorldRow {
    fn item(
        (name, id): &(String, ObjectId),
        depth: usize,
        branch: bool,
        faction: Option<ObjectId>,
    ) -> Self {
        Self::Item {
            name: name.clone(),
            node_id: *id,
            depth,
            branch,
            faction,
        }
    }

    pub(super) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Item {
                    node_id, faction, ..
                },
                Self::Item {
                    node_id: id,
                    faction: f,
                    ..
                },
            ) => node_id == id && faction == f,
            (Self::Header { heading, .. }, Self::Header { heading: h, .. }) => heading == h,
            _ => false,
        }
    }
}

impl NodePanel {
    pub(crate) fn set_nesting(&mut self, enabled: bool) {
        if self.nesting != enabled {
            self.nesting = enabled;
            self.rebuild_visible_rows();
        }
    }

    /// One step inside the type heading, including under a named group.
    pub(super) fn branch_indent(&self) -> f32 {
        if self.by_group() { 32. } else { 20. }
    }

    pub(super) fn branch_button(
        &self,
        panel: &Entity<Self>,
        index: usize,
        id: ObjectId,
        name: &str,
    ) -> Button {
        let group = self
            .by_group()
            .then(|| self.visibility.groups.group(id).to_owned());
        let collapsed = self.folded.contains(&(group.clone(), id));
        let verb = if collapsed { "Expand" } else { "Collapse" };
        let label = match group {
            Some(group) => format!("{verb} {name} in {group}"),
            None => format!("{verb} {name}"),
        };
        let owner = panel.clone();
        Button::new(("universe-branch", index))
            .ghost()
            .xsmall()
            .aria_expanded(!collapsed)
            .icon(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(move |_, _, cx| {
                owner.update(cx, |panel, cx| {
                    panel.cursor_index = Some(index);
                    panel.toggle_branch(id);
                    cx.notify();
                });
            })
    }

    pub(super) fn affiliation_header(
        &self,
        panel: &Entity<Self>,
        index: usize,
        group: Option<String>,
        faction: Option<ObjectId>,
        count: usize,
        collapsed: bool,
    ) -> gpui::AnyElement {
        let snapshot = self.snapshot.read();
        let name = faction.map_or("Unaffiliated", |id| {
            snapshot.nodes[snapshot.id_to_idx[&id]].name.as_str()
        });
        let title = format!("{name} ({count})");
        let label = match &group {
            Some(group) => format!("{group}: actor: {title}"),
            None => format!("actor: {title}"),
        };
        let heading = Heading::Affiliation { group, faction };
        let owner = panel.clone();
        dock_list_row(
            ListItem::new(("universe-affiliation", index))
                .accessibility_label(label.clone())
                .secondary_selected(self.cursor_index == Some(index))
                .pl(px(self.branch_indent()))
                .child(
                    Button::new(("universe-affiliation-toggle", index))
                        .ghost()
                        .xsmall()
                        .min_w_0()
                        .aria_expanded(!collapsed)
                        .icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .accessibility_label(label.clone())
                        .tooltip(label)
                        .child(div().min_w_0().truncate().text_sm().child(title))
                        .on_click(move |_, _, cx| {
                            owner.update(cx, |panel, cx| {
                                panel.cursor_index = Some(index);
                                panel.toggle_group(heading.clone());
                                cx.notify();
                            });
                        }),
                ),
        )
    }

    pub(super) fn append_entries(
        &self,
        rows: &mut Vec<WorldRow>,
        group: Option<&str>,
        section: &Section,
    ) {
        if !self.nesting {
            rows.extend(
                section
                    .entries
                    .iter()
                    .map(|entry| WorldRow::item(entry, 0, false, None)),
            );
        } else if section.heading == "actor" {
            self.append_actors(rows, group, section);
        } else {
            self.append_forest(rows, group, section);
        }
    }

    fn append_actors(&self, rows: &mut Vec<WorldRow>, group: Option<&str>, section: &Section) {
        // Only actors are scoped to this section. Their affiliations can be elsewhere.
        let snapshot = self.snapshot.read();
        let mut factions = BTreeMap::<_, Vec<_>>::new();
        let mut unaffiliated = Vec::new();
        for actor in &section.entries {
            if let Some(ids) = self.links.factions.get(&actor.1) {
                for &id in ids {
                    let index = snapshot.id_to_idx[&id];
                    let name = &snapshot.nodes[index].name;
                    factions
                        .entry((name.to_lowercase(), index))
                        .or_default()
                        .push(actor);
                }
            } else {
                unaffiliated.push(actor);
            }
        }
        let headings = factions
            .into_iter()
            .map(|((_, index), actors)| (Some(snapshot.nodes[index].id), actors))
            .chain((!unaffiliated.is_empty()).then_some((None, unaffiliated)));
        for (faction, actors) in headings {
            let heading = Heading::Affiliation {
                group: group.map(str::to_owned),
                faction,
            };
            let collapsed = self.collapsed.contains(&heading);
            rows.push(WorldRow::Header {
                heading,
                count: actors.len(),
                collapsed,
            });
            if !collapsed {
                rows.extend(
                    actors
                        .into_iter()
                        .map(|actor| WorldRow::item(actor, 1, false, faction)),
                );
            }
        }
    }

    fn append_forest(&self, rows: &mut Vec<WorldRow>, group: Option<&str>, section: &Section) {
        let entries = &section.entries;
        let local: HashMap<_, _> = entries
            .iter()
            .enumerate()
            .map(|(i, (_, id))| (*id, i))
            .collect();
        // A custom schema can allow multiple parents. Pick the first local one
        // in panel order, so folding and edge enumeration never change placement.
        let mut parents: Vec<_> = entries
            .iter()
            .map(|(_, id)| {
                self.links
                    .parents
                    .get(id)?
                    .iter()
                    .filter_map(|p| local.get(p).copied())
                    .min()
            })
            .collect();
        break_cycles(&mut parents);
        let mut children = vec![Vec::new(); entries.len()];
        let mut stack = Vec::new();
        for (i, parent) in parents.into_iter().enumerate().rev() {
            match parent {
                Some(parent) => children[parent].push(i),
                None => stack.push((i, 0)),
            }
        }
        while let Some((i, depth)) = stack.pop() {
            let branch = !children[i].is_empty();
            rows.push(WorldRow::item(&entries[i], depth, branch, None));
            if branch
                && !self
                    .folded
                    .contains(&(group.map(str::to_owned), entries[i].1))
            {
                stack.extend(children[i].iter().map(|&child| (child, depth + 1)));
            }
        }
    }
}

/// Follow each parent chain once, promoting the alphabetically first member
/// of a cycle to a root. Neither this walk nor rendering uses the call stack.
fn break_cycles(parents: &mut [Option<usize>]) {
    let mut seen = vec![None; parents.len()];
    for start in 0..parents.len() {
        let mut next = Some(start);
        while let Some(i) = next {
            if let Some(walk) = seen[i] {
                if walk == start {
                    let mut root = i;
                    let mut member = parents[i].unwrap();
                    while member != i {
                        root = root.min(member);
                        member = parents[member].unwrap();
                    }
                    parents[root] = None;
                }
                break;
            }
            seen[i] = Some(start);
            next = parents[i];
        }
    }
}
