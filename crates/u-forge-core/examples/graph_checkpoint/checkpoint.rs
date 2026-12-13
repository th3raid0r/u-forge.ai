//! Format 1: one sealed SQLite image, with a manifest published last.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::Path,
};
use tempfile::{NamedTempFile, TempPath};
use u_forge_core::{KnowledgeGraph, StorageConfig};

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

#[derive(Debug, Serialize)]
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
}

// Recompute the entire allowlist on restore. No path or setting from JSON is
// ever passed to SQLite, and no desktop configuration is serialized.
fn manifest(image: &Path, settings: &Widths) -> Result<Value> {
    let mut digest = Sha256::new();
    io::copy(&mut File::open(image)?, &mut digest)?;
    Ok(json!({
        "version": 1,
        "graph": {"file": IMAGE, "sha256": format!("{:x}", digest.finalize()),
                  "authoritative": AUTHORITATIVE, "pending_work": ["pending_import_index"]},
        "storage": settings,
        "derived_indexes": {"copied": INDEXES, "rebuilt": []},
        "sidecars": {
            "included": [],
            "excluded": ["chat_history.db", "chat_history.db-wal", "chat_history.db-shm",
                         "chat_history.db-journal", "workspace-ui.json"],
            "handled_by_sqlite": ["knowledge.db-wal", "knowledge.db-shm", "knowledge.db-journal"]
        }
    }))
}

fn settings(db: &Connection) -> Result<Widths> {
    for table in AUTHORITATIVE
        .iter()
        .chain(INDEXES)
        .chain([&"pending_import_index"])
    {
        db.query_row(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1",
            [table],
            |_| Ok(()),
        )
        .with_context(|| format!("missing graph table {table}"))?;
    }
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
    Ok(Widths {
        embedding_dimensions: width("chunks_vec_dims")?,
        high_quality_embedding_dimensions: width("chunks_vec_hq_dims")?,
    })
}

fn transfer(
    source: &Path,
    stage: &Path,
    declared: Option<Value>,
    mut on_progress: impl FnMut() -> Result<()>,
) -> Result<Widths> {
    let mut input = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .context("open existing source read-only")?;
    let mut output = Connection::open(stage.join(GRAPH))?;
    let widths;
    {
        // Pin a single read snapshot, including committed WAL frames. Never
        // checkpoint the writer or restart indefinitely if another lock wins.
        let snapshot = input.transaction()?;
        widths = settings(&snapshot)?;
        if let Some(declared) = declared {
            ensure!(
                declared == manifest(source, &widths)?,
                "checkpoint digest or manifest mismatch"
            );
        }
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
    Ok(widths)
}

pub fn run(
    action: Action,
    source: &Path,
    destination: &Path,
    on_progress: impl FnMut() -> Result<()>,
) -> Result<Widths> {
    let source = source.canonicalize().context("missing source directory")?;
    let parent = destination
        .parent()
        .context("expected a fresh destination directory")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure!(
        !parent.canonicalize()?.starts_with(&source),
        "destination must be outside the source"
    );
    let (input, output) = match action {
        Action::Backup => (GRAPH, IMAGE),
        Action::Restore => (IMAGE, GRAPH),
    };
    let input = source.join(input);
    let declared = if matches!(action, Action::Restore) {
        ensure!(
            fs::read_dir(&source)?.count() == 2,
            "expected only manifest.json and snapshot.sqlite"
        );
        let value: Value = serde_json::from_reader(File::open(source.join(MANIFEST))?)?;
        ensure!(value["version"] == 1, "unsupported checkpoint format");
        Some(value)
    } else {
        None
    };

    // Reserve a *new* directory atomically. An interrupted operation may leave
    // debris here, but never a partial manifest or a partial working graph.
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(destination)
        .context("destination must be a new directory")?;
    let stage = tempfile::tempdir_in(destination.canonicalize()?)?;
    let widths = transfer(&input, stage.path(), declared, on_progress)?;
    let staged = TempPath::try_from_path(stage.path().join(GRAPH))?;
    if matches!(action, Action::Restore) {
        // Only the isolated restore can go through the ordinary graph opener.
        // Never invoke CREATE IF NOT EXISTS against the original or checkpoint.
        let graph = widths.open(stage.path())?;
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
        serde_json::to_writer_pretty(&mut marker, &manifest(&published, &widths)?)?;
        marker.as_file().sync_all()?;
        marker.persist_noclobber(destination.join(MANIFEST))?;
    }
    Ok(widths)
}

#[cfg(test)]
mod tests;
