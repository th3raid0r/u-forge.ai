//! Explicit Standard indexing. Keep SQLite work off the executor and never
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
        cancel.check_cancelled()?;
        let space = queue
            .embedding_space()
            .ok_or(LibraryError::NoEmbeddingSpace)?
            .clone();
        let source = source.clone();
        let snapshot = self
            .storage(cancel, move |library, token| {
                let tx = library.0.transaction()?;
                Inputs::read(&tx, source, token)
            })
            .await?;
        cancel.check_cancelled()?;
        if snapshot.passages.is_empty() {
            return Ok(0);
        }
        let publication = queue.begin_bulk_publication()?;
        let texts = snapshot
            .passages
            .iter()
            .map(|(_, text)| text.clone())
            .collect();
        let vectors = queue
            .embed_many_with_cancellation(texts, cancel.clone())
            .await?;
        self.storage(cancel, move |library, token| {
            let _publication = publication;
            snapshot.publish(&mut library.0, &space, vectors, token)
        })
        .await
    }
}

#[cfg(test)]
mod tests;

#[derive(PartialEq)]
struct Inputs {
    source: Source,
    binding: Option<String>,
    generation: Option<String>,
    passages: Vec<(i64, String)>,
}

impl Inputs {
    fn read(db: &Connection, source: Source, cancel: &CancellationToken) -> Result<Self> {
        let (binding, generation) = db
            .query_row(
                "SELECT s.space, s.generation FROM editions e
                 LEFT JOIN semantic_editions s USING (revision)
                 WHERE e.document_id = ?1 AND e.revision = ?2 AND e.state = 'current'",
                params![source.document_id.to_string(), source.revision],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(LibraryError::SourceMismatch)?;
        // Use precisely the surfaces indexed by Words, not serialized metadata.
        let mut stmt = db.prepare(
            "SELECT p.id, concat_ws(char(10), headings, labels, body)
             FROM passages p JOIN searchable s USING (id)
             WHERE p.revision = ?1 ORDER BY p.id",
        )?;
        let mut rows = stmt.query(params![source.revision])?;
        let mut passages = Vec::new();
        while let Some(row) = rows.next()? {
            cancel.check_cancelled()?;
            passages.push((row.get(0)?, row.get(1)?));
        }
        Ok(Self {
            source,
            binding,
            generation,
            passages,
        })
    }

    fn publish(
        self,
        db: &mut Connection,
        space: &EmbeddingSpace,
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
        let count = self.passages.len();
        if vectors.len() != count {
            return Err(LibraryError::InvalidEmbedding);
        }
        tx.execute(
            "INSERT INTO semantic_editions (revision, space, generation) VALUES (?1, ?2, ?3)
             ON CONFLICT(revision) DO UPDATE SET space = excluded.space,
                                                 generation = excluded.generation",
            params![
                self.source.revision,
                serde_json::to_string(space)?,
                uuid::Uuid::new_v4().to_string()
            ],
        )?;
        {
            let mut write = tx.prepare(
                "INSERT INTO passage_vectors (passage_id, embedding) VALUES (?1, ?2)
                 ON CONFLICT(passage_id) DO UPDATE SET embedding = excluded.embedding",
            )?;
            for ((id, _), vector) in self.passages.into_iter().zip(vectors) {
                cancel.check_cancelled()?;
                write.execute(params![id, encode(space, &vector)?])?;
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
