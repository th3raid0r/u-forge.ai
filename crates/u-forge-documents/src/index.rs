//! Explicit Standard and optional HQ indexing. Keep SQLite work off the executor and never
//! retain a connection lock while waiting for inference.
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::Mutex;
use tracing::Instrument;
use u_forge_core::{
    EmbeddingSpace,
    graph::vector_bytes,
    queue::{CancellationToken, InferenceQueue},
};

use crate::{Library, LibraryError, Source};

type Result<T> = std::result::Result<T, LibraryError>;

/// Async operations on a dedicated global library connection. Other handles
/// can publish replacements, use Words or resolve citations during inference.
#[derive(Clone)]
pub struct Retrieval {
    library: Arc<Mutex<Library>>,
    pub(crate) world: Option<uuid::Uuid>,
}

impl From<Library> for Retrieval {
    fn from(library: Library) -> Self {
        Self {
            library: Arc::new(Mutex::new(library)),
            world: None,
        }
    }
}

impl Retrieval {
    /// Bind identity, not a cached set of subscriptions or editions.
    pub fn for_world(library: Library, world: uuid::Uuid) -> Self {
        Self {
            world: Some(world),
            ..Self::from(library)
        }
    }

    pub(crate) async fn storage<T: Send + 'static>(
        &self,
        cancel: &CancellationToken,
        run: impl FnOnce(&mut Library, &CancellationToken) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        cancel.check_cancelled()?;
        let mut library = tokio::select! {
            _ = cancel.cancelled() => return Err(cancel.error().into()),
            library = self.library.clone().lock_owned() => library,
        };
        let token = cancel.clone();
        let span = tracing::Span::current();
        tokio::task::spawn_blocking(move || {
            let _entered = span.enter();
            token.check_cancelled()?;
            run(&mut library, &token)
        })
        .in_current_span()
        .await?
    }

    /// Replace the vectors of one current edition atomically. Returns the
    /// number committed. A partial import can index its published pages.
    pub async fn index(
        &self,
        source: &Source,
        queue: &InferenceQueue,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let snapshot = self.inputs(source, cancel).await?;
        self.embed(snapshot, queue, None, cancel).await
    }

    /// The per-book action. Reuse matching Standard rows, including indexes
    /// created before HQ existed. Commit Standard before attempting HQ.
    pub async fn index_for_meaning(
        &self,
        source: &Source,
        standard: &InferenceQueue,
        hq: Option<&InferenceQueue>,
        cancel: &CancellationToken,
    ) -> Result<IndexCoverage> {
        let space = standard
            .embedding_space()
            .ok_or(LibraryError::NoEmbeddingSpace)?;
        let expected = serde_json::to_string(space)?;
        let mut snapshot = self.inputs(source, cancel).await?;
        if !snapshot.compatible(&expected, space.dimensions) && !snapshot.passages.is_empty() {
            self.embed(snapshot, standard, None, cancel).await?;
            snapshot = self.inputs(source, cancel).await?;
            if !snapshot.compatible(&expected, space.dimensions) {
                return Err(LibraryError::IndexChanged);
            }
        }
        let count = snapshot.passages.len();
        let mut coverage = IndexCoverage {
            standard: count,
            hq: None,
        };
        if let Some(hq) = hq {
            let hq_space = hq.embedding_space().ok_or_else(|| {
                LibraryError::HighQuality(Box::new(LibraryError::NoEmbeddingSpace))
            })?;
            self.embed(snapshot, hq, Some(serde_json::to_string(hq_space)?), cancel)
                .await
                .map_err(|error| match error {
                    LibraryError::Inference(_) if cancel.is_cancelled() => error,
                    LibraryError::Inference(_) | LibraryError::InvalidEmbedding => {
                        LibraryError::HighQuality(Box::new(error))
                    }
                    other => other,
                })?;
            coverage.hq = Some(count);
        }
        Ok(coverage)
    }

    async fn inputs(&self, source: &Source, cancel: &CancellationToken) -> Result<Inputs> {
        let source = source.clone();
        self.storage(cancel, move |library, token| {
            let tx = library.0.transaction()?;
            Inputs::read(&tx, source, token)
        })
        .await
    }

    async fn embed(
        &self,
        snapshot: Inputs,
        queue: &InferenceQueue,
        hq: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        cancel.check_cancelled()?;
        let space = queue
            .embedding_space()
            .ok_or(LibraryError::NoEmbeddingSpace)?
            .clone();
        let texts: Vec<_> = snapshot
            .pending(hq.as_deref(), space.dimensions)
            .map(|p| p.text.clone())
            .collect();
        if texts.is_empty() {
            return Ok(0);
        }
        let publication = queue.begin_bulk_publication()?;
        let vectors = queue
            .embed_many_with_cancellation(texts, cancel.clone())
            .await?;
        self.storage(cancel, move |library, token| {
            let _publication = publication;
            snapshot.publish(&mut library.0, &space, hq.as_deref(), vectors, token)
        })
        .await
    }
}

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct IndexCoverage {
    pub standard: usize,
    pub hq: Option<usize>,
}

#[derive(PartialEq)]
struct Input {
    id: i64,
    text: String,
    standard_bytes: Option<i64>,
    hq_bytes: Option<i64>,
}

#[derive(PartialEq)]
struct Inputs {
    source: Source,
    binding: Option<String>,
    generation: Option<String>,
    publication: Option<String>,
    hq_binding: Option<String>,
    hq_generation: Option<String>,
    passages: Vec<Input>,
}

impl Inputs {
    fn compatible(&self, binding: &str, dimensions: usize) -> bool {
        self.binding.as_deref() == Some(binding)
            && self
                .passages
                .iter()
                .all(|p| p.standard_bytes == Some(4 * dimensions as i64))
    }

    fn pending(&self, hq: Option<&str>, dimensions: usize) -> impl Iterator<Item = &Input> {
        let replace = hq.is_none() || hq != self.hq_binding.as_deref();
        self.passages
            .iter()
            .filter(move |p| replace || p.hq_bytes != Some(4 * dimensions as i64))
    }

    fn read(db: &Connection, source: Source, cancel: &CancellationToken) -> Result<Self> {
        let (binding, generation, publication, hq_binding, hq_generation) = db
            .query_row(
                "SELECT s.space, s.generation, c.publication, s.hq_space, s.hq_generation FROM editions e
                 LEFT JOIN conversions c USING (revision)
                 LEFT JOIN semantic_editions s USING (revision)
                 WHERE e.document_id = ?1 AND e.revision = ?2 AND e.state = 'current'",
                params![source.document_id.to_string(), source.revision],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?
            .ok_or(LibraryError::SourceMismatch)?;
        // Use precisely the surfaces indexed by Words, not serialized metadata.
        let mut stmt = db.prepare(
            "SELECT p.id, concat_ws(char(10), headings, labels, body),
                    length(v.embedding), length(v.hq_embedding)
             FROM passages p JOIN searchable s USING (id)
             LEFT JOIN passage_vectors v ON v.passage_id = p.id
             WHERE p.revision = ?1 ORDER BY p.id",
        )?;
        let mut rows = stmt.query(params![source.revision])?;
        let mut passages = Vec::new();
        while let Some(row) = rows.next()? {
            cancel.check_cancelled()?;
            passages.push(Input {
                id: row.get(0)?,
                text: row.get(1)?,
                standard_bytes: row.get(2)?,
                hq_bytes: row.get(3)?,
            });
        }
        Ok(Self {
            source,
            binding,
            generation,
            publication,
            hq_binding,
            hq_generation,
            passages,
        })
    }

    fn publish(
        self,
        db: &mut Connection,
        space: &EmbeddingSpace,
        hq: Option<&str>,
        vectors: Vec<Vec<f32>>,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        // Wait out readers before taking the cancellation permit. Otherwise
        // Stop on the UI thread can block behind COMMIT's SQLite busy timeout.
        let tx = db.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        cancel.check_cancelled()?;
        // Row IDs can survive a partial retry; even identical inputs and
        // space can have been republished. Recheck under the writer lock.
        if Self::read(&tx, self.source.clone(), cancel)? != self {
            return Err(LibraryError::IndexChanged);
        }
        let count = vectors.len();
        if self.pending(hq, space.dimensions).count() != count {
            return Err(LibraryError::InvalidEmbedding);
        }
        let generation = uuid::Uuid::new_v4().to_string();
        let sql = if let Some(binding) = hq {
            tx.execute(
                "UPDATE semantic_editions SET hq_space = ?2, hq_generation = ?3 WHERE revision = ?1",
                params![self.source.revision, binding, generation],
            )?;
            "UPDATE passage_vectors SET hq_embedding = ?2 WHERE passage_id = ?1"
        } else {
            tx.execute(
                "INSERT INTO semantic_editions (revision, space, generation) VALUES (?1, ?2, ?3)
                 ON CONFLICT(revision) DO UPDATE SET space = excluded.space,
                     generation = excluded.generation, hq_space = NULL, hq_generation = NULL",
                params![
                    self.source.revision,
                    serde_json::to_string(space)?,
                    generation
                ],
            )?;
            "INSERT INTO passage_vectors (passage_id, embedding) VALUES (?1, ?2)
             ON CONFLICT(passage_id) DO UPDATE SET embedding = excluded.embedding, hq_embedding = NULL"
        };
        {
            let mut write = tx.prepare(sql)?;
            for (passage, vector) in self.pending(hq, space.dimensions).zip(vectors) {
                cancel.check_cancelled()?;
                if write.execute(params![passage.id, encode(space, &vector)?])? != 1 {
                    return Err(LibraryError::IndexChanged);
                }
            }
        }
        let _permit = cancel.bulk_publication_permit()?;
        tx.commit()?;
        Ok(count)
    }
}

pub(crate) fn encode(space: &EmbeddingSpace, vector: &[f32]) -> Result<Vec<u8>> {
    let norm_squared: f32 = vector.iter().map(|v| v * v).sum();
    if vector.len() != space.dimensions || !norm_squared.is_finite() || norm_squared == 0.0 {
        return Err(LibraryError::InvalidEmbedding);
    }
    Ok(vector_bytes(vector))
}
