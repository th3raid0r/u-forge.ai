//! The first ordered upgrade adopts either exact unversioned graph catalog.
//! Version 1 is the baseline step, never committed on its own.

use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{HookError, M, Migrations};

#[cfg(test)]
mod tests;

const CITATION_HANDLES: &str = include_str!("migrations/006.sql");
const PROPERTY_VISIBILITY: &str = include_str!("migrations/005.sql");
const ANCHORED_EDGES: &str = include_str!("migrations/004.sql");
const RECEIPTS: &str = include_str!("migrations/003.sql");
const OWNED_CHUNKS: &str = include_str!("migrations/002.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Baseline {
    Empty,
    Legacy,
    OwnedChunks,
    Receipts,
    AnchoredEdges,
    PropertyVisibility,
    Current,
}

impl Baseline {
    pub(super) fn read(conn: &Connection) -> Result<Self> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 if !conn.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? => Ok(Self::Empty),
            0 => Ok(Self::Legacy),
            2 => Ok(Self::OwnedChunks),
            3 => Ok(Self::Receipts),
            4 => Ok(Self::AnchoredEdges),
            5 => Ok(Self::PropertyVisibility),
            6 => Ok(Self::Current),
            _ => bail!("Unsupported graph schema version {version}"),
        }
    }

    pub(super) fn migrate(
        self,
        conn: &mut Connection,
        embedding_dimensions: usize,
        high_quality_embedding_dimensions: usize,
    ) -> Result<()> {
        let (reference, legacy) =
            reference_schema(embedding_dimensions, high_quality_embedding_dimensions)?;
        if self != Self::Current {
            let expected = LegacyCatalog::new(&reference)?;
            reference.execute_batch(OWNED_CHUNKS)?;
            let v2 = catalog(&reference)?;
            reference.execute_batch(RECEIPTS)?;
            let v3 = catalog(&reference)?;
            reference.execute_batch(ANCHORED_EDGES)?;
            let v4 = catalog(&reference)?;
            reference.execute_batch(PROPERTY_VISIBILITY)?;
            let v5 = catalog(&reference)?;
            Migrations::new(vec![
                // Check *inside* the same transaction as the table copy and version
                // write. No guessing how to complete an unfamiliar partial schema.
                M::up_with_hook("", move |tx: &Transaction| {
                    if self == Self::Empty {
                        if tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? {
                            return Err(HookError::Hook("Graph changed during creation".into()));
                        }
                        tx.execute_batch(&legacy)?;
                    } else if let Some(journal) = expected
                        .journal_to_add(tx)
                        .map_err(|err| HookError::Hook(err.to_string()))?
                    {
                        tx.execute_batch(journal)?;
                    }
                    Ok(())
                }),
                M::up(OWNED_CHUNKS).foreign_key_check(),
                M::up_with_hook("", move |tx: &Transaction| {
                    if catalog(tx)? != v2 {
                        return Err(HookError::Hook("Unrecognized version 2 graph".into()));
                    }
                    tx.execute_batch(RECEIPTS)?;
                    Ok(())
                }),
                M::up_with_hook("", move |tx: &Transaction| {
                    if catalog(tx)? != v3 {
                        return Err(HookError::Hook("Unrecognized version 3 graph".into()));
                    }
                    tx.execute_batch(ANCHORED_EDGES)?;
                    Ok(())
                })
                .foreign_key_check(),
                M::up_with_hook("", move |tx: &Transaction| {
                    if catalog(tx)? != v4 {
                        return Err(HookError::Hook("Unrecognized version 4 graph".into()));
                    }
                    tx.execute_batch(PROPERTY_VISIBILITY)?;
                    Ok(())
                }),
                M::up_with_hook("", move |tx: &Transaction| {
                    if catalog(tx)? != v5 {
                        return Err(HookError::Hook("Unrecognized version 5 graph".into()));
                    }
                    tx.execute_batch(CITATION_HANDLES)?;
                    // Stable order for collisions, independent of physical row layout.
                    let mut nodes =
                        tx.prepare("SELECT id, object_type, name FROM nodes ORDER BY id")?;
                    let mut rows = nodes.query([])?;
                    while let Some(row) = rows.next()? {
                        crate::graph::citations::assign(
                            tx,
                            &row.get::<_, String>(0)?,
                            &row.get::<_, String>(1)?,
                            &row.get::<_, String>(2)?,
                        )?;
                    }
                    Ok(())
                }),
            ])
            .to_latest(conn)?;
        } else {
            reference.execute_batch(OWNED_CHUNKS)?;
            reference.execute_batch(RECEIPTS)?;
            reference.execute_batch(ANCHORED_EDGES)?;
            reference.execute_batch(PROPERTY_VISIBILITY)?;
        }
        reference.execute_batch(CITATION_HANDLES)?;
        // A concurrent opener can initialize the world after our empty check,
        // making to_latest a no-op. Verify the actual DDL, including vec0 widths.
        verify_current(conn, &reference)
    }
}

impl super::KnowledgeGraphStorage {
    /// Validate a pinned snapshot without upgrading it. Returns whether the
    /// import journal is present; only the exact v0.1.1 catalog lacks it.
    pub fn validate_checkpoint_catalog(
        snapshot: &Transaction<'_>,
        standard: usize,
        high_quality: usize,
    ) -> Result<bool> {
        let baseline = Baseline::read(snapshot)?;
        super::register_sqlite_vec();
        let (reference, _) = reference_schema(standard, high_quality)?;
        match baseline {
            Baseline::Empty => bail!("Empty graph cannot be checkpointed"),
            Baseline::Legacy => Ok(LegacyCatalog::new(&reference)?
                .journal_to_add(snapshot)?
                .is_none()),
            Baseline::OwnedChunks
            | Baseline::Receipts
            | Baseline::AnchoredEdges
            | Baseline::PropertyVisibility
            | Baseline::Current => {
                reference.execute_batch(OWNED_CHUNKS)?;
                if baseline != Baseline::OwnedChunks {
                    reference.execute_batch(RECEIPTS)?;
                }
                if matches!(
                    baseline,
                    Baseline::AnchoredEdges | Baseline::PropertyVisibility | Baseline::Current
                ) {
                    reference.execute_batch(ANCHORED_EDGES)?;
                }
                if matches!(baseline, Baseline::PropertyVisibility | Baseline::Current) {
                    reference.execute_batch(PROPERTY_VISIBILITY)?;
                }
                if baseline == Baseline::Current {
                    reference.execute_batch(CITATION_HANDLES)?;
                }
                verify_current(snapshot, &reference)?;
                Ok(true)
            }
        }
    }
}

impl super::VectorLaneDescriptor {
    /// Recreate only the selected virtual table using the same canonical
    /// definition as open/checkpoint. Its delete trigger belongs to chunks.
    pub(in crate::graph) fn replace_table(
        self,
        tx: &Transaction<'_>,
        dimensions: usize,
    ) -> Result<()> {
        let (reference, _) = reference_schema(dimensions, dimensions)?;
        let ddl: String = reference.query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1",
            [self.table],
            |row| row.get(0),
        )?;
        tx.execute(&format!("DROP TABLE {}", self.table), [])?;
        tx.execute(&ddl, [])?;
        ensure!(
            tx.execute(
                "UPDATE schema_metadata SET value=?1 WHERE key=?2",
                [dimensions.to_string(), format!("{}_dims", self.table)],
            )? == 1,
            "Missing lane width"
        );
        Ok(())
    }
}

fn reference_schema(
    embedding_dimensions: usize,
    high_quality_embedding_dimensions: usize,
) -> Result<(Connection, String)> {
    let legacy = format!(
        include_str!("migrations/001.sql"),
        embedding_dimensions = embedding_dimensions,
        high_quality_embedding_dimensions = high_quality_embedding_dimensions,
    );
    // Let the pinned SQLite and extensions canonicalize DDL, including
    // shadow tables. No CREATE IF NOT EXISTS against a populated world.
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(&legacy)?;
    Ok((reference, legacy))
}

fn verify_current(conn: &Connection, reference: &Connection) -> Result<()> {
    ensure!(
        catalog(conn)? == catalog(reference)?,
        "Unrecognized graph schema or vector table dimensions"
    );
    Ok(())
}

#[derive(Clone)]
struct LegacyCatalog {
    full: Vec<String>,
    journal: String,
}

impl LegacyCatalog {
    fn new(reference: &Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            full: catalog(reference)?,
            journal: reference.query_row(
                "SELECT sql FROM sqlite_schema WHERE type='table' AND name='pending_import_index'",
                [],
                |r| r.get(0),
            )?,
        })
    }

    // 31acc767 and 35eac3e differ by exactly this one definition. Compare
    // the entire catalog in either case; SQL to execute comes only from 001.
    fn journal_to_add(&self, conn: &Connection) -> Result<Option<&str>> {
        let actual = catalog(conn)?;
        if actual == self.full {
            Ok(None)
        } else {
            let release = self.full.iter().filter(|sql| **sql != self.journal);
            ensure!(
                actual.iter().eq(release),
                "Unrecognized legacy graph schema"
            );
            Ok(Some(&self.journal))
        }
    }
}

/// Internal statistics and autoindexes aren't graph DDL. Constraints creating
/// autoindexes are already part of their table definitions.
fn catalog(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare(
        "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*'
         ORDER BY type, name",
    )?
    .query_map([], |row| row.get(0))?
    .collect()
}
