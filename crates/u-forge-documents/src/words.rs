use rusqlite::params;
use u_forge_core::{queue::CancellationToken, search::fts5_sanitize};
use uuid::Uuid;

use crate::{Edition, Library, LibraryError, Passage, library::editions};

/// Native FTS5 evidence only. Position in `hits` is relevance order; scores
/// are not probabilities or comparable to vector distances.
#[derive(Debug)]
pub struct WordHit {
    pub passage: Passage,
    pub score: f64,
}

#[derive(Debug)]
pub struct Words {
    /// Current and pending editions in scope, including those without hits.
    /// Only current passages participate in the search.
    pub editions: Vec<Edition>,
    pub hits: Vec<WordHit>,
    pub truncated: bool,
}

impl Library {
    /// Free text, not raw FTS syntax. `None` searches across the library.
    /// Coverage and passages are read from one snapshot, without loading PDFs.
    pub fn words(
        &self,
        query: &str,
        scope: Option<Uuid>,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<Words, LibraryError> {
        if cancel.is_cancelled() {
            return Err(LibraryError::Cancelled);
        }
        let terms = fts5_sanitize(query).ok_or(LibraryError::EmptyQuery)?;
        // Quote each term to keep uppercase AND/OR/NOT literal too.
        let expression = format!("\"{}\"", terms.replace(' ', "\" \""));
        let stop = cancel.clone();
        self.0
            .progress_handler(1000, Some(move || stop.is_cancelled()))?;
        let result = self.query_words(&expression, scope, limit);
        self.0.progress_handler(0, None::<fn() -> bool>)?;
        if cancel.is_cancelled() {
            return Err(LibraryError::Cancelled);
        }
        result
    }

    fn query_words(
        &self,
        expression: &str,
        scope: Option<Uuid>,
        limit: usize,
    ) -> Result<Words, LibraryError> {
        let tx = self.0.unchecked_transaction()?;
        let editions = editions(&tx, scope)?;
        if let Some(id) = scope
            && editions.is_empty()
        {
            return Err(LibraryError::UnknownDocument(id));
        }
        let mut statement = tx.prepare(
            "SELECT p.evidence, words.rank FROM words
             JOIN passages p ON p.id = words.rowid
             JOIN editions e USING (revision)
             WHERE words MATCH ?1 AND (?2 IS NULL OR e.document_id = ?2)
             ORDER BY words.rank, p.id LIMIT ?3",
        )?;
        let mut rows = statement.query(params![
            expression,
            scope.map(|id| id.to_string()),
            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
        ])?;
        let mut hits = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next()? {
            if hits.len() == limit {
                truncated = true;
                break;
            }
            hits.push(WordHit {
                passage: serde_json::from_str(&row.get::<_, String>(0)?)?,
                score: row.get(1)?,
            });
        }
        Ok(Words {
            editions,
            hits,
            truncated,
        })
    }
}
