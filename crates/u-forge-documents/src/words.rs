use rusqlite::{Connection, params};
use u_forge_core::{
    queue::CancellationToken,
    search::{SearchWindow, WindowEnd, fts5_sanitize},
};
use uuid::Uuid;

use crate::{
    Edition, Library, LibraryError, Passage,
    library::{Scope, editions},
};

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
        self.interruptible(cancel, |db| {
            let scope = Scope::book(scope);
            let editions = scoped_editions(db, scope)?;
            let mut hits = word_hits(db, query, scope, limit)?;
            let window = SearchWindow::take(&mut hits, limit);
            Ok(Words {
                editions,
                hits,
                truncated: window.end == WindowEnd::Truncated,
            })
        })
    }

    pub(crate) fn interruptible<T>(
        &self,
        cancel: &CancellationToken,
        run: impl FnOnce(&Connection) -> Result<T, LibraryError>,
    ) -> Result<T, LibraryError> {
        let stop = cancel.clone();
        self.0
            .progress_handler(1000, Some(move || stop.is_cancelled()))?;
        let result = self
            .0
            .unchecked_transaction()
            .map_err(LibraryError::from)
            .and_then(|tx| run(&tx));
        self.0.progress_handler(0, None::<fn() -> bool>)?;
        if cancel.is_cancelled() {
            return Err(LibraryError::Cancelled);
        }
        result
    }
}

pub(crate) fn scoped_editions(db: &Connection, scope: Scope) -> Result<Vec<Edition>, LibraryError> {
    let editions = editions(db, scope)?;
    if let Some(id) = scope.document
        && editions.is_empty()
    {
        return Err(LibraryError::UnknownDocument(id));
    }
    Ok(editions)
}

pub(crate) fn word_hits(
    tx: &Connection,
    query: &str,
    scope: Scope,
    limit: usize,
) -> Result<Vec<WordHit>, LibraryError> {
    let terms = fts5_sanitize(query).ok_or(LibraryError::EmptyQuery)?;
    // Quote each term to keep uppercase AND/OR/NOT literal too.
    let expression = format!("\"{}\"", terms.replace(' ', "\" \""));
    let mut statement = tx.prepare(concat!(
        include_str!("scope.sql"),
        "SELECT p.evidence, words.rank FROM words
             JOIN passages p ON p.id = words.rowid
             JOIN scoped e USING (revision)
             WHERE words MATCH ?3
             ORDER BY words.rank, p.id LIMIT ?4",
    ))?;
    let [world, document] = scope.bindings();
    let mut rows = statement.query(params![
        world,
        document,
        expression,
        i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
    ])?;
    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        hits.push(WordHit {
            passage: serde_json::from_str(&row.get::<_, String>(0)?)?,
            score: row.get(1)?,
        });
    }
    Ok(hits)
}
