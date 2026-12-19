use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use uuid::Uuid as ForgeUuid;

/// Unique identifier for graph objects (nodes).
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ObjectId(pub ForgeUuid);

impl ObjectId {
    pub fn new_v4() -> Self {
        Self(ForgeUuid::new_v4())
    }

    pub fn parse_str(s: &str) -> Result<Self, uuid::Error> {
        ForgeUuid::parse_str(s).map(Self)
    }

    /// Return the inner UUID formatted with hyphens (e.g. for SQL params).
    pub fn hyphenated(&self) -> uuid::fmt::Hyphenated {
        self.0.hyphenated()
    }
}

impl std::fmt::Display for ObjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Unique identifier for text chunks.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChunkId(pub ForgeUuid);

impl ChunkId {
    pub fn new_v4() -> Self {
        Self(ForgeUuid::new_v4())
    }

    pub fn parse_str(s: &str) -> Result<Self, uuid::Error> {
        ForgeUuid::parse_str(s).map(Self)
    }

    /// Return the inner UUID formatted with hyphens (e.g. for SQL params).
    pub fn hyphenated(&self) -> uuid::fmt::Hyphenated {
        self.0.hyphenated()
    }
}

impl std::fmt::Display for ChunkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Edge relationship type — a plain string label (e.g. `"led_by"`, `"located_in"`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct EdgeType(pub String);

impl EdgeType {
    /// Construct an `EdgeType` from any string-like value.
    pub fn new(edge_type: impl Into<String>) -> Self {
        Self(edge_type.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the `EdgeType` and return the inner `String`.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for EdgeType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A stable selector within one owner. Never an array position or display name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeAnchor {
    pub collection: String,
    pub key: String,
}

impl EdgeAnchor {
    pub fn new(collection: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            collection: collection.into(),
            key: key.into(),
        }
    }

    pub(crate) fn columns(anchor: Option<&Self>) -> anyhow::Result<(&str, &str)> {
        match anchor {
            None => Ok(("", "")),
            Some(a) => {
                anyhow::ensure!(
                    !a.collection.trim().is_empty() && !a.key.trim().is_empty(),
                    "Anchor collection and key must be nonblank"
                );
                Ok((&a.collection, &a.key))
            }
        }
    }
}

/// An edge connecting two objects or their embedded items.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Edge {
    pub from: ObjectId,
    pub to: ObjectId,
    pub edge_type: EdgeType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_anchor: Option<Box<EdgeAnchor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_anchor: Option<Box<EdgeAnchor>>,
    pub weight: f32,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub metadata: HashMap<String, String>,
}

impl Edge {
    pub fn new(from: ObjectId, to: ObjectId, edge_type: EdgeType) -> Self {
        Self {
            from,
            to,
            edge_type,
            from_anchor: None,
            to_anchor: None,
            weight: 1.0,
            created_at: chrono::Utc::now(),
            metadata: HashMap::new(),
        }
    }

    pub fn with_from_anchor(mut self, anchor: EdgeAnchor) -> Self {
        self.from_anchor = Some(Box::new(anchor));
        self
    }

    pub fn with_to_anchor(mut self, anchor: EdgeAnchor) -> Self {
        self.to_anchor = Some(Box::new(anchor));
        self
    }

    pub fn is_anchored(&self) -> bool {
        self.from_anchor.is_some() || self.to_anchor.is_some()
    }

    pub fn display_line(&self, from: &str, to: &str) -> String {
        let endpoint = |name: &str, anchor: Option<&EdgeAnchor>| match anchor {
            Some(a) => format!("{name}#{}[{}]", a.collection, a.key),
            None => name.to_owned(),
        };
        format!(
            "{} {} {}",
            endpoint(from, self.from_anchor.as_deref()),
            self.edge_type,
            endpoint(to, self.to_anchor.as_deref())
        )
    }

    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight;
        self
    }

    pub fn with_metadata(mut self, key: String, value: String) -> Self {
        self.metadata.insert(key, value);
        self
    }
}

/// Core object metadata stored in the knowledge graph.
///
/// All schema-defined fields — including `"description"` and `"tags"` — live
/// inside `properties`. Use [`ObjectMetadata::get_property`] /
/// [`ObjectMetadata::get_json_property`] to read them, or write directly into
/// `properties` for mutation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectMetadata {
    pub id: ObjectId,
    pub object_type: String,
    pub schema_name: Option<String>,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// All schema-defined properties, stored as a JSON object.
    pub properties: serde_json::Value,
    /// Whole-property choices for this node, independent of the current values.
    /// Omit empty maps to preserve legacy fact digests and world records.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub visibility_overrides: BTreeMap<String, crate::schema::Visibility>,
}

impl ObjectMetadata {
    pub fn new(object_type: String, name: String) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: ObjectId::new_v4(),
            object_type,
            schema_name: None,
            name,
            created_at: now,
            updated_at: now,
            properties: serde_json::Value::Object(serde_json::Map::new()),
            visibility_overrides: BTreeMap::new(),
        }
    }

    /// Convenience: set `properties["description"]`.
    pub fn with_description(mut self, description: String) -> Self {
        if let Some(obj) = self.properties.as_object_mut() {
            if description.is_empty() {
                obj.remove("description");
            } else {
                obj.insert(
                    "description".to_string(),
                    serde_json::Value::String(description),
                );
            }
        }
        self
    }

    pub fn with_property(mut self, key: String, value: String) -> Self {
        if let Some(obj) = self.properties.as_object_mut() {
            obj.insert(key, serde_json::Value::String(value));
        }
        self
    }

    /// Add a property with a JSON value
    pub fn with_json_property(mut self, key: String, value: serde_json::Value) -> Self {
        if let Some(obj) = self.properties.as_object_mut() {
            obj.insert(key, value);
        }
        self
    }

    /// Set the schema name for this object
    pub fn with_schema(mut self, schema_name: String) -> Self {
        self.schema_name = Some(schema_name);
        self
    }

    /// Get a property value as a string
    pub fn get_property(&self, key: &str) -> Option<String> {
        self.properties
            .as_object()
            .and_then(|obj| obj.get(key))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    /// Get a property value as JSON
    pub fn get_json_property(&self, key: &str) -> Option<&serde_json::Value> {
        self.properties.as_object().and_then(|obj| obj.get(key))
    }

    /// Set a property value
    pub fn set_property(&mut self, key: String, value: String) {
        if let Some(obj) = self.properties.as_object_mut() {
            obj.insert(key, serde_json::Value::String(value));
        }
        self.touch();
    }

    /// Set a property with JSON value
    pub fn set_json_property(&mut self, key: String, value: serde_json::Value) {
        if let Some(obj) = self.properties.as_object_mut() {
            obj.insert(key, value);
        }
        self.touch();
    }

    /// Convenience: append to `properties["tags"]`, creating the array if absent.
    pub fn add_tag(&mut self, tag: String) {
        if let Some(obj) = self.properties.as_object_mut() {
            let tags = obj
                .entry("tags")
                .or_insert_with(|| serde_json::Value::Array(vec![]));
            if let serde_json::Value::Array(arr) = tags {
                let val = serde_json::Value::String(tag);
                if !arr.contains(&val) {
                    arr.push(val);
                }
            }
        }
    }

    pub fn touch(&mut self) {
        self.updated_at = chrono::Utc::now();
    }

    /// Render each public leaf with a JSON Pointer. Object order is stable
    /// even when another workspace crate enables serde_json/preserve_order.
    pub(crate) fn search_document(&self, edges: Vec<EvidenceField>) -> SearchDocument {
        self.bounded_search_document(edges, usize::MAX)
            .expect("unlimited document budget")
    }

    pub(crate) fn bounded_search_document(
        &self,
        mut edges: Vec<EvidenceField>,
        limit: usize,
    ) -> Option<SearchDocument> {
        let mut doc = SearchDocument::default();
        doc.push("Name", &self.name, limit)?;
        doc.push("Type", &self.object_type, limit)?;
        append_properties(&mut doc, "/properties", &self.properties, limit)?;
        edges.sort_unstable();
        for (path, value) in edges {
            doc.push(&path, &value, limit)?;
        }
        Some(doc)
    }
}

pub(crate) type EvidenceField = (String, String);

/// Keep paths separate from free-form lore: never parse prose for a path.
/// The byte offsets are transient and refer to the exact UTF-8 render.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct SearchDocument {
    pub(crate) text: String,
    paths: Vec<std::ops::Range<usize>>,
}

impl SearchDocument {
    fn push(&mut self, path: &str, value: &str, limit: usize) -> Option<()> {
        let bytes = usize::from(!self.text.is_empty()) + path.len() + 2 + value.len();
        if self.text.len() + bytes > limit {
            return None;
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.text.push_str(path);
        self.paths.push(start..self.text.len());
        self.text.push_str(": ");
        self.text.push_str(value);
        Some(())
    }

    pub(crate) fn continuation(&self, offset: usize) -> &str {
        let index = self.paths.partition_point(|p| p.start <= offset);
        let path = &self.paths[index - 1];
        if offset == path.start
            || self.text[offset..].starts_with('\n')
                && self
                    .paths
                    .get(index)
                    .is_some_and(|next| next.start == offset + 1)
        {
            ""
        } else {
            &self.text[path.clone()]
        }
    }
}

fn pointer_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn append_properties(
    lines: &mut SearchDocument,
    path: &str,
    value: &serde_json::Value,
    limit: usize,
) -> Option<()> {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut fields: Vec<_> = map.iter().filter(|(k, _)| !k.starts_with('_')).collect();
            fields.sort_unstable_by_key(|(key, _)| *key);
            for (key, value) in fields {
                append_properties(lines, &format!("{path}/{}", pointer_key(key)), value, limit)?;
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                append_properties(lines, &format!("{path}/{index}"), value, limit)?;
            }
        }
        Value::Null => {}
        Value::String(s) if s.is_empty() => {}
        Value::String(s) => lines.push(path, s, limit)?,
        Value::Number(_) | Value::Bool(_) => lines.push(path, &value.to_string(), limit)?,
    }
    Some(())
}

impl Edge {
    /// Directed primary key distinguishes endpoints with identical labels.
    pub(crate) fn evidence(
        &self,
        from: &str,
        to: &str,
    ) -> impl Iterator<Item = EvidenceField> + use<'_> {
        let mut path = format!(
            "/relationships/{}/{}/{}",
            pointer_key(self.edge_type.as_str()),
            self.from,
            self.to
        );
        for (side, anchor) in [("from", &self.from_anchor), ("to", &self.to_anchor)] {
            if let Some(anchor) = anchor {
                path.push_str(&format!(
                    "/{side}/{}/{}",
                    pointer_key(&anchor.collection),
                    pointer_key(&anchor.key)
                ));
            }
        }
        let label = self.display_line(from, to);
        std::iter::once((path.clone(), label)).chain(
            self.metadata
                .iter()
                .filter(|(key, _)| !key.starts_with('_'))
                .map(move |(key, value)| {
                    (
                        format!("{path}/metadata/{}", pointer_key(key)),
                        value.clone(),
                    )
                }),
        )
    }
}

/// A text chunk associated with an object (for vector search and AI context)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextChunk {
    pub id: ChunkId,
    pub object_id: ObjectId,
    pub content: String,
    pub token_count: usize,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub chunk_type: ChunkType,
}

/// Types of text chunks
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ChunkType {
    /// Main descriptive text for the object
    Description,
    /// Session notes or transcription
    SessionNote,
    /// AI-generated content
    AiGenerated,
    /// User notes
    UserNote,
    /// Imported content
    Imported,
}

impl TextChunk {
    pub fn new(object_id: ObjectId, content: String, chunk_type: ChunkType) -> Self {
        let token_count = crate::text::count_tokens(&content).max(1);
        Self::with_token_count(object_id, content, chunk_type, token_count)
    }

    pub(crate) fn with_token_count(
        object_id: ObjectId,
        content: String,
        chunk_type: ChunkType,
        token_count: usize,
    ) -> Self {
        Self {
            id: ChunkId::new_v4(),
            object_id,
            token_count: token_count.max(1),
            content,
            created_at: chrono::Utc::now(),
            chunk_type,
        }
    }
}

/// Query result for graph traversal and search
#[derive(Debug, Clone)]
pub struct QueryResult {
    pub objects: Vec<ObjectMetadata>,
    pub edges: Vec<Edge>,
    pub chunks: Vec<TextChunk>,
    pub total_tokens: usize,
}

impl QueryResult {
    pub fn new() -> Self {
        Self {
            objects: Vec::new(),
            edges: Vec::new(),
            chunks: Vec::new(),
            total_tokens: 0,
        }
    }
}

impl Default for QueryResult {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryResult {
    pub fn add_object(&mut self, object: ObjectMetadata) {
        self.objects.push(object);
    }

    pub fn add_edge(&mut self, edge: Edge) {
        self.edges.push(edge);
    }

    pub fn add_chunk(&mut self, chunk: TextChunk) {
        self.total_tokens += chunk.token_count;
        self.chunks.push(chunk);
    }

    /// Check if adding a chunk would exceed the token budget
    pub fn would_exceed_budget(&self, chunk: &TextChunk, budget: usize) -> bool {
        self.total_tokens + chunk.token_count > budget
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_object_metadata_creation() {
        let mut obj = ObjectMetadata::new("character".to_string(), "Gandalf".to_string())
            .with_description("A wise wizard".to_string())
            .with_property("race".to_string(), "Maiar".to_string());

        assert_eq!(obj.name, "Gandalf");
        assert_eq!(obj.object_type, "character");
        assert_eq!(
            obj.get_property("description"),
            Some("A wise wizard".to_string())
        );
        assert_eq!(obj.get_property("race"), Some("Maiar".to_string()));

        obj.add_tag("wizard".to_string());
        obj.add_tag("wizard".to_string()); // Should not duplicate
        let tags = obj
            .get_json_property("tags")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].as_str(), Some("wizard"));
    }

    #[test]
    fn test_object_metadata_json_properties() {
        let obj = ObjectMetadata::new("spell".to_string(), "Fireball".to_string())
            .with_json_property(
                "level".to_string(),
                serde_json::Value::Number(serde_json::Number::from(3)),
            )
            .with_json_property(
                "damage".to_string(),
                serde_json::json!({"dice": "8d6", "type": "fire"}),
            );

        assert_eq!(obj.get_json_property("level").unwrap().as_u64(), Some(3));
        assert!(obj.get_json_property("damage").unwrap().is_object());
    }

    #[test]
    fn test_edge_creation() {
        let id1 = ObjectId::new_v4();
        let id2 = ObjectId::new_v4();

        let edge = Edge::new(id1, id2, EdgeType::new("knows"))
            .with_weight(0.8)
            .with_metadata("context".to_string(), "fellowship".to_string());

        assert_eq!(edge.from, id1);
        assert_eq!(edge.to, id2);
        assert_eq!(edge.edge_type, EdgeType::new("knows"));
        assert_eq!(edge.weight, 0.8);
        assert_eq!(
            edge.metadata.get("context"),
            Some(&"fellowship".to_string())
        );
    }

    #[test]
    fn test_edge_type_from_string() {
        let edge_type = EdgeType::new("led_by");
        assert_eq!(edge_type.as_str(), "led_by");

        let edge_type2 = EdgeType::new("governs");
        assert_eq!(edge_type2.as_str(), "governs");
    }

    #[test]
    fn test_text_chunk_creation() {
        let obj_id = ObjectId::new_v4();
        let content = "This is a test description with some content.".to_string();

        let chunk = TextChunk::new(obj_id, content.clone(), ChunkType::Description);

        assert_eq!(chunk.object_id, obj_id);
        assert_eq!(chunk.content, content);
        assert!(chunk.token_count > 0);
    }

    #[test]
    fn test_query_result_token_budget() {
        let mut result = QueryResult::new();
        let obj_id = ObjectId::new_v4();

        let chunk1 = TextChunk::new(obj_id, "Short text".to_string(), ChunkType::Description);
        let chunk2 = TextChunk::new(
            obj_id,
            "This is a much longer piece of text that should have more tokens".to_string(),
            ChunkType::UserNote,
        );

        result.add_chunk(chunk1);
        assert!(!result.would_exceed_budget(&chunk2, 100));

        result.add_chunk(chunk2);
        let large_chunk = TextChunk::new(obj_id, "x".repeat(1000), ChunkType::Description);
        assert!(result.would_exceed_budget(&large_chunk, 100));
    }
}
