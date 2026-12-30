mod groups;
pub use groups::{Group, UNGROUPED};

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rusqlite_migration::{M, Migrations};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use u_forge_core::UserPaths;
use uuid::Uuid;

use crate::{CancelToken, Format, Import, Issue, Passage, Source};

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
    #[error("rendering PDF page: {0}")]
    Render(#[from] docling_pdf::PdfError),
    #[error("document evidence: {0}")]
    Evidence(#[from] serde_json::Error),
    #[error("unknown stored document format: {0}")]
    UnknownFormat(String),
    #[error("no such document: {0}")]
    UnknownDocument(Uuid),
    #[error("no such group: {0}")]
    UnknownGroup(i64),
    #[error("choose a non-empty group name")]
    EmptyGroupName,
    #[error("these bytes already belong to another or historical edition: {0:?}")]
    AlreadyStored(Source),
    #[error("import does not match a current or pending edition")]
    SourceMismatch,
    #[error("query contains no searchable words")]
    EmptyQuery,
    #[error("embedding queue has no verified space")]
    NoEmbeddingSpace,
    #[error("passages or semantic index changed while indexing")]
    IndexChanged,
    #[error("invalid embedding batch, width or cosine vector")]
    InvalidEmbedding,
    #[error("Standard index retained; HQ failed: {0}")]
    HighQuality(#[source] Box<LibraryError>),
    #[error(transparent)]
    Inference(#[from] u_forge_core::queue::InferenceError),
    #[error("library worker: {0}")]
    Worker(#[from] tokio::task::JoinError),
    #[error("document operation cancelled")]
    Cancelled,
}

type Result<T> = std::result::Result<T, LibraryError>;

/// A searchable edition or a pending replacement. `None` coverage means the
/// bytes are durable but no conversion has been published yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Edition {
    pub source: Source,
    pub title: String,
    pub format: Format,
    #[serde(skip)]
    pub group_id: i64,
    /// A retry can change the conversion without changing the file revision.
    #[serde(skip)]
    pub publication: Option<Uuid>,
    pub current: bool,
    pub coverage: Option<Coverage>,
}

#[derive(Debug)]
pub struct Reading {
    pub text: String,
    /// UTF-8 byte range within this exact export, if opening a mapped passage.
    pub location: Option<std::ops::Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    #[serde(default)]
    pub unpaged: bool,
    pub pages_done: usize,
    pub pages_selected: usize,
    pub issues: Vec<Issue>,
    pub passage_count: usize,
}

impl From<&Import> for Coverage {
    fn from(import: &Import) -> Self {
        Self {
            unpaged: import.format != Format::PDF,
            pages_done: import.pages_done,
            pages_selected: import.pages_selected,
            issues: import.issues.clone(),
            passage_count: import.passages.len(),
        }
    }
}

impl Coverage {
    pub fn is_complete(&self) -> bool {
        self.issues.is_empty()
            && (self.unpaged || self.pages_done > 0)
            && self.pages_done == self.pages_selected
            && self.passage_count > 0
    }
}

/// Blocking, per-user storage. No world handle, Docling assets or server required.
pub struct Library(pub(crate) Connection);

fn check_cancelled(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(LibraryError::Cancelled)
    } else {
        Ok(())
    }
}

impl Library {
    pub fn open(paths: &UserPaths) -> Result<Self> {
        Self::open_in(&paths.data_dir)
    }

    /// Supply the profile's data root, not a world directory.
    pub fn open_in(data_dir: &Path) -> Result<Self> {
        let directory = data_dir.join("documents");
        std::fs::create_dir_all(&directory)?;
        u_forge_core::graph::register_sqlite_vec();
        let mut db = Connection::open(directory.join("library.db"))?;
        db.pragma_update(None, "foreign_keys", true)?;
        Migrations::new(vec![
            M::up(include_str!("library.sql")),
            M::up(include_str!("passages.sql")),
            M::up(include_str!("words.sql")),
            M::up(include_str!("snapshots.sql")),
            M::up(include_str!("semantic.sql")),
            // Existing indexes have no generation until their next publication.
            M::up("ALTER TABLE semantic_editions ADD COLUMN generation TEXT;"),
            M::up(include_str!("groups.sql")),
            M::up(include_str!("conversions.sql")),
            M::up(include_str!("formats.sql")),
            M::up(include_str!("hq.sql")),
        ])
        .to_latest(&mut db)?;
        Ok(Self(db))
    }

    /// Keep a retryable byte snapshot before running the converter. Identical
    /// bytes recover their original UUID even when imported under a new name.
    pub fn stage(&mut self, title: &str, pdf: &[u8]) -> Result<Source> {
        self.stage_with_cancellation(
            None,
            UNGROUPED,
            title,
            Format::PDF,
            pdf,
            &CancelToken::new(),
        )
    }

    /// Only an explicit replacement can move an existing document to new bytes.
    /// Its previous edition remains current until a complete import commits.
    pub fn stage_replacement(&mut self, id: Uuid, title: &str, pdf: &[u8]) -> Result<Source> {
        self.stage_with_cancellation(
            Some(id),
            UNGROUPED,
            title,
            Format::PDF,
            pdf,
            &CancelToken::new(),
        )
    }

    /// Stage an import or explicit replacement, rolling back any pending
    /// edition change if cancellation arrives while waiting for database locks.
    /// Only new documents use the supplied group.
    pub fn stage_with_cancellation(
        &mut self,
        replace: Option<Uuid>,
        group_id: i64,
        title: &str,
        format: Format,
        bytes: &[u8],
        cancel: &CancelToken,
    ) -> Result<Source> {
        check_cancelled(cancel)?;
        let source = Source::new(replace.unwrap_or_else(Uuid::new_v4), bytes);
        // In rollback-journal mode IMMEDIATE can still wait for readers at
        // COMMIT, after the last cancellation check. Wait before staging instead.
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Exclusive)?;
        check_cancelled(cancel)?;
        // Explicitly choosing the current bytes also supersedes a different
        // pending import. Ordinary duplicate staging never changes that choice.
        if let Some(id) = replace {
            tx.execute(
                "UPDATE editions SET state = 'historical'
                 WHERE document_id = ?1 AND state = 'pending' AND revision != ?2",
                params![id.to_string(), source.revision],
            )?;
        }
        let existing: Option<(String, bool)> = tx
            .query_row(
                "SELECT document_id, state = 'historical' FROM editions WHERE revision = ?1",
                params![source.revision],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, historical)) = existing {
            let found = Source {
                document_id: id.parse()?,
                ..source
            };
            if historical || replace.is_some_and(|target| target != found.document_id) {
                return Err(LibraryError::AlreadyStored(found));
            }
            check_cancelled(cancel)?;
            tx.commit()?;
            return Ok(found);
        }
        let state = if let Some(id) = replace {
            if !tx
                .prepare("SELECT 1 FROM editions WHERE document_id = ?1 AND state = 'current'")?
                .exists(params![id.to_string()])?
            {
                return Err(LibraryError::UnknownDocument(id));
            }
            "pending"
        } else {
            tx.execute(
                "INSERT INTO documents (document_id, group_id) VALUES (?1, ?2)",
                params![source.document_id.to_string(), group_id],
            )?;
            "current"
        };
        tx.execute(
            "INSERT INTO editions (document_id, revision, title, state, format) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                source.document_id.to_string(),
                source.revision,
                title,
                state,
                format.extension()
            ],
        )?;
        tx.execute(
            "INSERT INTO snapshots (revision, bytes) VALUES (?1, ?2)",
            params![source.revision, bytes],
        )?;
        check_cancelled(cancel)?;
        tx.commit()?;
        Ok(source)
    }

    /// Explicit full-source read for conversion or page inspection only.
    pub fn original(&self, source: &Source) -> Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .query_row(
                "SELECT bytes FROM editions JOIN snapshots USING (revision)
                 WHERE document_id = ?1 AND revision = ?2",
                params![source.document_id.to_string(), source.revision],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Render just the requested cited page, even after replacement. Don't
    /// substitute a current edition or a passage changed by a partial retry.
    pub fn source_page(
        &self,
        citation: &Passage,
        page_no: usize,
    ) -> Result<Option<docling_pdf::RenderedPage>> {
        if !citation.regions.iter().any(|r| r.page_no == page_no)
            || self.resolve(citation)?.is_none()
        {
            return Ok(None);
        }
        let Some(bytes) = self.original(&citation.source)? else {
            return Ok(None);
        };
        if Source::new(citation.source.document_id, &bytes) != citation.source {
            return Err(LibraryError::SourceMismatch);
        }
        Ok(
            docling_pdf::render_pages(&bytes, None, Some((page_no, page_no)), 2.0)?
                .pop()
                .filter(|page| page.page_no == page_no),
        )
    }

    /// Check a cached reader without fetching or parsing the Markdown again.
    /// Historical revisions are still readable even when absent from the catalog.
    pub fn has_conversion(&self, edition: &Edition) -> Result<bool> {
        let Some(publication) = edition.publication else {
            return Ok(false);
        };
        Ok(self
            .0
            .prepare(
                "SELECT 1 FROM conversions JOIN editions USING (revision)
             WHERE document_id = ?1 AND revision = ?2 AND publication = ?3",
            )?
            .exists(params![
                edition.source.document_id.to_string(),
                edition.source.revision,
                publication.to_string()
            ])?)
    }

    /// Load the conversion selected in the catalog or search snapshot, including
    /// a retired edition. Match evidence and offsets in the same read snapshot.
    pub fn read_markdown(
        &self,
        edition: &Edition,
        citation: Option<&Passage>,
    ) -> Result<Option<Reading>> {
        let Some(publication) = edition.publication else {
            return Ok(None);
        };
        let source = &edition.source;
        let tx = self.0.unchecked_transaction()?;
        let mut location = None;
        if let Some(p) = citation {
            if p.source != *source || self.resolve(p)?.is_none() {
                return Ok(None);
            }
            location = tx.query_row(
                "SELECT markdown_start, markdown_end FROM passages
                 WHERE revision = ?1 AND item_ref = ?2 AND grid_row = ?3",
                params![source.revision, p.item_ref, grid_row(p)],
                |row| {
                    Ok(row
                        .get::<_, Option<i64>>(0)?
                        .zip(row.get::<_, Option<i64>>(1)?)
                        .map(|(start, end)| start as usize..end as usize))
                },
            )?;
        }
        let text: Option<String> = tx
            .query_row(
                "SELECT markdown FROM conversions JOIN editions USING (revision)
             WHERE document_id = ?1 AND revision = ?2 AND publication = ?3",
                params![
                    source.document_id.to_string(),
                    source.revision,
                    publication.to_string()
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(text
            .filter(|s| !s.trim().is_empty())
            .map(|text| Reading { text, location }))
    }

    pub fn editions(&self) -> Result<Vec<Edition>> {
        editions(&self.0, Scope::default())
    }

    /// Publish one extraction atomically. The returned coverage is what was
    /// retained, including on duplicate delivery or a less complete retry.
    pub fn publish(&mut self, import: &Import, cancel: &CancelToken) -> Result<Coverage> {
        check_cancelled(cancel)?;
        let source = &import.source;
        // As in staging, wait for readers before the last cancellation check:
        // a replacement also retires the old Words and semantic indexes.
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Exclusive)?;
        check_cancelled(cancel)?;
        let edition = editions(&tx, Scope::book(Some(source.document_id)))?
            .into_iter()
            .find(|e| e.source == *source && e.format == import.format)
            .ok_or(LibraryError::SourceMismatch)?;
        let coverage = Coverage::from(import);
        if let Some(old) = edition.coverage
            && (old.is_complete()
                || (!coverage.is_complete()
                    && (old.pages_done > coverage.pages_done
                        || old.passage_count > coverage.passage_count)))
        {
            check_cancelled(cancel)?;
            return Ok(old);
        }
        if !edition.current && coverage.is_complete() {
            tx.execute(
                "UPDATE editions SET state = 'historical'
                 WHERE document_id = ?1 AND state = 'current'",
                params![source.document_id.to_string()],
            )?;
            tx.execute(
                "UPDATE editions SET state = 'current' WHERE revision = ?1",
                params![source.revision],
            )?;
        }
        tx.execute(
            "UPDATE editions SET coverage = ?2 WHERE revision = ?1",
            params![source.revision, serde_json::to_string(&coverage)?],
        )?;
        tx.execute(
            "DELETE FROM passages WHERE revision = ?1",
            params![source.revision],
        )?;
        tx.execute(
            "DELETE FROM conversions WHERE revision = ?1",
            params![source.revision],
        )?;
        if let Some(conversion) = &import.conversion {
            tx.execute(
                "INSERT INTO conversions (revision, publication, markdown) VALUES (?1, ?2, ?3)",
                params![source.revision, Uuid::new_v4().to_string(), conversion.text],
            )?;
        }
        {
            let mut insert = tx.prepare(
                "INSERT INTO passages (revision, item_ref, grid_row, evidence, markdown_start, markdown_end)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for passage in &import.passages {
                check_cancelled(cancel)?;
                if passage.source != *source {
                    return Err(LibraryError::SourceMismatch);
                }
                let range = import
                    .conversion
                    .as_ref()
                    .and_then(|c| c.ranges.get(&passage.locator()));
                insert.execute(params![
                    source.revision,
                    passage.item_ref,
                    grid_row(passage),
                    serde_json::to_string(passage)?,
                    range.map(|r| r.start as i64),
                    range.map(|r| r.end as i64),
                ])?;
            }
        }
        check_cancelled(cancel)?;
        tx.commit()?;
        Ok(coverage)
    }

    /// Resolve the exact citation, including its quote and geometry. A retry
    /// can change item numbering; never accept a coincidental locator match.
    pub fn resolve(&self, citation: &Passage) -> Result<Option<Passage>> {
        let evidence: Option<String> = self.0.query_row(
            "SELECT evidence FROM passages WHERE revision = ?1 AND item_ref = ?2 AND grid_row = ?3",
            params![citation.source.revision, citation.item_ref, grid_row(citation)],
            |row| row.get(0),
        ).optional()?;
        Ok(evidence
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .filter(|found| found == citation))
    }
}

fn grid_row(passage: &Passage) -> i64 {
    passage.table.as_ref().map_or(-1, |table| table.row as i64)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Scope {
    pub world: Option<Uuid>,
    pub document: Option<Uuid>,
}

impl Scope {
    pub fn book(document: Option<Uuid>) -> Self {
        Self {
            world: None,
            document,
        }
    }

    pub fn bindings(self) -> [Option<String>; 2] {
        [self.world, self.document].map(|id| id.map(|id| id.to_string()))
    }
}

pub(crate) fn editions(db: &Connection, scope: Scope) -> Result<Vec<Edition>> {
    let mut statement = db.prepare(concat!(
        include_str!("scope.sql"),
        "SELECT document_id, revision, title, state = 'current', coverage, group_id, publication, format
         FROM scoped LEFT JOIN conversions USING (revision) ORDER BY document_id, state",
    ))?;
    let mut rows = statement.query(scope.bindings())?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let ext = row.get::<_, String>(7)?;
        entries.push(Edition {
            format: Format::from_extension(&ext).ok_or(LibraryError::UnknownFormat(ext))?,
            source: Source {
                document_id: row.get::<_, String>(0)?.parse()?,
                revision: row.get(1)?,
            },
            title: row.get(2)?,
            group_id: row.get(5)?,
            publication: row
                .get::<_, Option<String>>(6)?
                .map(|id| id.parse())
                .transpose()?,
            current: row.get(3)?,
            coverage: row
                .get::<_, Option<String>>(4)?
                .map(|value| serde_json::from_str(&value))
                .transpose()?,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests;
