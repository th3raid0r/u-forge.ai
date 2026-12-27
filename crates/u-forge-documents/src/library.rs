use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rusqlite_migration::{M, Migrations};
use thiserror::Error;
use u_forge_core::UserPaths;
use uuid::Uuid;

use crate::Source;

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("creating document library directory: {0}")]
    Directory(#[from] std::io::Error),
    #[error("opening document library schema: {0}")]
    Schema(#[from] rusqlite_migration::Error),
    #[error("document library: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("reading document identity: {0}")]
    Identity(#[from] uuid::Error),
}

type Result<T> = std::result::Result<T, LibraryError>;

/// Blocking, per-user storage. No world handle, Docling assets or server required.
pub struct Library(Connection);

impl Library {
    pub fn open(paths: &UserPaths) -> Result<Self> {
        Self::open_in(&paths.data_dir)
    }

    /// Supply the profile's data root, not a world directory.
    pub fn open_in(data_dir: &Path) -> Result<Self> {
        let directory = data_dir.join("documents");
        std::fs::create_dir_all(&directory)?;
        let mut db = Connection::open(directory.join("library.db"))?;
        db.pragma_update(None, "foreign_keys", true)?;
        Migrations::new(vec![M::up(include_str!("library.sql"))]).to_latest(&mut db)?;
        Ok(Self(db))
    }

    /// Keep a retryable byte snapshot before running the converter. Identical
    /// bytes recover their original UUID even when imported under a new name.
    pub fn stage(&mut self, title: &str, pdf: &[u8]) -> Result<Source> {
        let mut source = Source::new(Uuid::new_v4(), pdf);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT document_id FROM editions WHERE revision = ?1",
                params![source.revision],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            source.document_id = id.parse()?;
        } else {
            tx.execute(
                "INSERT INTO editions (document_id, revision, title, pdf) VALUES (?1, ?2, ?3, ?4)",
                params![source.document_id.to_string(), source.revision, title, pdf],
            )?;
        }
        tx.commit()?;
        Ok(source)
    }

    /// Explicit full-source read for conversion or page inspection only.
    pub fn pdf(&self, source: &Source) -> Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .query_row(
                "SELECT pdf FROM editions WHERE document_id = ?1 AND revision = ?2",
                params![source.document_id.to_string(), source.revision],
                |row| row.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopen_recovers_exact_bytes_not_a_similarly_named_book() -> anyhow::Result<()> {
        let profile = tempfile::tempdir()?;
        let original = Library::open_in(profile.path())?.stage("Harbor", b"Salt")?;
        let mut library = Library::open_in(profile.path())?;
        assert_eq!(library.stage("Renamed", b"Salt")?, original);
        let other = library.stage("Harbor", b"Iron")?;
        assert_ne!(original.document_id, other.document_id);
        assert_eq!(library.pdf(&original)?.unwrap(), b"Salt");
        assert_eq!(library.pdf(&other)?.unwrap(), b"Iron");
        let wrong = Source {
            document_id: other.document_id,
            ..original
        };
        assert_eq!(library.pdf(&wrong)?, None);
        Ok(())
    }
}
