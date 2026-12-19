//! FTS5 query sanitisation — strips characters that cause FTS5 syntax errors.

/// Prepare a free-text query for SQLite FTS5.
///
/// FTS5 has its own query syntax and rejects many characters that appear
/// naturally in prose (e.g. `?`, `!`, `'`, `(`, `)`).  This function:
///
/// 1. Keeps only alphanumeric characters and spaces. Hyphens are converted to
///    spaces because FTS5 treats a leading hyphen as a NOT operator, which
///    breaks hyphenated proper nouns like "Z-Rho" (parsed as "Z NOT Rho").
/// 2. Collapses runs of whitespace to a single space and trims the result.
/// 3. Returns `None` when the sanitised string is empty, so callers can
///    skip the FTS stage rather than sending an empty query to SQLite.
///
/// The original query is **not** modified — it is still used verbatim for
/// embedding and reranking, where punctuation is meaningful.
pub fn fts5_sanitize(query: &str) -> Option<String> {
    let sanitized: String = query
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();

    let collapsed = sanitized
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ");

    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_separates_terms_without_leaking_fts_operators() {
        assert_eq!(
            fts5_sanitize("  (Z-Rho's)\n  誓約?! ").as_deref(),
            Some("Z Rho s 誓約")
        );
        assert_eq!(fts5_sanitize("??? !!! ..."), None);
    }
}
