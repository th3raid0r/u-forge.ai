//! Keyed collections are part of the owning tab, not independent graph edits.
use super::*;
use gpui::div;
use serde_json::Value;
use u_forge_core::{EdgeAnchor, EdgeKey, schema::AnchorDefinition};

impl EditorTab {
    pub(super) fn anchor(&self, collection: &str) -> Option<&AnchorDefinition> {
        self.baseline
            .ontology()
            .object(&self.object_type, self.baseline.node.schema_name.as_deref())?
            .definition
            .anchors
            .get(collection)
    }

    fn occasions(&self, item: &EdgeAnchor) -> Vec<&EdgeKey> {
        let mut links: Vec<_> = self
            .baseline
            .original()
            .into_iter()
            .flat_map(|s| s.edges().keys())
            .filter(|key| incident(key, self.node_id, item))
            .collect();
        links.sort_by_cached_key(|key| occasion(key));
        links
    }

    pub(super) fn render_items(
        &self,
        collection: &str,
        _cx: &Context<NodeEditorPanel>,
    ) -> impl IntoElement {
        let definition = self.anchor(collection).unwrap();
        let mut list = div().flex().flex_col().gap_1();
        for row in self
            .edited_values
            .get(collection)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = row.get(&definition.key).and_then(Value::as_str) else {
                list = list.child("Missing item key");
                continue;
            };
            let item = EdgeAnchor::new(collection, id);
            let retired = definition.retired.as_ref().is_some_and(|r| row[r] == true);
            let links = self.occasions(&item);
            let status = if retired { "Retired · " } else { "" };
            list = list
                .child(format!(
                    "{status}{} · {} links",
                    summary(row, definition),
                    links.len()
                ))
                .child(id.to_owned());
            for key in links {
                list = list.child(occasion(key));
            }
        }
        list
    }
}

fn incident(key: &EdgeKey, owner: ObjectId, item: &EdgeAnchor) -> bool {
    (key.from == owner && key.from_anchor.as_deref() == Some(item))
        || (key.to == owner && key.to_anchor.as_deref() == Some(item))
}

fn occasion(key: &EdgeKey) -> String {
    let endpoint = |id: ObjectId, anchor: Option<&EdgeAnchor>| match anchor {
        Some(a) => format!("{id} · {} [{}]", a.collection, a.key),
        None => id.to_string(),
    };
    format!(
        "{} → {} → {}",
        endpoint(key.from, key.from_anchor.as_deref()),
        key.edge_type.as_str(),
        endpoint(key.to, key.to_anchor.as_deref())
    )
}

fn summary(row: &Value, definition: &AnchorDefinition) -> String {
    let first = row
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| *k != &definition.key)
        .filter_map(|(k, v)| Some((k, v.as_str()?.trim())))
        .filter(|(_, v)| !v.is_empty())
        .min_by_key(|(k, _)| (!matches!(k.as_str(), "title" | "name"), *k));
    first.map_or_else(
        || "Untitled".into(),
        |(_, text)| {
            text.lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(48)
                .collect()
        },
    )
}

#[test]
fn same_item_key_is_scoped_to_its_owner_collection_and_side() {
    let (a, b) = (ObjectId::new_v4(), ObjectId::new_v4());
    let secret = EdgeAnchor::new("secrets", "one");
    let claim = EdgeAnchor::new("claims", "one");
    let mut key = EdgeKey::plain(a, b, u_forge_core::EdgeType::new("supports"));
    key.from_anchor = Some(Box::new(secret.clone()));
    key.to_anchor = Some(Box::new(claim.clone()));
    assert!(incident(&key, a, &secret));
    assert!(incident(&key, b, &claim));
    assert!(!incident(&key, b, &secret));
    assert!(!incident(&key, a, &claim));
    assert!(!incident(&key, a, &EdgeAnchor::new("secrets", "two")));
}
