//! The first ordered upgrade adopts the exact unversioned graph schema.
//! Version 1 is the baseline step, never committed on its own.

use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{HookError, M, Migrations};

#[cfg(test)]
mod tests;

const OWNED_CHUNKS: &str = include_str!("migrations/002.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Baseline {
    Empty,
    Legacy,
    Current,
}

impl Baseline {
    pub(super) fn read(conn: &Connection) -> Result<Self> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 if !conn.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? => Ok(Self::Empty),
            0 => Ok(Self::Legacy),
            2 => Ok(Self::Current),
            _ => bail!("Unsupported graph schema version {version}"),
        }
    }

    pub(super) fn migrate(
        self,
        conn: &mut Connection,
        embedding_dimensions: usize,
        high_quality_embedding_dimensions: usize,
    ) -> Result<()> {
        let legacy = format!(
            include_str!("migrations/001.sql"),
            embedding_dimensions = embedding_dimensions,
            high_quality_embedding_dimensions = high_quality_embedding_dimensions,
        );
        // Let the pinned SQLite and extensions canonicalize DDL, including
        // shadow tables. No CREATE IF NOT EXISTS against a populated world.
        let reference = Connection::open_in_memory()?;
        reference.execute_batch(&legacy)?;
        if self != Self::Current {
            let expected = catalog(&reference)?;
            Migrations::new(vec![
                // Check *inside* the same transaction as the table copy and version
                // write. No guessing how to complete an unfamiliar partial schema.
                M::up_with_hook("", move |tx: &Transaction| {
                    if self == Self::Empty {
                        if tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? {
                            return Err(HookError::Hook("Graph changed during creation".into()));
                        }
                        tx.execute_batch(&legacy)?;
                    } else if catalog(tx)? != expected {
                        return Err(HookError::Hook("Unrecognized legacy graph schema".into()));
                    }
                    Ok(())
                }),
                M::up(OWNED_CHUNKS).foreign_key_check(),
            ])
            .to_latest(conn)?;
        }
        // A concurrent opener can initialize the world after our empty check,
        // making to_latest a no-op. Verify the actual DDL, including vec0 widths.
        reference.execute_batch(OWNED_CHUNKS)?;
        ensure!(
            catalog(conn)? == catalog(&reference)?,
            "Unrecognized graph schema or vector table dimensions"
        );
        Ok(())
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
