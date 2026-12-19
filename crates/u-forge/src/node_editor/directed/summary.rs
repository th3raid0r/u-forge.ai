//! Display labels are deliberately lossy. Keep stable keys separate, and
//! distinguish collisions *after* shortening, before any filtering or sorting.
use super::*;
use serde_json::Value;
use u_forge_core::schema::AnchorDefinition;

pub(super) fn short(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = text.chars();
    let mut title = chars.by_ref().take(36).collect::<String>();
    if chars.next().is_some() {
        title.push('…');
    }
    title
}

pub(in crate::node_editor) fn distinguish<'a>(
    entries: impl Iterator<Item = (String, &'a mut String)>,
) {
    let mut groups = HashMap::<String, Vec<_>>::new();
    for (key, title) in entries {
        groups
            .entry(title.to_lowercase())
            .or_default()
            .push((key, title));
    }
    for group in groups.values_mut().filter(|group| group.len() > 1) {
        group.sort_by(|a, b| a.0.cmp(&b.0));
        for (i, (_, title)) in group.iter_mut().enumerate() {
            // Put the distinguishing part first so it survives narrow menus.
            title.insert_str(0, &format!("#{} · ", i + 1));
        }
    }
}

pub(in crate::node_editor) struct Names(HashMap<ObjectId, String>);

impl Names {
    pub(in crate::node_editor) fn new(tab: &EditorTab, snapshot: &GraphSnapshot) -> Self {
        let mut names = snapshot
            .nodes
            .iter()
            .map(|n| (n.id, format!("{} · {}", short(&n.name), n.object_type)))
            .collect::<HashMap<_, _>>();
        names.insert(
            tab.node_id,
            format!("{} · {}", short(&tab.name), tab.object_type),
        );
        distinguish(names.iter_mut().map(|(id, name)| (id.to_string(), name)));
        Self(names)
    }

    pub(super) fn get(&self, id: ObjectId) -> &str {
        self.0
            .get(&id)
            .map(String::as_str)
            .unwrap_or("Missing owner")
    }
}

pub(super) struct Fact {
    pub anchor: EdgeAnchor,
    pub retired: bool,
    pub description: String,
    pub title: String,
}

pub(super) fn facts(rows: Option<&Value>, def: &AnchorDefinition, collection: &str) -> Vec<Fact> {
    let mut facts = rows
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let key = row.get(&def.key)?.as_str()?;
            let mut values = row
                .as_object()?
                .iter()
                .filter(|(k, _)| *k != &def.key && Some(*k) != def.retired.as_ref())
                .filter_map(|(k, v)| {
                    let text = match v {
                        Value::String(s) if !s.trim().is_empty() => s.clone(),
                        Value::Bool(_) | Value::Number(_) => v.to_string(),
                        _ => return None,
                    };
                    Some((k, text))
                })
                .collect::<Vec<_>>();
            values.sort_by_key(|(key, _)| (!matches!(key.as_str(), "title" | "name"), *key));
            // Keep counters and flags in the full preview, not as bare
            // numbers in an item's name. Distinguish equal titles below.
            let description = values
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(" · ");
            let text = values
                .iter()
                .filter(|(k, _)| row[*k].is_string())
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            let title = short(if text.is_empty() { &description } else { &text });
            Some(Fact {
                anchor: EdgeAnchor::new(collection, key),
                retired: def.retired.as_ref().is_some_and(|r| row[r] == true),
                description,
                title: if title.is_empty() {
                    "Untitled".into()
                } else {
                    title
                },
            })
        })
        .collect::<Vec<_>>();
    distinguish(
        facts
            .iter_mut()
            .map(|fact| (fact.anchor.key.clone(), &mut fact.title)),
    );
    facts
}

impl EditorTab {
    pub(in crate::node_editor) fn edge_summary(
        &self,
        key: &EdgeKey,
        snapshot: &GraphSnapshot,
        names: &Names,
    ) -> String {
        let endpoint = |id: ObjectId, anchor: Option<&EdgeAnchor>| {
            let mut name = names.get(id).to_owned();
            if let Some(anchor) = anchor {
                let title = self
                    .item_summary(id, anchor, snapshot)
                    .unwrap_or_else(|| "Missing item".into());
                name.push_str(&format!(" · {}: {title}", anchor.collection));
            }
            name
        };
        format!(
            "{} → {} → {}",
            endpoint(key.from, key.from_anchor.as_deref()),
            key.edge_type.as_str().replace('_', " "),
            endpoint(key.to, key.to_anchor.as_deref())
        )
    }

    pub(super) fn item_summary(
        &self,
        id: ObjectId,
        anchor: &EdgeAnchor,
        snapshot: &GraphSnapshot,
    ) -> Option<String> {
        let collection = &anchor.collection;
        let (rows, def) = if id == self.node_id {
            (self.edited_values.get(collection), self.anchor(collection)?)
        } else {
            let node = &snapshot.nodes[*snapshot.id_to_idx.get(&id)?];
            let ontology = self.baseline.ontology();
            let schema =
                ontology.object(&self.object_type, self.baseline.node.schema_name.as_deref())?;
            let owner = ontology.object(&node.object_type, Some(&schema.schema.name))?;
            (
                node.properties.get(collection),
                owner.definition.anchors.get(collection)?,
            )
        };
        facts(rows, def, collection)
            .into_iter()
            .find(|fact| &fact.anchor == anchor)
            .map(|fact| fact.title)
    }
}
