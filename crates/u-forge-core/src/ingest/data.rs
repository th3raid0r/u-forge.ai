//! Desktop JSONL exchange. Match nodes by type and name; a source UUID is
//! an alias for resolving edges in this import, not a persisted identity.

use crate::KnowledgeGraph;
use crate::queue::CancellationToken;
use crate::schema::validation::NormalizationPolicy;
use crate::schema::{EffectiveOntology, ObjectTypeSchema, PropertyIssue, Selected};
use crate::types::*;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tracing::{error, info, warn};

/// One desktop JSONL record. Node envelopes ignore unrelated top-level fields
/// such as `provenance`; edge envelopes are strict, so an unsupported payload
/// field is rejected instead of silently dropped.
#[derive(Debug, Serialize)]
#[serde(tag = "entitytype")]
pub enum JsonEntry {
    #[serde(rename = "node")]
    Node {
        id: String,
        #[serde(rename = "nodetype")]
        node_type: String,
        properties: Map<String, Value>,
    },
    #[serde(rename = "edge")]
    Edge {
        from: String,
        to: String,
        #[serde(rename = "edgeType")]
        edge_type: String,
    },
}

/// Input mirror of [`JsonEntry`]. serde has no variant-level
/// `deny_unknown_fields`, so the edge variant buffers unknown fields here and
/// the manual [`Deserialize`] rejects them; node envelopes stay tolerant.
#[derive(Deserialize)]
#[serde(tag = "entitytype")]
enum JsonEntryInput {
    #[serde(rename = "node")]
    Node {
        id: String,
        #[serde(rename = "nodetype")]
        node_type: String,
        properties: Map<String, Value>,
    },
    #[serde(rename = "edge")]
    Edge {
        from: String,
        to: String,
        #[serde(rename = "edgeType")]
        edge_type: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

impl<'de> Deserialize<'de> for JsonEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match JsonEntryInput::deserialize(deserializer)? {
            JsonEntryInput::Node {
                id,
                node_type,
                properties,
            } => Ok(JsonEntry::Node {
                id,
                node_type,
                properties,
            }),
            JsonEntryInput::Edge {
                from,
                to,
                edge_type,
                extra,
            } => {
                if extra.is_empty() {
                    return Ok(JsonEntry::Edge {
                        from,
                        to,
                        edge_type,
                    });
                }
                let unknown = extra.keys().cloned().collect::<Vec<_>>().join(", ");
                Err(serde::de::Error::custom(format_args!(
                    "edge envelope does not allow unknown fields: {unknown}"
                )))
            }
        }
    }
}

/// Write JSONL for data exchange, returning the node and edge counts.
///
/// Endpoints refer to the exported node IDs, not display names. These IDs
/// are import-local aliases; this format does not preserve graph identity,
/// schemas, edge weights or metadata. Fail before touching the destination if
/// an embedded endpoint or narrative payload would be lost.
pub fn export_json_data(graph: &KnowledgeGraph, path: impl AsRef<Path>) -> Result<(usize, usize)> {
    let objects = graph.get_all_objects()?;
    let edges = graph.get_all_edges()?;
    anyhow::ensure!(
        !edges.iter().any(Edge::is_anchored),
        "JSONL cannot preserve embedded edge anchors; use a graph checkpoint instead"
    );
    anyhow::ensure!(
        edges.iter().all(|edge| edge.metadata.is_empty()),
        "JSONL cannot preserve edge metadata; use a graph checkpoint instead"
    );
    let counts = (objects.len(), edges.len());

    let nodes = objects.into_iter().map(|object| {
        let mut properties = match object.properties {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        properties
            .entry("name")
            .or_insert(Value::String(object.name));
        JsonEntry::Node {
            id: object.id.to_string(),
            node_type: object.object_type,
            properties,
        }
    });
    let relationships = edges.into_iter().map(|edge| JsonEntry::Edge {
        from: edge.from.to_string(),
        to: edge.to.to_string(),
        edge_type: edge.edge_type.0,
    });

    let mut bytes = Vec::new();
    for entry in nodes.chain(relationships) {
        if !bytes.is_empty() {
            bytes.push(b'\n');
        }
        serde_json::to_writer(&mut bytes, &entry)?;
    }
    fs::write(path, bytes)?;
    Ok(counts)
}

#[derive(Debug)]
pub struct IngestionStats {
    pub nodes_parsed: usize,
    pub edges_parsed: usize,
    pub objects_created: usize,
    pub objects_reused: usize,
    pub relationships_created: usize,
    pub parse_errors: usize,
    pub object_records_skipped: usize,
    pub edge_records_skipped: usize,
    pub validation_errors: usize,
    pub dropped_properties: usize,
    pub diagnostics_path: Option<PathBuf>,
}

pub struct DataIngestion<'a> {
    graph: &'a KnowledgeGraph,
    stats: IngestionStats,
    validation_diagnostics: BTreeMap<String, ImportDiagnosticSummary>,
    dropped_property_diagnostics: BTreeMap<String, ImportDiagnosticSummary>,
    reused_object_diagnostics: BTreeMap<String, ImportDiagnosticSummary>,
    diagnostic_records: Vec<ImportDiagnosticRecord>,
    ontology: Arc<EffectiveOntology>,
}

#[derive(Debug, Default)]
struct ImportDiagnosticSummary {
    count: usize,
    items: Vec<String>,
}

#[derive(Default)]
struct NameResolutionCache {
    results: HashMap<String, Vec<ResolutionCandidate>>,
    storage_lookups: usize,
    cache_hits: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ResolutionCandidate {
    id: ObjectId,
    object_type: String,
    name: String,
}

#[derive(Debug, Clone)]
enum NodeResolution {
    Unique(ObjectId),
    Missing {
        reference: String,
    },
    Ambiguous {
        reference: String,
        candidates: Vec<ResolutionCandidate>,
    },
}

impl NodeResolution {
    fn id(&self) -> Option<ObjectId> {
        match self {
            Self::Unique(id) => Some(*id),
            Self::Missing { .. } | Self::Ambiguous { .. } => None,
        }
    }

    fn diagnostic_json(&self, role: &str) -> Option<Value> {
        match self {
            Self::Unique(_) => None,
            Self::Missing { reference } => Some(serde_json::json!({
                "role": role,
                "reference": reference,
                "reason": "missing",
                "candidates": [],
            })),
            Self::Ambiguous {
                reference,
                candidates,
            } => Some(serde_json::json!({
                "role": role,
                "reference": reference,
                "reason": "ambiguous",
                "candidates": candidates,
            })),
        }
    }
}

struct PendingImportObject {
    source_id: String,
    aliases: Vec<String>,
    node_type: String,
    name: String,
    properties_json: String,
    metadata: ObjectMetadata,
}

struct PendingImportEdge {
    from_name: String,
    to_name: String,
    edge_type: String,
    edge: Edge,
}

#[derive(Debug, Clone, Serialize)]
struct ImportDiagnosticRecord {
    category: String,
    constraint: String,
    item: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

impl<'a> DataIngestion<'a> {
    pub fn new(graph: &'a KnowledgeGraph) -> Self {
        Self {
            graph,
            stats: IngestionStats {
                nodes_parsed: 0,
                edges_parsed: 0,
                objects_created: 0,
                objects_reused: 0,
                relationships_created: 0,
                parse_errors: 0,
                object_records_skipped: 0,
                edge_records_skipped: 0,
                validation_errors: 0,
                dropped_properties: 0,
                diagnostics_path: None,
            },
            validation_diagnostics: BTreeMap::new(),
            dropped_property_diagnostics: BTreeMap::new(),
            reused_object_diagnostics: BTreeMap::new(),
            diagnostic_records: Vec::new(),
            ontology: graph.ontology(),
        }
    }

    /// Import JSONL data from a file into the knowledge graph.
    pub async fn import_json_data<P: AsRef<Path>>(&mut self, data_file: P) -> Result<()> {
        self.import_json_data_with_cancellation(data_file, &CancellationToken::new())
            .await
    }

    /// Import JSONL data while honoring one parent operation token.
    pub async fn import_json_data_with_cancellation<P: AsRef<Path>>(
        &mut self,
        data_file: P,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let data_file = data_file.as_ref();
        let total_start = Instant::now();
        info!("Loading JSON data from: {:?}", data_file);

        cancellation.check_cancelled()?;
        let read_start = Instant::now();
        let file_content = fs::read_to_string(data_file)
            .with_context(|| format!("Failed to read file: {:?}", data_file))?;
        let read_duration_ms = read_start.elapsed().as_millis() as u64;

        let mut nodes = Vec::new();
        let mut edges = Vec::new();

        let parse_start = Instant::now();
        for (line_num, line) in file_content.lines().enumerate() {
            cancellation.check_cancelled()?;
            if line.trim().is_empty() {
                continue;
            }

            match serde_json::from_str::<JsonEntry>(line) {
                Ok(entry) => match entry {
                    JsonEntry::Node { .. } => nodes.push(entry),
                    JsonEntry::Edge { .. } => edges.push(entry),
                },
                Err(e) => {
                    self.stats.parse_errors += 1;
                    error!("Line {}: Failed to parse JSON: {}", line_num + 1, e);
                    if line.len() > 100 {
                        error!("   Content preview: {}...", &line[..100]);
                    } else {
                        error!("   Content: {}", line);
                    }
                }
            }
        }
        let parse_duration_ms = parse_start.elapsed().as_millis() as u64;

        if self.stats.parse_errors > 0 {
            warn!("Total parse errors: {}", self.stats.parse_errors);
        }

        info!(
            "Parsed {} nodes and {} edges from JSON",
            nodes.len(),
            edges.len()
        );
        self.stats.nodes_parsed = nodes.len();
        self.stats.edges_parsed = edges.len();

        // One read-only snapshot for both phases, refreshed for every import.
        self.ontology = self.graph.ontology();
        let mut name_to_candidates = HashMap::new();
        let mut source_id_to_candidates = HashMap::new();
        let mut id_to_type = HashMap::new();
        let mut name_resolution_cache = NameResolutionCache::default();
        let object_phase_start = Instant::now();
        self.create_objects(
            nodes,
            &mut name_to_candidates,
            &mut source_id_to_candidates,
            &mut id_to_type,
            cancellation,
        )?;
        let object_phase_duration_ms = object_phase_start.elapsed().as_millis() as u64;
        let relationship_phase_start = Instant::now();
        self.create_relationships(
            edges,
            &name_to_candidates,
            &source_id_to_candidates,
            &id_to_type,
            &mut name_resolution_cache,
            cancellation,
        )?;
        let relationship_phase_duration_ms = relationship_phase_start.elapsed().as_millis() as u64;
        let diagnostics_start = Instant::now();
        cancellation.check_cancelled()?;
        self.write_import_diagnostics(data_file)?;
        self.log_import_diagnostics();
        let diagnostics_duration_ms = diagnostics_start.elapsed().as_millis() as u64;

        info!(
            nodes_parsed = self.stats.nodes_parsed,
            edges_parsed = self.stats.edges_parsed,
            read_duration_ms,
            parse_duration_ms,
            object_phase_duration_ms,
            relationship_phase_duration_ms,
            diagnostics_duration_ms,
            duration_ms = total_start.elapsed().as_millis() as u64,
            "JSON data import phases finished"
        );

        Ok(())
    }

    pub fn get_stats(&self) -> &IngestionStats {
        &self.stats
    }

    fn create_objects(
        &mut self,
        nodes: Vec<JsonEntry>,
        name_to_candidates: &mut HashMap<String, Vec<ResolutionCandidate>>,
        source_id_to_candidates: &mut HashMap<ObjectId, Vec<ResolutionCandidate>>,
        id_to_type: &mut HashMap<ObjectId, String>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let start = Instant::now();
        info!("Creating {} objects...", nodes.len());
        cancellation.check_cancelled()?;
        let existing_load_start = Instant::now();
        let mut existing_by_type_name: HashMap<(String, String), Vec<ObjectId>> = HashMap::new();
        for object in self.graph.get_all_objects()? {
            existing_by_type_name
                .entry((object.object_type, object.name))
                .or_default()
                .push(object.id);
        }
        let existing_load_duration_ms = existing_load_start.elapsed().as_millis() as u64;
        let mut pending: Vec<PendingImportObject> = Vec::new();
        let mut pending_by_identity = HashMap::<_, usize>::new();

        let prepare_start = Instant::now();
        for entry in nodes {
            cancellation.check_cancelled()?;
            if let JsonEntry::Node {
                id: source_id,
                node_type,
                properties,
            } = entry
            {
                let name = match properties
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                {
                    Some(n) => n,
                    None => {
                        let properties_json = compact_json_object(&properties);
                        self.record_object_validation_drop(
                            "object:<unknown>:property:name".to_string(),
                            format!("source_id={source_id}; properties={properties_json}"),
                        );
                        warn!(
                            source_id,
                            object_type = node_type,
                            properties = %properties_json,
                            constraint = "required_property:name",
                            "Skipping node with no 'name' property"
                        );
                        continue;
                    }
                };

                // Persisted dedup is `(type, name)`. The source ID becomes an
                // alias for this import's relationship phase after reuse/create.
                let existing_id =
                    self.find_existing(&source_id, &node_type, &name, &existing_by_type_name);
                if existing_id.len() > 1 {
                    self.record_object_validation_drop(
                        format!("object:{node_type}:identity"),
                        format!(
                            "{name}: source_id={source_id}; ambiguous_existing_ids={existing_id:?}"
                        ),
                    );
                    warn!(
                        source_id,
                        object_type = node_type,
                        object_name = name,
                        existing_ids = ?existing_id,
                        "Skipping object whose persisted identity is ambiguous"
                    );
                    continue;
                }
                if let Some(existing) = existing_id.first().copied() {
                    self.record_reused_object(&node_type, &name, &source_id, existing);
                    let candidate = ResolutionCandidate {
                        id: existing,
                        object_type: node_type.clone(),
                        name,
                    };
                    push_candidate(name_to_candidates, candidate.clone());
                    push_source_candidate(source_id_to_candidates, &source_id, candidate);
                    id_to_type.insert(existing, node_type);
                    continue;
                }

                // A same-file duplicate can only reuse its target if that write commits.
                let identity = (node_type.clone(), name.clone());
                if let Some(&index) = pending_by_identity.get(&identity) {
                    pending[index].aliases.push(source_id);
                    continue;
                }

                let properties_json = compact_json_object(&properties);
                let object_metadata =
                    match self.create_object_by_type(&source_id, &node_type, &properties) {
                        Ok(metadata) => metadata,
                        Err(e) => {
                            let error = e.to_string();
                            self.record_object_validation_drop(
                                format!("object:{node_type}"),
                                format!("{name}: {error}; properties={properties_json}"),
                            );
                            warn!(
                                source_id,
                                object_type = node_type,
                                object_name = name,
                                error,
                                properties = %properties_json,
                                "Skipping object that failed schema validation"
                            );
                            continue;
                        }
                    };
                cancellation.check_cancelled()?;

                pending_by_identity.insert(identity, pending.len());
                pending.push(PendingImportObject {
                    source_id,
                    aliases: Vec::new(),
                    node_type,
                    name,
                    properties_json,
                    metadata: object_metadata,
                });
            }
        }
        let prepare_duration_ms = prepare_start.elapsed().as_millis() as u64;

        let pending_objects = pending.len();
        let persist_start = Instant::now();
        self.persist_import_objects(
            pending,
            name_to_candidates,
            source_id_to_candidates,
            id_to_type,
            cancellation,
        )?;
        let persist_duration_ms = persist_start.elapsed().as_millis() as u64;

        info!("Created {} objects total", self.stats.objects_created);
        info!(
            objects_created = self.stats.objects_created,
            objects_reused = self.stats.objects_reused,
            object_records_skipped = self.stats.object_records_skipped,
            pending_objects,
            existing_load_duration_ms,
            prepare_duration_ms,
            persist_duration_ms,
            duration_ms = start.elapsed().as_millis() as u64,
            "Import object phase finished"
        );
        Ok(())
    }

    /// Check for pre-existing objects by `(type, name)`.
    ///
    /// `source_id` is not a persisted dedup key. It is mapped to the selected
    /// graph ID separately for this import's relationship phase.
    fn find_existing(
        &self,
        _source_id: &str,
        node_type: &str,
        name: &str,
        existing_by_type_name: &HashMap<(String, String), Vec<ObjectId>>,
    ) -> Vec<ObjectId> {
        existing_by_type_name
            .get(&(node_type.to_string(), name.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    fn persist_import_objects(
        &mut self,
        pending: Vec<PendingImportObject>,
        name_to_candidates: &mut HashMap<String, Vec<ResolutionCandidate>>,
        source_id_to_candidates: &mut HashMap<ObjectId, Vec<ResolutionCandidate>>,
        id_to_type: &mut HashMap<ObjectId, String>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        cancellation.check_cancelled()?;
        if pending.is_empty() {
            return Ok(());
        }

        let metadata = pending
            .iter()
            .map(|pending| pending.metadata.clone())
            .collect::<Vec<_>>();
        let batch_committed = self.graph.import_objects(metadata).is_ok();
        for pending in pending {
            // Only retries start new writes. Account for an atomic batch in full.
            if !batch_committed {
                cancellation.check_cancelled()?;
                if let Err(e) = self.graph.import_objects(vec![pending.metadata.clone()]) {
                    let error = e.to_string();
                    self.record_object_validation_drop(
                        format!("object:{}:storage", pending.node_type),
                        format!(
                            "{}: {error}; properties={}",
                            pending.name, pending.properties_json
                        ),
                    );
                    for alias in pending.aliases {
                        self.record_object_validation_drop(
                            format!("object:{}:storage", pending.node_type),
                            format!("{}: source_id={alias}; {error}", pending.name),
                        );
                    }
                    warn!(
                        source_id = pending.source_id,
                        object_type = pending.node_type,
                        object_name = pending.name,
                        error,
                        properties = %pending.properties_json,
                        "Skipping object that failed storage import"
                    );
                    continue;
                }
            }

            let id = pending.metadata.id;
            let candidate = ResolutionCandidate {
                id,
                object_type: pending.node_type.clone(),
                name: pending.name,
            };
            push_candidate(name_to_candidates, candidate.clone());
            for alias in pending.aliases {
                self.record_reused_object(&pending.node_type, &candidate.name, &alias, id);
                push_source_candidate(source_id_to_candidates, &alias, candidate.clone());
            }
            push_source_candidate(source_id_to_candidates, &pending.source_id, candidate);
            id_to_type.insert(id, pending.node_type);
            self.stats.objects_created += 1;
        }
        Ok(())
    }

    fn create_relationships(
        &mut self,
        edges: Vec<JsonEntry>,
        name_to_candidates: &HashMap<String, Vec<ResolutionCandidate>>,
        source_id_to_candidates: &HashMap<ObjectId, Vec<ResolutionCandidate>>,
        id_to_type: &HashMap<ObjectId, String>,
        name_resolution_cache: &mut NameResolutionCache,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let start = Instant::now();
        info!("Creating {} relationships...", edges.len());
        let mut pending = Vec::new();
        let mut single_targets = HashMap::new();

        let prepare_start = Instant::now();
        for entry in edges {
            cancellation.check_cancelled()?;
            if let JsonEntry::Edge {
                from,
                to,
                edge_type,
            } = entry
            {
                let from_resolution = self.resolve_node_id(
                    &from,
                    name_to_candidates,
                    source_id_to_candidates,
                    name_resolution_cache,
                );
                let to_resolution = self.resolve_node_id(
                    &to,
                    name_to_candidates,
                    source_id_to_candidates,
                    name_resolution_cache,
                );
                let from_id = from_resolution.id();
                let to_id = to_resolution.id();

                match (from_id, to_id) {
                    (Some(fid), Some(tid)) => {
                        match self.validate_import_edge(&edge_type, fid, tid, id_to_type) {
                            Ok(true) => {
                                single_targets
                                    .entry((fid, edge_type.clone()))
                                    .or_insert_with(std::collections::HashSet::new)
                                    .insert(tid);
                            }
                            Ok(false) => (),
                            Err(e) => {
                                let source_type = self
                                    .node_type_for_id(fid, id_to_type)?
                                    .unwrap_or_else(|| "<missing>".to_string());
                                let target_type = self
                                    .node_type_for_id(tid, id_to_type)?
                                    .unwrap_or_else(|| "<missing>".to_string());
                                let error = e.to_string();
                                self.record_edge_validation_drop(
                                format!("edge:{edge_type}"),
                                format!(
                                    "{from}({source_type}) -[{edge_type}]-> {to}({target_type}): {error}"
                                ),
                            );
                                warn!(
                                    from,
                                    to,
                                    edge_type,
                                    source_id = %fid,
                                    target_id = %tid,
                                    source_type,
                                    target_type,
                                    error,
                                    "Skipping edge that failed schema validation"
                                );
                                continue;
                            }
                        }
                        cancellation.check_cancelled()?;
                        pending.push(PendingImportEdge {
                            from_name: from,
                            to_name: to,
                            edge_type: edge_type.clone(),
                            edge: Edge::new(fid, tid, EdgeType::new(edge_type)),
                        });
                    }
                    _ => {
                        let unresolved = [
                            from_resolution.diagnostic_json("from"),
                            to_resolution.diagnostic_json("to"),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>();
                        let item = format!(
                            "{from} -[{edge_type}]-> {to}: from_resolved={}, to_resolved={}",
                            from_id.is_some(),
                            to_id.is_some()
                        );
                        self.record_edge_validation_drop_with_details(
                            "edge_endpoint_resolves_uniquely".to_string(),
                            item,
                            serde_json::json!({
                                "edge": { "from": from, "to": to, "edge_type": edge_type },
                                "unresolved_endpoints": unresolved,
                            }),
                        );
                        error!(
                            from,
                            to,
                            edge_type,
                            from_resolved = from_id.is_some(),
                            to_resolved = to_id.is_some(),
                            constraint = "edge_endpoint_resolves_uniquely",
                            "Skipping edge with unresolved node reference"
                        );
                    }
                }
            }
        }
        let prepare_duration_ms = prepare_start.elapsed().as_millis() as u64;

        // The storage fallback retries individual rows. Do not let input
        // order choose a winner when a single-valued field has multiple IDs.
        if !single_targets.is_empty() {
            pending.retain(|item| {
                let key=(item.edge.from,item.edge_type.clone());
                if single_targets.get(&key).is_some_and(|ids|ids.len()>1) {
                    self.record_edge_validation_drop_with_details(
                        "single_target_conflict".into(),
                        format!("{} -[{}]-> {}: only one target allowed",item.from_name,item.edge_type,item.to_name),
                        serde_json::json!({"source":item.edge.from,"target":item.edge.to,"edge_type":item.edge_type}),
                    );
                    false
                } else { true }
            });
        }
        let pending_edges = pending.len();
        let persist_start = Instant::now();
        self.persist_import_edges(pending, cancellation)?;
        let persist_duration_ms = persist_start.elapsed().as_millis() as u64;

        info!(
            "Created {} relationships total",
            self.stats.relationships_created
        );
        info!(
            relationships_created = self.stats.relationships_created,
            edge_records_skipped = self.stats.edge_records_skipped,
            name_cache_hits = name_resolution_cache.cache_hits,
            name_storage_lookups = name_resolution_cache.storage_lookups,
            pending_edges,
            prepare_duration_ms,
            persist_duration_ms,
            duration_ms = start.elapsed().as_millis() as u64,
            "Import relationship phase finished"
        );
        Ok(())
    }

    fn persist_import_edges(
        &mut self,
        pending: Vec<PendingImportEdge>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        cancellation.check_cancelled()?;
        if pending.is_empty() {
            return Ok(());
        }

        let edges = pending
            .iter()
            .map(|pending| pending.edge.clone())
            .collect::<Vec<_>>();
        if self.graph.import_edges(edges).is_ok() {
            self.stats.relationships_created += pending.len();
            return Ok(());
        }

        for pending in pending {
            cancellation.check_cancelled()?;
            match self.graph.import_edges(vec![pending.edge.clone()]) {
                Ok(()) => {
                    self.stats.relationships_created += 1;
                }
                Err(e) => {
                    let error = e.to_string();
                    self.record_edge_validation_drop(
                        format!("edge:{}:storage", pending.edge_type),
                        format!(
                            "{} -[{}]-> {}: {error}",
                            pending.from_name, pending.edge_type, pending.to_name
                        ),
                    );
                    warn!(
                        from = pending.from_name,
                        to = pending.to_name,
                        edge_type = pending.edge_type,
                        source_id = %pending.edge.from,
                        target_id = %pending.edge.to,
                        error,
                        "Skipping edge that failed storage import"
                    );
                }
            }
        }
        Ok(())
    }

    fn record_object_validation_drop(&mut self, key: String, sample: String) {
        self.stats.object_records_skipped += 1;
        self.stats.validation_errors += 1;
        self.record_diagnostic("validation", &key, &sample);
        record_diagnostic_sample(&mut self.validation_diagnostics, key, sample);
    }

    fn record_edge_validation_drop(&mut self, key: String, sample: String) {
        self.stats.edge_records_skipped += 1;
        self.stats.validation_errors += 1;
        self.record_diagnostic("validation", &key, &sample);
        record_diagnostic_sample(&mut self.validation_diagnostics, key, sample);
    }

    fn record_edge_validation_drop_with_details(
        &mut self,
        key: String,
        sample: String,
        details: Value,
    ) {
        self.stats.edge_records_skipped += 1;
        self.stats.validation_errors += 1;
        self.record_diagnostic_with_details("validation", &key, &sample, details);
        record_diagnostic_sample(&mut self.validation_diagnostics, key, sample);
    }

    fn record_property_drop(&mut self, key: String, sample: String) {
        self.stats.dropped_properties += 1;
        self.record_diagnostic("dropped_property", &key, &sample);
        record_diagnostic_sample(&mut self.dropped_property_diagnostics, key, sample);
    }

    fn record_reused_object(&mut self, node_type: &str, name: &str, source_id: &str, id: ObjectId) {
        let key = format!("object:{node_type}");
        let sample = format!("{name}: source_id={source_id}; existing_id={id}");
        warn!("Skipping duplicate '{name}' (type: '{node_type}'), reusing existing id {id}");
        self.stats.objects_reused += 1;
        self.record_diagnostic("reused_object", &key, &sample);
        record_diagnostic_sample(&mut self.reused_object_diagnostics, key, sample);
    }

    fn record_diagnostic(&mut self, category: &str, constraint: &str, item: &str) {
        self.diagnostic_records.push(ImportDiagnosticRecord {
            category: category.to_string(),
            constraint: constraint.to_string(),
            item: item.to_string(),
            details: None,
        });
    }

    fn record_diagnostic_with_details(
        &mut self,
        category: &str,
        constraint: &str,
        item: &str,
        details: Value,
    ) {
        self.diagnostic_records.push(ImportDiagnosticRecord {
            category: category.to_string(),
            constraint: constraint.to_string(),
            item: item.to_string(),
            details: Some(details),
        });
    }

    fn write_import_diagnostics(&mut self, data_file: &Path) -> Result<()> {
        if self.diagnostic_records.is_empty() {
            return Ok(());
        }

        let path = import_diagnostics_path(data_file);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create import diagnostics directory: {}",
                    parent.display()
                )
            })?;
        }

        let mut output = String::new();
        for record in &self.diagnostic_records {
            output.push_str(&serde_json::to_string(record)?);
            output.push('\n');
        }

        fs::write(&path, output).with_context(|| {
            format!(
                "Failed to write import diagnostics file: {}",
                path.display()
            )
        })?;
        self.stats.diagnostics_path = Some(path);
        Ok(())
    }

    fn log_import_diagnostics(&self) {
        info!(
            nodes_parsed = self.stats.nodes_parsed,
            edges_parsed = self.stats.edges_parsed,
            objects_created = self.stats.objects_created,
            objects_reused = self.stats.objects_reused,
            relationships_created = self.stats.relationships_created,
            object_records_skipped = self.stats.object_records_skipped,
            edge_records_skipped = self.stats.edge_records_skipped,
            diagnostics_path = self
                .stats
                .diagnostics_path
                .as_ref()
                .map(|path| path.display().to_string())
                .as_deref()
                .unwrap_or("<none>"),
            "Import record summary"
        );

        if self.stats.objects_reused > 0 {
            warn!(
                total = self.stats.objects_reused,
                "Import reused-object summary"
            );
            for (constraint, summary) in &self.reused_object_diagnostics {
                warn!(
                    constraint,
                    count = summary.count,
                    reused_items = ?summary.items,
                    "Import reused objects by constraint"
                );
            }
        }

        if self.stats.validation_errors > 0 {
            warn!(
                total = self.stats.validation_errors,
                object_records_skipped = self.stats.object_records_skipped,
                edge_records_skipped = self.stats.edge_records_skipped,
                "Import validation skip summary"
            );
            for (constraint, summary) in &self.validation_diagnostics {
                warn!(
                    constraint,
                    count = summary.count,
                    dropped_items = ?summary.items,
                    "Import validation skips by constraint"
                );
            }
        }

        if self.stats.dropped_properties > 0 {
            warn!(
                total = self.stats.dropped_properties,
                "Import dropped-property summary"
            );
            for (constraint, summary) in &self.dropped_property_diagnostics {
                warn!(
                    constraint,
                    count = summary.count,
                    dropped_items = ?summary.items,
                    "Import dropped properties by constraint"
                );
            }
        }
    }

    /// Resolve a plain, UUID, or `object_type:name` reference to one candidate.
    ///
    /// UUID references combine source-ID aliases from this import and graph IDs.
    /// Other references combine in-session and persisted exact-name candidates
    /// before attempting `object_type:name` qualification.
    fn resolve_node_id(
        &self,
        reference: &str,
        name_to_candidates: &HashMap<String, Vec<ResolutionCandidate>>,
        source_id_to_candidates: &HashMap<ObjectId, Vec<ResolutionCandidate>>,
        name_resolution_cache: &mut NameResolutionCache,
    ) -> NodeResolution {
        if let Ok(id) = ObjectId::parse_str(reference) {
            let mut candidates = source_id_to_candidates
                .get(&id)
                .cloned()
                .unwrap_or_default();
            if let Ok(Some(object)) = self.graph.get_object(id) {
                candidates.push(ResolutionCandidate {
                    id: object.id,
                    object_type: object.object_type,
                    name: object.name,
                });
            }
            return resolution_from_candidates(reference, candidates);
        }

        // Preserve exact-name compatibility before interpreting `type:name`.
        // This prevents a literal node named `npc:Echo` from silently binding
        // to an unrelated `npc` named `Echo`.
        let literal_candidates =
            self.candidates_for_name(reference, name_to_candidates, name_resolution_cache);
        if !literal_candidates.is_empty() {
            return resolution_from_candidates(reference, literal_candidates);
        }

        if let Some((object_type, name)) = reference
            .split_once(':')
            .filter(|(object_type, name)| !object_type.is_empty() && !name.is_empty())
        {
            let mut qualified_candidates =
                self.candidates_for_name(name, name_to_candidates, name_resolution_cache);
            let qualifier_is_known = self.ontology.object(object_type, None).is_some()
                || qualified_candidates
                    .iter()
                    .any(|candidate| candidate.object_type == object_type);
            if qualifier_is_known {
                qualified_candidates.retain(|candidate| candidate.object_type == object_type);
                return resolution_from_candidates(reference, qualified_candidates);
            }
        }

        NodeResolution::Missing {
            reference: reference.to_string(),
        }
    }

    fn candidates_for_name(
        &self,
        name: &str,
        name_to_candidates: &HashMap<String, Vec<ResolutionCandidate>>,
        name_resolution_cache: &mut NameResolutionCache,
    ) -> Vec<ResolutionCandidate> {
        let mut candidates = name_to_candidates.get(name).cloned().unwrap_or_default();

        if let Some(cached) = name_resolution_cache.results.get(name) {
            name_resolution_cache.cache_hits += 1;
            candidates.extend(cached.iter().cloned());
        } else {
            name_resolution_cache.storage_lookups += 1;
            let persisted = match self.graph.find_by_name_only(name) {
                Ok(results) => results
                    .into_iter()
                    .map(|object| ResolutionCandidate {
                        id: object.id,
                        object_type: object.object_type,
                        name: object.name,
                    })
                    .collect::<Vec<_>>(),
                Err(e) => {
                    warn!("Storage lookup failed for node '{}': {}", name, e);
                    Vec::new()
                }
            };
            candidates.extend(persisted.iter().cloned());
            name_resolution_cache
                .results
                .insert(name.to_string(), persisted);
        }

        sort_and_dedup_candidates(&mut candidates);
        candidates
    }

    fn validate_import_edge(
        &self,
        edge_type: &str,
        from_id: ObjectId,
        to_id: ObjectId,
        id_to_type: &HashMap<ObjectId, String>,
    ) -> Result<bool> {
        if self.ontology.is_empty() {
            return Ok(false);
        }
        let Some(selected) = self.ontology.edge(edge_type) else {
            bail!("Unknown edge type '{edge_type}'. Load its schema before importing data.");
        };

        let source_type = self
            .node_type_for_id(from_id, id_to_type)?
            .ok_or_else(|| anyhow::anyhow!("Edge source node '{from_id}' does not exist"))?;
        let target_type = self
            .node_type_for_id(to_id, id_to_type)?
            .ok_or_else(|| anyhow::anyhow!("Edge target node '{to_id}' does not exist"))?;

        if let Some((_, message)) = selected
            .endpoint_errors(&source_type, &target_type)
            .into_iter()
            .next()
        {
            bail!(message);
        }

        Ok(selected.single_target(&source_type))
    }

    fn create_object_by_type(
        &mut self,
        source_id: &str,
        node_type: &str,
        properties: &Map<String, Value>,
    ) -> Result<ObjectMetadata> {
        use crate::ObjectBuilder;

        let name = properties
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let ontology = self.ontology.clone();
        let schema_match = ontology.object(node_type, None);
        if !ontology.is_empty() && schema_match.is_none() {
            bail!("Unknown object type '{node_type}'. Load its schema before importing data.");
        }
        let use_original_type = schema_match.is_some();

        let mut builder = if use_original_type {
            ObjectBuilder::custom(node_type.to_string(), name.clone())
        } else {
            match node_type {
                "location" => ObjectBuilder::location(name.clone()),
                "npc" | "player_character" => ObjectBuilder::character(name.clone()),
                "faction" => ObjectBuilder::faction(name.clone()),
                "quest" | "setting_reference" | "system_reference" | "temporal" => {
                    ObjectBuilder::event(name.clone())
                }
                "artifact" | "currency" | "inventory" | "transportation" | "skills" => {
                    ObjectBuilder::item(name.clone())
                }
                _ => ObjectBuilder::custom(node_type.to_string(), name.clone()),
            }
        };

        let schema_name = schema_match.as_ref().map(|s| s.schema.name.clone());
        let properties = if let Some(selected) = schema_match {
            self.filter_schema_properties(node_type, &name, selected, properties)?
        } else {
            let mut properties = properties.clone();
            // Store source id for future dedup without depending on name stability
            // when no strict schema is loaded for this import.
            properties.insert(
                "_source_id".to_string(),
                Value::String(source_id.to_string()),
            );
            properties
        };

        builder = self.add_properties_to_builder(builder, &properties);
        let mut object = builder.build();
        object.schema_name = schema_name;
        Ok(object)
    }

    fn node_type_for_id(
        &self,
        node_id: ObjectId,
        id_to_type: &HashMap<ObjectId, String>,
    ) -> Result<Option<String>> {
        if let Some(object_type) = id_to_type.get(&node_id) {
            return Ok(Some(object_type.clone()));
        }

        Ok(self
            .graph
            .get_object(node_id)?
            .map(|object| object.object_type))
    }

    fn filter_schema_properties(
        &mut self,
        node_type: &str,
        name: &str,
        schema: Selected<'_, ObjectTypeSchema>,
        properties: &Map<String, Value>,
    ) -> Result<Map<String, Value>> {
        let mut schema_properties = properties.clone();
        // `name` is top-level ObjectMetadata and remains accepted even for
        // programmatic schemas that list it only in required_properties.
        let name_value = schema_properties.remove("name");
        let normalization = schema.normalize(&schema_properties, NormalizationPolicy::IMPORT);

        for warning in &normalization.warnings {
            if let PropertyIssue::UnknownProperty { key } = warning {
                let value = properties
                    .get(key)
                    .map(compact_json_value)
                    .unwrap_or_else(|| "<nested>".to_string());
                self.record_property_drop(
                    format!("object:{node_type}:property:{key}"),
                    format!("{name}.{key}={value}"),
                );
                warn!(
                    object_type = node_type,
                    object_name = name,
                    property = key,
                    value,
                    constraint = "declared_schema_property",
                    "Dropping import property not declared in schema"
                );
            }
        }

        if !normalization.errors.is_empty() {
            bail!(
                "Schema validation failed for {node_type} '{name}': {}",
                normalization
                    .errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }

        let mut normalized = normalization.normalized;
        if let Some(name_value) = name_value {
            normalized.insert("name".to_string(), name_value);
        }

        Ok(normalized)
    }

    fn add_properties_to_builder(
        &self,
        mut builder: crate::ObjectBuilder,
        properties: &Map<String, Value>,
    ) -> crate::ObjectBuilder {
        for (key, value) in properties {
            // "name" is already set as the object's canonical name field.
            if key == "name" {
                continue;
            }
            // All schema properties — including "description" and "tags" — are
            // stored uniformly in the properties JSON blob.
            match value {
                Value::String(s) => builder = builder.with_property(key.clone(), s.clone()),
                other => builder = builder.with_json_property(key.clone(), other.clone()),
            }
        }
        builder
    }
}

fn compact_json_object(properties: &Map<String, Value>) -> String {
    compact_json_value(&Value::Object(properties.clone()))
}

fn push_candidate(
    index: &mut HashMap<String, Vec<ResolutionCandidate>>,
    candidate: ResolutionCandidate,
) {
    let candidates = index.entry(candidate.name.clone()).or_default();
    if !candidates
        .iter()
        .any(|existing| existing.id == candidate.id)
    {
        candidates.push(candidate);
    }
}

fn push_source_candidate(
    index: &mut HashMap<ObjectId, Vec<ResolutionCandidate>>,
    source_id: &str,
    candidate: ResolutionCandidate,
) {
    let Ok(source_id) = ObjectId::parse_str(source_id) else {
        return;
    };
    let candidates = index.entry(source_id).or_default();
    if !candidates
        .iter()
        .any(|existing| existing.id == candidate.id)
    {
        candidates.push(candidate);
    }
}

fn sort_and_dedup_candidates(candidates: &mut Vec<ResolutionCandidate>) {
    candidates.sort_by(|a, b| {
        (&a.object_type, &a.name, a.id.to_string()).cmp(&(
            &b.object_type,
            &b.name,
            b.id.to_string(),
        ))
    });
    candidates.dedup_by_key(|candidate| candidate.id);
}

fn resolution_from_candidates(
    reference: &str,
    mut candidates: Vec<ResolutionCandidate>,
) -> NodeResolution {
    sort_and_dedup_candidates(&mut candidates);
    match candidates.as_slice() {
        [] => NodeResolution::Missing {
            reference: reference.to_string(),
        },
        [candidate] => NodeResolution::Unique(candidate.id),
        _ => NodeResolution::Ambiguous {
            reference: reference.to_string(),
            candidates,
        },
    }
}

fn compact_json_value(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "<unserializable>".to_string())
}

fn import_diagnostics_path(data_file: &Path) -> PathBuf {
    let stem = data_file
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("import");
    let safe_stem: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    data_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".u-forge-import-diagnostics")
        .join(format!("{safe_stem}-{timestamp}.jsonl"))
}

fn record_diagnostic_sample(
    diagnostics: &mut BTreeMap<String, ImportDiagnosticSummary>,
    key: String,
    item: String,
) {
    let summary = diagnostics.entry(key).or_default();
    summary.count += 1;
    summary.items.push(item);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{
        EdgeTypeSchema, ObjectTypeSchema, PropertySchema, SchemaDefinition, ValidationRule,
    };
    use serde_json::json;
    use tempfile::TempDir;

    fn create_test_graph() -> (TempDir, KnowledgeGraph) {
        let temp_dir = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp_dir.path()).unwrap();
        (temp_dir, graph)
    }

    fn reject_middle_node(dir: &TempDir) -> Result<()> {
        rusqlite::Connection::open(dir.path().join("knowledge.db"))?.execute_batch(
            "CREATE TRIGGER reject_middle BEFORE INSERT ON nodes WHEN NEW.name = 'Middle'
             BEGIN SELECT RAISE(ABORT, 'rejected middle node'); END;",
        )?;
        Ok(())
    }

    fn source_id(id: u128) -> ObjectId {
        ObjectId(uuid::Uuid::from_u128(id))
    }

    fn node(source: u128, node_type: &str, name: &str) -> JsonEntry {
        JsonEntry::Node {
            id: source_id(source).to_string(),
            node_type: node_type.into(),
            properties: Map::from_iter([("name".into(), json!(name))]),
        }
    }

    #[test]
    fn bulk_and_retry_publish_only_committed_identities() -> Result<()> {
        for reject in [false, true] {
            let (dir, graph) = create_test_graph();
            save_location_schema(&graph);
            let mut nodes = vec![node(1, "npc", "First")];
            if reject {
                reject_middle_node(&dir)?;
                nodes.push(node(2, "location", "Middle"));
            }
            nodes.extend([node(3, "location", "Last"), node(4, "npc", "First")]);

            let mut import = DataIngestion::new(&graph);
            let mut names = HashMap::new();
            let mut sources = HashMap::new();
            let mut types = HashMap::new();
            let token = CancellationToken::new();
            import.create_objects(nodes, &mut names, &mut sources, &mut types, &token)?;

            let rows = graph.get_all_objects()?;
            assert_eq!(rows.len(), 2);
            assert_eq!(import.stats.objects_created, 2);
            assert_eq!(import.stats.objects_reused, 1);
            assert_eq!(import.stats.object_records_skipped, usize::from(reject));
            assert_eq!(import.stats.validation_errors, usize::from(reject));
            assert!(graph.search_pending()?);
            assert_eq!((names.len(), sources.len(), types.len()), (2, 3, 2));
            for row in rows {
                let source = match row.name.as_str() {
                    "First" => 1,
                    "Last" => 3,
                    _ => panic!("unexpected committed row: {}", row.name),
                };
                assert_eq!(types[&row.id], row.object_type);
                let candidate = ResolutionCandidate {
                    id: row.id,
                    object_type: row.object_type,
                    name: row.name.clone(),
                };
                assert_eq!(names[&row.name], [candidate]);
                assert_eq!(sources[&source_id(source)], names[&row.name]);
            }
            assert_eq!(sources[&source_id(4)], names["First"]);
            if reject {
                let diagnostic = &import.validation_diagnostics["object:location:storage"];
                assert_eq!(diagnostic.count, 1);
                assert!(diagnostic.items[0].contains("Middle"));
                assert!(diagnostic.items[0].contains("rejected middle node"));
            }
            let edge = |target| JsonEntry::Edge {
                from: source_id(4).to_string(),
                to: source_id(target).to_string(),
                edge_type: "located_in".into(),
            };
            import.create_relationships(
                vec![edge(3), edge(2)],
                &names,
                &sources,
                &types,
                &mut NameResolutionCache::default(),
                &token,
            )?;
            let edges = graph.get_all_edges()?;
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].from, names["First"][0].id);
            assert_eq!(edges[0].to, names["Last"][0].id);
            assert_eq!(import.stats.relationships_created, 1);
            assert_eq!(import.stats.edge_records_skipped, 1);
        }
        Ok(())
    }

    #[test]
    fn rejected_same_file_identity_never_publishes_its_duplicate() -> Result<()> {
        let (dir, graph) = create_test_graph();
        reject_middle_node(&dir)?;
        let mut import = DataIngestion::new(&graph);
        let mut names = HashMap::new();
        let mut sources = HashMap::new();
        let mut types = HashMap::new();
        import.create_objects(
            vec![node(1, "location", "Middle"), node(2, "location", "Middle")],
            &mut names,
            &mut sources,
            &mut types,
            &CancellationToken::new(),
        )?;
        assert!(graph.get_all_objects()?.is_empty());
        assert!(names.is_empty() && sources.is_empty() && types.is_empty());
        assert_eq!(import.stats.objects_created, 0);
        assert_eq!(import.stats.objects_reused, 0);
        assert_eq!(import.stats.object_records_skipped, 2);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_after_first_commit_keeps_only_committed_writes() -> Result<()> {
        use std::task::{Context, Wake, Waker};

        struct CancelOnCommit(CancellationToken);
        impl Wake for CancelOnCommit {
            fn wake(self: Arc<Self>) {
                self.0.cancel();
            }
        }

        for reject in [false, true] {
            let (dir, graph) = create_test_graph();
            if reject {
                reject_middle_node(&dir)?;
            }
            let path = dir.path().join("cancel.jsonl");
            let entries = [
                node(1, "location", "First"),
                node(2, "location", "First"),
                node(3, "location", "Second"),
                node(4, "location", "Middle"),
                JsonEntry::Edge {
                    from: source_id(2).to_string(),
                    to: source_id(3).to_string(),
                    edge_type: "near".into(),
                },
            ];
            let lines = entries
                .iter()
                .map(serde_json::to_string)
                .collect::<serde_json::Result<Vec<_>>>()?;
            fs::write(&path, lines.join("\n"))?;

            // Register a synchronous wake on the first committed change, not a racing task.
            let token = CancellationToken::new();
            let waker = Waker::from(Arc::new(CancelOnCommit(token.clone())));
            let mut changes = graph.subscribe_changes();
            let mut first_change = std::pin::pin!(changes.recv());
            assert!(
                first_change
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );

            let mut import = DataIngestion::new(&graph);
            let error = import
                .import_json_data_with_cancellation(&path, &token)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("cancelled"));
            let committed = if reject { 1 } else { 3 };
            assert_eq!(graph.get_all_objects()?.len(), committed);
            assert_eq!(import.stats.objects_created, committed);
            assert_eq!(import.stats.objects_reused, 1);
            assert!(graph.get_all_edges()?.is_empty());
            assert!(graph.search_pending()?);
            assert!(import.stats.diagnostics_path.is_none());
            assert!(!dir.path().join(".u-forge-import-diagnostics").exists());

            let first = graph.find_by_name("location", "First")?[0].id;
            let mut retry = DataIngestion::new(&graph);
            retry.import_json_data(&path).await?;
            assert_eq!(retry.stats.objects_created, usize::from(reject));
            assert_eq!(retry.stats.objects_reused, committed + 1);
            assert_eq!(retry.stats.object_records_skipped, usize::from(reject));
            let edges = graph.get_all_edges()?;
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].from, first);
            let sidecar = fs::read_to_string(retry.stats.diagnostics_path.unwrap())?;
            assert_eq!(
                sidecar.matches("object:location:storage").count(),
                usize::from(reject)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn import_preserves_typed_properties_and_counts_committed_facts() {
        let (temp, graph) = create_test_graph();
        let mut ingestion = DataIngestion::new(&graph);

        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"location","properties":{"name":"Terminus","description":"A frontier world","tags":["planet","foundation"]}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"npc","properties":{"name":"Hari Seldon","role":"Mathematician","currentLocation":"Terminus"}}
{"entitytype":"edge","from":"Hari Seldon","to":"Terminus","edgeType":"located_in"}"#;

        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.nodes_parsed, 2);
        assert_eq!(stats.edges_parsed, 1);
        assert_eq!(stats.objects_created, 2);
        assert_eq!(stats.relationships_created, 1);
        assert_eq!(stats.parse_errors, 0);
        assert!(stats.diagnostics_path.is_none());
        let town = &graph.find_by_name("location", "Terminus").unwrap()[0];
        assert_eq!(town.properties["tags"], json!(["planet", "foundation"]));
        assert_eq!(town.properties["description"], "A frontier world");
        // Without a schema, legacy NPCs map to the built-in character type.
        let npc = &graph.find_by_name("character", "Hari Seldon").unwrap()[0];
        assert_eq!(npc.properties["role"], "Mathematician");
    }

    #[tokio::test]
    async fn test_schema_import_drops_unknown_properties() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_property("role".to_string(), PropertySchema::string("role"))
                .with_required_property("name".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon","role":"Mathematician","secret":"psychohistory"}}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.dropped_properties, 1);
        let object = graph
            .find_by_name("npc", "Hari Seldon")
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(object.schema_name.as_deref(), Some("imported_schemas"));
        assert_eq!(
            object.get_property("role").as_deref(),
            Some("Mathematician")
        );
        assert!(object.get_json_property("secret").is_none());
    }

    #[tokio::test]
    async fn test_schema_import_skips_object_missing_required_property() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_property("role".to_string(), PropertySchema::string("role"))
                .with_required_property("name".to_string())
                .with_required_property("role".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"npc","properties":{"name":"Salvor Hardin","role":"Mayor"}}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.validation_errors, 1);
        assert_eq!(stats.object_records_skipped, 1);
        assert_eq!(stats.edge_records_skipped, 0);
        assert!(graph.find_by_name("npc", "Hari Seldon").unwrap().is_empty());
        assert_eq!(graph.get_stats().unwrap().node_count, 1);
    }

    #[tokio::test]
    async fn schema_import_normalizes_values_and_rejects_rule_failures_before_persistence() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "spell".to_string(),
            ObjectTypeSchema::new("spell".to_string(), "Spell".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_property(
                    "level".to_string(),
                    PropertySchema::number("level").with_validation(
                        ValidationRule::new().with_value_range(Some(1.0), Some(5.0)),
                    ),
                )
                .with_required_property("name".to_string())
                .with_required_property("level".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"spell","properties":{"name":"Shield","level":"3"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"spell","properties":{"name":"Impossible","level":"9"}}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.object_records_skipped, 1);
        assert_eq!(stats.validation_errors, 1);
        let shield = graph.find_by_name("spell", "Shield").unwrap().remove(0);
        assert_eq!(shield.get_json_property("level"), Some(&json!(3.0)));
        assert!(
            graph
                .find_by_name("spell", "Impossible")
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_schema_import_skips_unknown_node_type() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "location".to_string(),
            ObjectTypeSchema::new("location".to_string(), "Location".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_required_property("name".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"location","properties":{"name":"Terminus"}}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.validation_errors, 1);
        assert_eq!(stats.object_records_skipped, 1);
        assert_eq!(stats.edge_records_skipped, 0);
        assert!(graph.find_by_name("npc", "Hari Seldon").unwrap().is_empty());
        assert_eq!(graph.get_stats().unwrap().node_count, 1);
    }

    #[tokio::test]
    async fn test_schema_import_skips_unknown_edge_type() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_required_property("name".to_string()),
        );
        schema.add_edge_type(
            "knows".to_string(),
            EdgeTypeSchema::new("knows".to_string(), "knows".to_string())
                .with_source_types(vec!["npc".to_string()])
                .with_target_types(vec!["npc".to_string()]),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"npc","properties":{"name":"Salvor Hardin"}}
{"entitytype":"edge","from":"Hari Seldon","to":"Salvor Hardin","edgeType":"invented"}
{"entitytype":"edge","from":"Hari Seldon","to":"Salvor Hardin","edgeType":"knows"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.relationships_created, 1);
        assert_eq!(stats.validation_errors, 1);
        assert_eq!(stats.object_records_skipped, 0);
        assert_eq!(stats.edge_records_skipped, 1);
        assert_eq!(graph.get_stats().unwrap().edge_count, 1);
    }

    #[tokio::test]
    async fn test_schema_import_skips_disallowed_edge_endpoint() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_required_property("name".to_string()),
        );
        schema.add_object_type(
            "location".to_string(),
            ObjectTypeSchema::new("location".to_string(), "Location".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_required_property("name".to_string()),
        );
        schema.add_edge_type(
            "located_in".to_string(),
            EdgeTypeSchema::new("located_in".to_string(), "location".to_string())
                .with_source_types(vec!["npc".to_string()])
                .with_target_types(vec!["location".to_string()]),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"location","properties":{"name":"Terminus"}}
{"entitytype":"edge","from":"Terminus","to":"Hari Seldon","edgeType":"located_in"}
{"entitytype":"edge","from":"Hari Seldon","to":"Terminus","edgeType":"located_in"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.relationships_created, 1);
        assert_eq!(stats.validation_errors, 1);
        assert_eq!(stats.object_records_skipped, 0);
        assert_eq!(stats.edge_records_skipped, 1);
        assert_eq!(graph.get_stats().unwrap().edge_count, 1);
    }

    #[tokio::test]
    async fn test_import_counts_missing_endpoint_edge_as_skipped() {
        let (_temp_dir, graph) = create_test_graph();
        let mut ingestion = DataIngestion::new(&graph);
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"}}
{"entitytype":"edge","from":"Hari Seldon","to":"Missing Planet","edgeType":"located_in"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.nodes_parsed, 1);
        assert_eq!(stats.edges_parsed, 1);
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.relationships_created, 0);
        assert_eq!(stats.validation_errors, 1);
        assert_eq!(stats.object_records_skipped, 0);
        assert_eq!(stats.edge_records_skipped, 1);
        let diagnostics_path = stats.diagnostics_path.as_ref().unwrap();
        let diagnostics = std::fs::read_to_string(diagnostics_path).unwrap();
        assert!(diagnostics.contains("\"category\":\"validation\""));
        assert!(diagnostics.contains("\"constraint\":\"edge_endpoint_resolves_uniquely\""));
        assert!(diagnostics.contains("Missing Planet"));
    }

    fn save_location_schema(graph: &KnowledgeGraph) {
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        for object_type in ["npc", "location"] {
            schema.add_object_type(
                object_type.to_string(),
                ObjectTypeSchema::new(object_type.to_string(), object_type.to_string())
                    .with_property("name".to_string(), PropertySchema::string("name"))
                    .with_required_property("name".to_string()),
            );
        }
        schema.add_edge_type(
            "located_in".to_string(),
            EdgeTypeSchema::new("located_in".to_string(), "location".to_string())
                .with_source_types(vec!["npc".to_string()])
                .with_target_types(vec!["location".to_string()]),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();
    }

    #[test]
    fn triple_import_cannot_erase_payload_or_partially_commit() -> Result<()> {
        let (_temp, graph) = create_test_graph();
        let a = graph.add_object(ObjectMetadata::new("actor".into(), "A".into()))?;
        let b = graph.add_object(ObjectMetadata::new("actor".into(), "B".into()))?;
        let original =
            Edge::new(a, b, EdgeType::new("calls")).with_metadata("role".into(), "miller".into());
        graph.import_edges(vec![original.clone()])?;
        let batch = vec![
            Edge::new(b, a, EdgeType::new("calls")),
            Edge::new(a, b, EdgeType::new("calls")),
        ];
        assert!(graph.import_edges(batch).is_err());
        assert_eq!(graph.get_all_edges()?, [original]);
        assert!(serde_json::from_value::<JsonEntry>(json!({"entitytype":"edge","from":"A","to":"B","edgeType":"calls","metadata":{"role":"miller"}})).is_err());
        Ok(())
    }

    #[test]
    fn export_refuses_narrative_before_touching_destination() -> Result<()> {
        let (temp, graph) = create_test_graph();
        let from = graph.add_object(ObjectMetadata::new("npc".into(), "Mara".into()))?;
        let to = graph.add_object(ObjectMetadata::new("npc".into(), "Ivo".into()))?;
        graph.import_edges(vec![
            Edge::new(from, to, EdgeType::new("told"))
                .with_metadata("message".into(), "Look beneath the mill".into()),
        ])?;
        let path = temp.path().join("exchange.jsonl");
        fs::write(&path, "keep")?;
        assert!(
            export_json_data(&graph, &path)
                .unwrap_err()
                .to_string()
                .contains("metadata")
        );
        assert_eq!(fs::read_to_string(path)?, "keep");
        Ok(())
    }

    #[tokio::test]
    async fn exchange_preserves_direction_across_same_name_types() -> Result<()> {
        let (temp, source) = create_test_graph();
        let npc = source.add_object(ObjectMetadata::new("npc".into(), "Echo".into()))?;
        let location = source.add_object(ObjectMetadata::new("location".into(), "Echo".into()))?;
        source.connect_objects_weighted_str(npc, location, "located_in", 0.25)?;

        let path = temp.path().join("exchange.jsonl");
        assert_eq!(export_json_data(&source, &path)?, (2, 1));
        let data = fs::read_to_string(&path)?;
        let edge: Value = serde_json::from_str(data.lines().next_back().unwrap())?;
        assert_eq!(
            edge,
            json!({
                "entitytype": "edge", "from": npc, "to": location, "edgeType": "located_in"
            })
        );

        let (_target_dir, target) = create_test_graph();
        save_location_schema(&target);
        let mut reader = DataIngestion::new(&target);
        reader.import_json_data(path).await?;
        assert!(reader.get_stats().diagnostics_path.is_none());
        let edges = target.get_all_edges()?;
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, target.find_by_name("npc", "Echo")?[0].id);
        assert_eq!(edges[0].to, target.find_by_name("location", "Echo")?[0].id);
        assert_eq!(edges[0].edge_type.as_str(), "located_in");
        assert_eq!(edges[0].weight, 1.0);
        Ok(())
    }

    #[tokio::test]
    async fn exchange_uuids_do_not_prevent_same_type_name_collapse() -> Result<()> {
        let (temp, source) = create_test_graph();
        let first = source.add_object(ObjectMetadata::new("npc".into(), "Echo".into()))?;
        let second = source.add_object(ObjectMetadata::new("npc".into(), "Echo".into()))?;
        assert_ne!(first, second);
        let path = temp.path().join("duplicates.jsonl");
        assert_eq!(export_json_data(&source, &path)?, (2, 0));

        let (_target_dir, target) = create_test_graph();
        save_location_schema(&target);
        let mut reader = DataIngestion::new(&target);
        reader.import_json_data(path).await?;
        assert_eq!(reader.get_stats().objects_created, 1);
        assert_eq!(reader.get_stats().objects_reused, 1);
        assert_eq!(target.find_by_name("npc", "Echo")?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn qualified_references_resolve_same_file_cross_type_collisions() {
        let (_temp_dir, graph) = create_test_graph();
        save_location_schema(&graph);

        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Echo"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"location","properties":{"name":"Echo"}}
{"entitytype":"edge","from":"npc:Echo","to":"location:Echo","edgeType":"located_in"}
{"entitytype":"edge","from":"Echo","to":"location:Echo","edgeType":"located_in"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("cross-type.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.objects_created, 2);
        assert_eq!(stats.relationships_created, 1);
        assert_eq!(stats.edge_records_skipped, 1);
        let diagnostics =
            std::fs::read_to_string(stats.diagnostics_path.as_ref().unwrap()).unwrap();
        assert!(diagnostics.contains("\"reason\":\"ambiguous\""));
        assert!(diagnostics.contains("\"object_type\":\"npc\""));
        assert!(diagnostics.contains("\"object_type\":\"location\""));
        assert!(diagnostics.contains("\"id\":"));
    }

    #[tokio::test]
    async fn persisted_ambiguous_name_requires_uuid_qualification() {
        let (_temp_dir, graph) = create_test_graph();
        let source = ObjectMetadata::new("npc".to_string(), "Source".to_string());
        let first = ObjectMetadata::new("npc".to_string(), "Echo".to_string());
        let second = ObjectMetadata::new("location".to_string(), "Echo".to_string());
        graph
            .add_objects(vec![source.clone(), first.clone(), second])
            .unwrap();

        let jsonl = format!(
            "{{\"entitytype\":\"edge\",\"from\":\"{}\",\"to\":\"{}\",\"edgeType\":\"knows\"}}\n\
             {{\"entitytype\":\"edge\",\"from\":\"Source\",\"to\":\"Echo\",\"edgeType\":\"knows\"}}",
            source.id, first.id
        );
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("persisted.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().relationships_created, 1);
        assert_eq!(ingestion.get_stats().edge_records_skipped, 1);
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, source.id);
        assert_eq!(edges[0].to, first.id);
    }

    #[tokio::test]
    async fn unique_literal_known_type_prefix_wins_over_qualification() {
        let (_temp_dir, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_required_property("name".to_string()),
        );
        schema.add_edge_type(
            "knows".to_string(),
            EdgeTypeSchema::new("knows".to_string(), "knows".to_string())
                .with_source_types(vec!["npc".to_string()])
                .with_target_types(vec!["npc".to_string()]),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000201","nodetype":"npc","properties":{"name":"npc:Echo"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000202","nodetype":"npc","properties":{"name":"Echo"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000203","nodetype":"npc","properties":{"name":"Reader"}}
{"entitytype":"edge","from":"npc:Echo","to":"Reader","edgeType":"knows"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("literal-known-prefix.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().relationships_created, 1);
        let literal = graph.find_by_name_only("npc:Echo").unwrap().pop().unwrap();
        let decoy = graph.find_by_name_only("Echo").unwrap().pop().unwrap();
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, literal.id);
        assert_ne!(edges[0].from, decoy.id);
    }

    #[tokio::test]
    async fn unknown_colon_prefix_remains_a_plain_name() {
        let (_temp_dir, graph) = create_test_graph();
        let from = ObjectMetadata::new("npc".to_string(), "Chapter: One".to_string());
        let to = ObjectMetadata::new("npc".to_string(), "Reader".to_string());
        graph.add_objects(vec![from.clone(), to.clone()]).unwrap();

        let jsonl =
            r#"{"entitytype":"edge","from":"Chapter: One","to":"Reader","edgeType":"knows"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("colon-name.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();
        assert_eq!(ingestion.get_stats().relationships_created, 1);
    }

    #[tokio::test]
    async fn known_type_prefix_in_a_unique_literal_name_wins() {
        let (_temp_dir, graph) = create_test_graph();
        let literal = ObjectMetadata::new("location".to_string(), "npc:Echo".to_string());
        let qualified = ObjectMetadata::new("npc".to_string(), "Echo".to_string());
        let target = ObjectMetadata::new("location".to_string(), "Target".to_string());
        graph
            .add_objects(vec![literal.clone(), qualified, target.clone()])
            .unwrap();

        let jsonl = r#"{"entitytype":"edge","from":"npc:Echo","to":"Target","edgeType":"knows"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("known-prefix-literal.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().relationships_created, 1);
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, literal.id);
        assert_eq!(edges[0].to, target.id);
    }

    #[tokio::test]
    async fn same_import_source_uuids_resolve_created_and_reused_nodes() {
        let (_temp_dir, graph) = create_test_graph();
        let reused_target = ObjectMetadata::new("location".to_string(), "Echo".to_string());
        graph.add_object(reused_target.clone()).unwrap();

        let source_uuid = "00000000-0000-0000-0000-000000000001";
        let target_uuid = "00000000-0000-0000-0000-000000000002";
        let jsonl = format!(
            "{{\"entitytype\":\"node\",\"id\":\"{source_uuid}\",\"nodetype\":\"faction\",\"properties\":{{\"name\":\"Echo\"}}}}\n\
             {{\"entitytype\":\"node\",\"id\":\"{target_uuid}\",\"nodetype\":\"location\",\"properties\":{{\"name\":\"Echo\"}}}}\n\
             {{\"entitytype\":\"edge\",\"from\":\"{source_uuid}\",\"to\":\"{target_uuid}\",\"edgeType\":\"knows\"}}"
        );
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("source-uuid.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().objects_created, 1);
        assert_eq!(ingestion.get_stats().objects_reused, 1);
        assert_eq!(ingestion.get_stats().relationships_created, 1);
        let source = graph
            .find_by_name("faction", "Echo")
            .unwrap()
            .pop()
            .unwrap();
        assert_ne!(source.id.to_string(), source_uuid);
        assert_ne!(reused_target.id.to_string(), target_uuid);
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, source.id);
        assert_eq!(edges[0].to, reused_target.id);
    }

    #[tokio::test]
    async fn source_uuid_collision_with_graph_id_is_ambiguous() {
        let (_temp_dir, graph) = create_test_graph();
        let shared_id = ObjectId::parse_str("00000000-0000-0000-0000-000000000301").unwrap();
        let mut persisted = ObjectMetadata::new("location".to_string(), "Persisted".to_string());
        persisted.id = shared_id;
        let target = ObjectMetadata::new("location".to_string(), "Target".to_string());
        graph
            .add_objects(vec![persisted.clone(), target.clone()])
            .unwrap();

        let jsonl = format!(
            "{{\"entitytype\":\"node\",\"id\":\"{shared_id}\",\"nodetype\":\"location\",\"properties\":{{\"name\":\"Imported\"}}}}\n\
             {{\"entitytype\":\"edge\",\"from\":\"{shared_id}\",\"to\":\"Target\",\"edgeType\":\"knows\"}}"
        );
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("source-graph-uuid-collision.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().relationships_created, 0);
        assert_eq!(ingestion.get_stats().edge_records_skipped, 1);
        assert!(graph.get_all_edges().unwrap().is_empty());
        let diagnostics =
            std::fs::read_to_string(ingestion.get_stats().diagnostics_path.as_ref().unwrap())
                .unwrap();
        assert!(diagnostics.contains("\"reason\":\"ambiguous\""));
        assert!(diagnostics.contains(&persisted.id.to_string()));
    }

    #[tokio::test]
    async fn persisted_custom_type_can_qualify_a_reference() {
        let (_temp_dir, graph) = create_test_graph();
        let custom = ObjectMetadata::new("custom_kind".to_string(), "Echo".to_string());
        let collision = ObjectMetadata::new("npc".to_string(), "Echo".to_string());
        let target = ObjectMetadata::new("location".to_string(), "Target".to_string());
        graph
            .add_objects(vec![custom.clone(), collision, target.clone()])
            .unwrap();

        let jsonl =
            r#"{"entitytype":"edge","from":"custom_kind:Echo","to":"Target","edgeType":"knows"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("persisted-custom-type.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        assert_eq!(ingestion.get_stats().relationships_created, 1);
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, custom.id);
        assert_eq!(edges[0].to, target.id);
    }

    #[tokio::test]
    async fn node_extra_top_level_fields_import_like_plain_rows() -> Result<()> {
        let (temp, graph) = create_test_graph();
        save_location_schema(&graph);
        // Desktop sources may add envelope fields beside the node fields. An
        // otherwise valid node must not be dropped for them, and its source
        // UUID alias stays available to edges in this import.
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"location","properties":{"name":"Westhaven"},"provenance":"atlas"}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"npc","properties":{"name":"Mara"}}
{"entitytype":"edge","from":"00000000-0000-0000-0000-000000000002","to":"00000000-0000-0000-0000-000000000001","edgeType":"located_in"}"#;
        let path = temp.path().join("extra-envelope.jsonl");
        fs::write(&path, jsonl)?;

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&path).await?;

        let stats = ingestion.get_stats();
        assert_eq!(stats.parse_errors, 0);
        assert_eq!((stats.nodes_parsed, stats.edges_parsed), (2, 1));
        assert_eq!(stats.objects_created, 2);
        assert_eq!(stats.relationships_created, 1);
        assert!(stats.diagnostics_path.is_none());
        let westhaven = graph.find_by_name("location", "Westhaven")?[0].clone();
        let mara = graph.find_by_name("npc", "Mara")?[0].clone();
        assert_eq!(westhaven.name, "Westhaven");
        let edges = graph.get_all_edges()?;
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, mara.id);
        assert_eq!(edges[0].to, westhaven.id);
        assert_eq!(edges[0].edge_type.as_str(), "located_in");

        // The same rows without the extra field commit identically.
        let (plain_dir, plain) = create_test_graph();
        save_location_schema(&plain);
        let plain_path = plain_dir.path().join("plain.jsonl");
        fs::write(&plain_path, jsonl.replace(r#","provenance":"atlas""#, ""))?;
        let mut plain_ingestion = DataIngestion::new(&plain);
        plain_ingestion.import_json_data(&plain_path).await?;
        let plain_stats = plain_ingestion.get_stats();
        assert_eq!(plain_stats.parse_errors, 0);
        assert_eq!(plain_stats.objects_created, 2);
        assert_eq!(plain_stats.relationships_created, 1);
        let plain_westhaven = plain.find_by_name("location", "Westhaven")?[0].clone();
        let plain_mara = plain.find_by_name("npc", "Mara")?[0].clone();
        assert_eq!(plain_westhaven.name, westhaven.name);
        assert_eq!(plain_westhaven.object_type, westhaven.object_type);
        assert_eq!(plain_westhaven.properties, westhaven.properties);
        let plain_edges = plain.get_all_edges()?;
        assert_eq!(plain_edges.len(), 1);
        assert_eq!(plain_edges[0].edge_type.as_str(), "located_in");
        assert_eq!(
            (plain_edges[0].from, plain_edges[0].to),
            (plain_mara.id, plain_westhaven.id)
        );
        Ok(())
    }

    #[tokio::test]
    async fn extra_top_level_fields_do_not_bypass_property_validation() -> Result<()> {
        let (_temp, graph) = create_test_graph();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "npc".to_string(),
            ObjectTypeSchema::new("npc".to_string(), "NPC".to_string())
                .with_property("name".to_string(), PropertySchema::string("name"))
                .with_property("role".to_string(), PropertySchema::string("role"))
                .with_required_property("name".to_string())
                .with_required_property("role".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();

        // Properties are still validated: an extra envelope field does not
        // rescue a node missing a required property.
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Hari Seldon"},"provenance":"atlas"}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("invalid.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.parse_errors, 0);
        assert_eq!(stats.objects_created, 0);
        assert_eq!(stats.object_records_skipped, 1);
        assert_eq!(stats.validation_errors, 1);
        assert!(graph.find_by_name("npc", "Hari Seldon").unwrap().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn edge_envelope_stays_strict_about_unknown_fields() -> Result<()> {
        let (_temp, graph) = create_test_graph();
        save_location_schema(&graph);
        // Nodes import normally; an edge carrying an unsupported payload field
        // is a parse error and never reaches the graph.
        let jsonl = r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"npc","properties":{"name":"Mara"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"location","properties":{"name":"Westhaven"}}
{"entitytype":"edge","from":"00000000-0000-0000-0000-000000000001","to":"00000000-0000-0000-0000-000000000002","edgeType":"located_in","metadata":{"role":"miller"}}"#;
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("strict-edge.jsonl");
        std::fs::write(&file, jsonl).unwrap();

        let mut ingestion = DataIngestion::new(&graph);
        ingestion.import_json_data(&file).await.unwrap();

        let stats = ingestion.get_stats();
        assert_eq!(stats.parse_errors, 1);
        assert_eq!(stats.objects_created, 2);
        assert_eq!(stats.edges_parsed, 0);
        assert_eq!(stats.relationships_created, 0);
        assert!(graph.get_all_edges().unwrap().is_empty());
        Ok(())
    }
}
