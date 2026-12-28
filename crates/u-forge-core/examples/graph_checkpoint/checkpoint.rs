//! Format 1: one sealed SQLite image, with a manifest published last.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::Path,
};
use tempfile::{NamedTempFile, TempPath};
use u_forge_core::{KnowledgeGraph, KnowledgeGraphStorage, StorageConfig};

const GRAPH: &str = "knowledge.db";
const IMAGE: &str = "snapshot.sqlite";
const MANIFEST: &str = "manifest.json";
const AUTHORITATIVE: &[&str] = &[
    "nodes",
    "edges",
    "schemas",
    "chunks",
    "node_positions",
    "schema_metadata",
];
const INDEXES: &[&str] = &["chunks_fts", "chunks_vec", "chunks_vec_hq"];

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Widths {
    pub embedding_dimensions: usize,
    pub high_quality_embedding_dimensions: usize,
}

impl Widths {
    fn open(&self, path: &Path) -> Result<KnowledgeGraph> {
        KnowledgeGraph::with_storage_config(&StorageConfig {
            db_path: path.to_owned(),
            embedding_dimensions: self.embedding_dimensions,
            high_quality_embedding_dimensions: self.high_quality_embedding_dimensions,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Backup,
    Restore,
    /// Verify and publish the source format without invoking a migrating opener.
    RestoreOriginal,
}

#[derive(PartialEq)]
struct Snapshot {
    widths: Widths,
    has_import_journal: bool,
    has_receipts: bool,
    has_citation_handles: bool,
}

// Recompute the entire allowlist on restore. No path or setting from JSON is
// ever passed to SQLite, and no desktop configuration is serialized.
fn manifest(image: &Path, snapshot: &Snapshot) -> Result<Value> {
    let pending_work: &[&str] = if snapshot.has_import_journal {
        &["pending_import_index"]
    } else {
        &[]
    };
    let mut authoritative = AUTHORITATIVE.to_vec();
    if snapshot.has_receipts {
        authoritative.push("mutation_receipts");
    }
    if snapshot.has_citation_handles {
        authoritative.push("citation_handles");
    }
    let mut digest = Sha256::new();
    io::copy(&mut File::open(image)?, &mut digest)?;
    Ok(json!({
        "version": 1,
        "graph": {"file": IMAGE, "sha256": format!("{:x}", digest.finalize()),
                  "authoritative": authoritative, "pending_work": pending_work},
        "storage": snapshot.widths,
        "derived_indexes": {"copied": INDEXES, "rebuilt": []},
        "sidecars": {
            "included": [],
            "excluded": ["chat_history.db", "chat_history.db-wal", "chat_history.db-shm",
                         "chat_history.db-journal", "workspace-ui.json"],
            "handled_by_sqlite": ["knowledge.db-wal", "knowledge.db-shm", "knowledge.db-journal"]
        }
    }))
}

fn verify_checkpoint(directory: &Path) -> Result<Snapshot> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file()
                && matches!(entry.file_name().to_str(), Some(IMAGE | MANIFEST)),
            "expected only manifest.json and snapshot.sqlite"
        );
    }
    let declared: Value = serde_json::from_reader(File::open(directory.join(MANIFEST))?)?;
    ensure!(declared["version"] == 1, "unsupported checkpoint format");
    let widths =
        serde_json::from_value(declared["storage"].clone()).context("missing storage settings")?;
    let declares = |table: &str| {
        declared["graph"]["authoritative"]
            .as_array()
            .is_some_and(|tables| tables.contains(&json!(table)))
    };
    let snapshot = Snapshot {
        widths,
        has_receipts: declares("mutation_receipts"),
        has_citation_handles: declares("citation_handles"),
        has_import_journal: declared["graph"]["pending_work"] == json!(["pending_import_index"]),
    };
    // Verify the sealed bytes before SQLite opens the file. In particular, do
    // not close an independent file descriptor over a SQLite read transaction.
    ensure!(
        declared == manifest(&directory.join(IMAGE), &snapshot)?,
        "checkpoint digest or manifest mismatch"
    );
    Ok(snapshot)
}

fn settings(db: &rusqlite::Transaction<'_>) -> Result<Snapshot> {
    let width = |key: &str| -> Result<usize> {
        let value: String = db
            .query_row(
                "SELECT value FROM schema_metadata WHERE key=?1",
                [key],
                |r| r.get(0),
            )
            .with_context(|| format!("missing {key}"))?;
        let width = value.parse().with_context(|| format!("invalid {key}"))?;
        ensure!(width > 0, "invalid {key}");
        Ok(width)
    };
    let widths = Widths {
        embedding_dimensions: width("chunks_vec_dims")?,
        high_quality_embedding_dimensions: width("chunks_vec_hq_dims")?,
    };
    let has_import_journal = KnowledgeGraphStorage::validate_checkpoint_catalog(
        db,
        widths.embedding_dimensions,
        widths.high_quality_embedding_dimensions,
    )?;
    Ok(Snapshot {
        widths,
        has_import_journal,
        has_receipts: db.table_exists(None, "mutation_receipts")?,
        has_citation_handles: db.table_exists(None, "citation_handles")?,
    })
}

fn transfer(
    source: &Path,
    stage: &Path,
    expected: Option<Snapshot>,
    mut on_progress: impl FnMut() -> Result<()>,
) -> Result<Snapshot> {
    let mut input = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .context("open existing source read-only")?;
    let mut output;
    let actual;
    {
        // Pin a single read snapshot, including committed WAL frames. Never
        // checkpoint the writer or restart indefinitely if another lock wins.
        let snapshot = input.transaction()?;
        actual = settings(&snapshot)?;
        if let Some(expected) = expected {
            ensure!(
                expected == actual,
                "checkpoint settings or pending work differ from graph"
            );
        }
        output = Connection::open(stage.join(GRAPH))?;
        let backup = Backup::new(&snapshot, &mut output)?;
        loop {
            match backup.step(32)? {
                StepResult::Done => break,
                StepResult::More => on_progress()?,
                _ => {
                    bail!("SQLite backup busy or locked; stop writers and retry in a new directory")
                }
            }
        }
    }
    let mode: String = output.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    ensure!(mode == "delete", "cannot seal a standalone SQLite image");
    let check: String = output.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(check == "ok", "SQLite integrity check failed");
    ensure!(
        !output.prepare("PRAGMA foreign_key_check")?.exists([])?,
        "graph contains broken foreign keys"
    );
    Ok(actual)
}

// Reserve a *new* directory atomically. An interrupted operation may leave
// debris here, but never a partial manifest or a partial working graph.
fn reserve_destination(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .context("expected a fresh destination directory")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure!(
        !parent.canonicalize()?.starts_with(source),
        "destination must be outside the source"
    );
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(destination)
        .context("destination must be a new directory")
}

pub fn run(
    action: Action,
    source: &Path,
    destination: &Path,
    on_progress: impl FnMut() -> Result<()>,
) -> Result<Widths> {
    let source = source.canonicalize().context("missing source directory")?;
    let (input, output, expected) = match action {
        Action::Backup => (GRAPH, IMAGE, None),
        Action::Restore | Action::RestoreOriginal => {
            (IMAGE, GRAPH, Some(verify_checkpoint(&source)?))
        }
    };
    reserve_destination(&source, destination)?;
    let stage = tempfile::tempdir_in(destination.canonicalize()?)?;
    let snapshot = transfer(&source.join(input), stage.path(), expected, on_progress)?;
    let staged = TempPath::try_from_path(stage.path().join(GRAPH))?;
    if matches!(action, Action::Restore) {
        // Only the isolated restore can go through the ordinary graph opener.
        // Never invoke CREATE IF NOT EXISTS against the original or checkpoint.
        let graph = snapshot.widths.open(stage.path())?;
        graph.get_stats()?;
        graph.search_chunks_fts("checkpoint", 1)?;
        drop(graph);
        ensure!(
            !stage.path().join("knowledge.db-wal").try_exists()?,
            "restored graph still has an outstanding WAL"
        );
    }
    File::open(&staged)?.sync_all()?;
    let published = destination.join(output);
    staged.persist_noclobber(&published)?;
    stage.close()?;
    if matches!(action, Action::Backup) {
        let mut marker = NamedTempFile::new_in(destination)?;
        serde_json::to_writer_pretty(&mut marker, &manifest(&published, &snapshot)?)?;
        marker.as_file().sync_all()?;
        marker.persist_noclobber(destination.join(MANIFEST))?;
    }
    Ok(snapshot.widths)
}

#[cfg(test)]
mod tests;
