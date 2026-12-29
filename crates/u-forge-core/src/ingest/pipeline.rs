//! High-level ingestion pipeline.
//!
//! [`setup_and_index`] is the canonical way to bootstrap a [`KnowledgeGraph`]
//! with schemas, data, and FTS5 text chunks in a single call.

use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tracing::{info, warn};

use crate::graph::handoff::is_world_manifest;
use crate::ingest::DataIngestion;
use crate::queue::CancellationToken;
use crate::schema::SchemaIngestion;
use crate::{KnowledgeGraph, PreviousSchemas, SchemaPreview};

/// Outcome of a [`setup_and_index`] call.
#[derive(Debug, Default)]
pub struct SetupResult {
    /// `true` when data was actually imported (vs. loaded from an existing DB).
    pub fresh_import: bool,
    /// Number of objects created during import (0 when `fresh_import` is false).
    pub objects_created: usize,
    /// Number of parsed node records that matched existing objects and were reused.
    pub objects_reused: usize,
    /// Number of relationships created during import.
    pub relationships_created: usize,
    /// Number of node records skipped during import.
    pub object_records_skipped: usize,
    /// Number of edge records skipped during import.
    pub edge_records_skipped: usize,
    /// Number of JSON properties dropped because they were not declared in the loaded schema.
    pub dropped_properties: usize,
    /// Number of import records skipped because they failed loaded-schema validation.
    pub validation_errors: usize,
    /// JSONL file containing all skipped, reused, and dropped import diagnostics.
    pub diagnostics_path: Option<PathBuf>,
    /// Number of FTS5 text chunks indexed.
    pub chunks_indexed: usize,
}

/// Import data and index for FTS5 — schema loading is intentionally omitted.
///
/// Use this when schemas are already present. Unlike [`setup_and_index`] this
/// always runs (no `node_count > 0` guard) so the caller controls whether to
/// clear first.
pub async fn import_data_only<P: AsRef<Path>>(
    graph: &KnowledgeGraph,
    data_file: P,
) -> Result<SetupResult> {
    import_data_only_with_cancellation(graph, data_file, CancellationToken::new()).await
}

/// Import data and build FTS indexes under one parent cancellation token.
pub async fn import_data_only_with_cancellation<P: AsRef<Path>>(
    graph: &KnowledgeGraph,
    data_file: P,
    cancellation: CancellationToken,
) -> Result<SetupResult> {
    let data_file = data_file.as_ref();
    info!(
        data_file = %data_file.display(),
        "Importing data (schema loading omitted)"
    );
    import_loaded_data(graph, data_file, &cancellation).await
}

/// Load schemas, import data, and index for FTS5 without the populated-graph guard.
///
/// Use this for user-initiated imports where the selected schema directory is
/// authoritative and must be loaded before validating the data file.
pub async fn import_schemas_and_data(
    graph: &KnowledgeGraph,
    schema_dir: &Path,
    data_file: &Path,
) -> Result<SetupResult> {
    import_schemas_and_data_with_cancellation(
        graph,
        schema_dir,
        data_file,
        CancellationToken::new(),
    )
    .await
}

/// Load schemas and import data under one parent cancellation token.
pub async fn import_schemas_and_data_with_cancellation(
    graph: &KnowledgeGraph,
    schema_dir: &Path,
    data_file: &Path,
    cancellation: CancellationToken,
) -> Result<SetupResult> {
    if is_world_manifest(data_file) {
        return setup_starter(graph, schema_dir, data_file, &cancellation).await;
    }
    load_schemas_into_graph(graph, schema_dir, true, &cancellation).await?;
    import_loaded_data(graph, data_file, &cancellation).await
}

/// The outer result reports whether activation committed. After that point,
/// indexing or a separate custom JSONL import can still fail. The selected
/// starter's facts, unlike a custom import, commit with the rules.
pub async fn create_world(
    graph: &KnowledgeGraph,
    preview: &SchemaPreview,
    data: Option<&Path>,
    token: &CancellationToken,
) -> Result<(PreviousSchemas, Result<Option<SetupResult>>)> {
    anyhow::ensure!(
        preview.is_bootstrap(),
        "Universe creation requires an empty graph"
    );
    if let Some(manifest) = data.filter(|p| is_world_manifest(p)) {
        let (previous, summary) = graph.activate_bundled_world(preview, manifest, token)?;
        return Ok((previous, index_handoff(graph, summary, token).map(Some)));
    }
    let previous = graph.activate_schemas(preview, token)?;
    let stats = match data {
        Some(file) => import_loaded_data(graph, file, token).await.map(Some),
        None => Ok(None),
    };
    Ok((previous, stats))
}

/// Restore a selected local handoff into a pristine desktop graph, atomically
/// activating its rules with its facts. Search projection happens after commit.
pub fn import_world_handoff(
    graph: &KnowledgeGraph,
    manifest: &Path,
    token: &CancellationToken,
) -> Result<(PreviousSchemas, Result<SetupResult>)> {
    let (previous, summary) = graph.activate_world_handoff(manifest, token)?;
    Ok((previous, index_handoff(graph, summary, token)))
}

fn index_handoff(
    graph: &KnowledgeGraph,
    summary: crate::graph::handoff::Summary,
    token: &CancellationToken,
) -> Result<SetupResult> {
    let chunks_indexed = graph.storage.project_pending_chunks(token)?;
    Ok(SetupResult {
        fresh_import: true,
        objects_created: summary.node_count,
        relationships_created: summary.edge_count,
        chunks_indexed,
        ..Default::default()
    })
}

async fn setup_starter(
    graph: &KnowledgeGraph,
    schema_dir: &Path,
    manifest: &Path,
    token: &CancellationToken,
) -> Result<SetupResult> {
    token.check_cancelled()?;
    let preview =
        graph.preview_imported_schemas(SchemaIngestion::load_import_directory(schema_dir)?)?;
    let (_, stats) = create_world(graph, &preview, Some(manifest), token).await?;
    stats?.ok_or_else(|| anyhow::anyhow!("Expected starter data"))
}

async fn import_loaded_data<P: AsRef<Path>>(
    graph: &KnowledgeGraph,
    data_file: P,
    cancellation: &CancellationToken,
) -> Result<SetupResult> {
    let data_file = data_file.as_ref();
    anyhow::ensure!(
        !is_world_manifest(data_file),
        "Use Import Schema/Universe → Import Universe Handoff… for handoffs. Import Data accepts JSONL only."
    );
    info!(data_file = %data_file.display(), "Importing data");
    let import_start = Instant::now();
    let mut ingestion = DataIngestion::new(graph);
    ingestion
        .import_json_data_with_cancellation(data_file, cancellation)
        .await?;
    let import_duration_ms = import_start.elapsed().as_millis() as u64;
    let stats = ingestion.get_stats();
    let objects_created = stats.objects_created;
    let objects_reused = stats.objects_reused;
    let relationships_created = stats.relationships_created;
    let object_records_skipped = stats.object_records_skipped;
    let edge_records_skipped = stats.edge_records_skipped;
    let dropped_properties = stats.dropped_properties;
    let validation_errors = stats.validation_errors;
    let diagnostics_path = stats.diagnostics_path.clone();
    info!(
        objects_created,
        objects_reused,
        relationships_created,
        object_records_skipped,
        edge_records_skipped,
        dropped_properties,
        validation_errors,
        diagnostics_path = diagnostics_path
            .as_ref()
            .map(|path| path.display().to_string())
            .as_deref()
            .unwrap_or("<none>"),
        duration_ms = import_duration_ms,
        "Data imported"
    );

    let chunks_indexed = graph.storage.project_pending_chunks(cancellation)?;

    Ok(SetupResult {
        fresh_import: true,
        objects_created,
        objects_reused,
        relationships_created,
        object_records_skipped,
        edge_records_skipped,
        dropped_properties,
        validation_errors,
        diagnostics_path,
        chunks_indexed,
    })
}

/// Load schemas, import data, and index all objects for FTS5 full-text search.
///
/// The caller is responsible for opening the [`KnowledgeGraph`] and calling
/// [`KnowledgeGraph::clear_all`] beforehand if a fresh start is desired.
///
/// If the graph already contains data (`node_count > 0`), the import is skipped
/// and `SetupResult::fresh_import` is `false`.
///
/// Schema load failures are logged as warnings and do not abort the pipeline.
/// Data import failures propagate as errors.
pub async fn setup_and_index(
    graph: &KnowledgeGraph,
    schema_dir: &str,
    data_file: &str,
) -> Result<SetupResult> {
    setup_and_index_with_cancellation(graph, schema_dir, data_file, CancellationToken::new()).await
}

/// Load schemas, import data, and index FTS under one parent token.
pub async fn setup_and_index_with_cancellation(
    graph: &KnowledgeGraph,
    schema_dir: &str,
    data_file: &str,
    cancellation: CancellationToken,
) -> Result<SetupResult> {
    cancellation.check_cancelled()?;
    let pre_stats = graph.get_stats()?;
    if pre_stats.node_count > 0 {
        info!(
            nodes = pre_stats.node_count,
            chunks = pre_stats.chunk_count,
            "Graph already populated — skipping import"
        );
        return Ok(SetupResult {
            fresh_import: false,
            objects_created: 0,
            objects_reused: 0,
            relationships_created: 0,
            object_records_skipped: 0,
            edge_records_skipped: 0,
            dropped_properties: 0,
            validation_errors: 0,
            diagnostics_path: None,
            chunks_indexed: graph.storage.project_pending_chunks(&cancellation)?,
        });
    }

    // ── Schemas ──────────────────────────────────────────────────────────────

    if is_world_manifest(Path::new(data_file)) {
        return setup_starter(
            graph,
            Path::new(schema_dir),
            Path::new(data_file),
            &cancellation,
        )
        .await;
    }
    load_schemas_into_graph(graph, Path::new(schema_dir), false, &cancellation).await?;

    // ── Data import ─────────────────────────────────────────────────────────

    import_loaded_data(graph, data_file, &cancellation).await
}

async fn load_schemas_into_graph(
    graph: &KnowledgeGraph,
    schema_dir: &Path,
    require_success: bool,
    cancellation: &CancellationToken,
) -> Result<()> {
    cancellation.check_cancelled()?;
    info!(schema_dir = %schema_dir.display(), "Loading schemas");
    match SchemaIngestion::load_import_directory(schema_dir) {
        Ok(schema_def) => {
            let count = schema_def.object_types.len();
            let result = graph
                .preview_imported_schemas(schema_def)
                .and_then(|preview| graph.activate_schemas(&preview, cancellation));
            match result {
                Ok(_) => info!(count, "Schema types loaded"),
                Err(e) if require_success => return Err(e),
                Err(e) => warn!(%e, "Could not save schemas"),
            }
        }
        Err(e) if require_success => return Err(e),
        Err(e) => warn!(%e, schema_dir = %schema_dir.display(), "Could not load schemas"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn cancelled_import_performs_no_graph_or_index_writes() {
        let graph_dir = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(graph_dir.path()).unwrap();
        let input_dir = TempDir::new().unwrap();
        let input = input_dir.path().join("cancelled-import.jsonl");
        std::fs::write(
            &input,
            r#"{"entitytype":"node","id":"source-1","nodetype":"location","properties":{"name":"Never Written"}}"#,
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = import_data_only_with_cancellation(&graph, &input, cancellation)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("cancelled"));
        let stats = graph.get_stats().unwrap();
        assert_eq!(stats.node_count, 0);
        assert_eq!(stats.chunk_count, 0);
    }
}
