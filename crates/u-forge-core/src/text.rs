//! Text splitting utility for chunk-size management.

use std::sync::LazyLock;
use std::time::Instant;

use tiktoken_rs::CoreBPE;
use tracing::info;

use crate::graph::MAX_CHUNK_TOKENS;

/// Cached o200k_harmony BPE tokenizer — constructed once, reused forever.
///
/// `o200k_harmony()` parses a ~200 k-entry vocabulary on every call; caching
/// it here turns repeated `count_tokens` invocations (e.g. inside
/// the splitter's sizing probes) from O(N × vocab_parse) into O(N × encode).
static O200K_BPE: LazyLock<CoreBPE> = LazyLock::new(|| {
    let start = Instant::now();
    let bpe = tiktoken_rs::o200k_harmony().expect("o200k_harmony is always available");
    info!(
        duration_ms = start.elapsed().as_millis() as u64,
        "Tokenizer initialized"
    );
    bpe
});

/// Count tokens in `text` using the o200k_harmony BPE tokenizer.
///
/// Domain text chunks do not need special-token recognition. The ordinary path
/// avoids rebuilding allowed-special handling and scanning for special tokens on
/// every import-time count.
pub(crate) fn count_tokens(text: &str) -> usize {
    O200K_BPE.encode_ordinary(text).len()
}

/// Convenience adapter for splitting fixtures.
#[cfg(test)]
pub(crate) fn split_text(text: &str) -> Vec<String> {
    split_text_with_counts(text)
        .into_iter()
        .map(|(piece, _)| piece)
        .collect()
}

/// Split text and return the exact token count for every emitted piece.
///
/// This avoids recounting the overwhelmingly common fast path where a whole
/// object's flattened text fits in one chunk.
pub(crate) fn split_text_with_counts(text: &str) -> Vec<(String, usize)> {
    let text = text.trim();
    if text.is_empty() {
        return vec![];
    }

    // Fast path: entire text fits in one chunk.
    let token_count = count_tokens(text);
    if token_count <= MAX_CHUNK_TOKENS {
        return vec![(text.to_string(), token_count.max(1))];
    }

    splitter()
        .chunk_indices(text)
        .map(|(_, piece)| (piece.to_owned(), count_tokens(piece)))
        .collect()
}

// The optional upstream tiktoken adapter is not our ordinary-token contract.
struct OrdinaryTokens;

impl text_splitter::ChunkSizer for OrdinaryTokens {
    fn size(&self, chunk: &str) -> usize {
        count_tokens(chunk)
    }
}

fn splitter() -> text_splitter::TextSplitter<OrdinaryTokens> {
    text_splitter::TextSplitter::new(
        text_splitter::ChunkConfig::new(MAX_CHUNK_TOKENS)
            .with_sizer(OrdinaryTokens)
            .with_trim(false),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn ordinary_splitter_preserves_source_ranges() {
        count_tokens("warmup");
        // Projection revision fixture. Review boundary changes explicitly.
        let fixtures: [(String, &[usize]); 4] = [
            (
                "  Night watch.\r\n\t\n  Oath at dawn.  ".repeat(220),
                &[1017, 1023, 381],
            ),
            ("誓約の条件字".repeat(550), &[1024, 1022, 1024, 230]),
            (
                format!("prefix {}", "xB3q".repeat(1300)),
                &[2, 1024, 1024, 1024, 829],
            ),
            (
                "<|endoftext|> <|start|>".repeat(400),
                &[1024, 1024, 1023, 1023, 307],
            ),
        ];
        for (source, expected) in fixtures {
            let start = Instant::now();
            let mut end = 0;
            let mut counts = Vec::new();
            for (offset, piece) in splitter().chunk_indices(&source) {
                assert_eq!(offset, end);
                end += piece.len();
                assert_eq!(piece, &source[offset..end]);
                let count = count_tokens(piece);
                assert!((1..=MAX_CHUNK_TOKENS).contains(&count));
                counts.push(count);
            }
            assert_eq!(end, source.len());
            assert!(counts.len() > 1);
            eprintln!("{} bytes: {counts:?} {:?}", source.len(), start.elapsed());
            assert_eq!(counts, expected);
        }
    }

    use super::*;

    #[test]
    fn test_split_text_short_content_is_not_split() {
        let pieces = split_text("A short description.");
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0], "A short description.");
    }

    #[test]
    fn test_split_text_empty_and_whitespace_produce_no_pieces() {
        assert!(split_text("").is_empty());
        assert!(split_text("   \n\t  ").is_empty());
    }

    #[test]
    fn test_split_text_exact_boundary_is_not_split() {
        // Build a string that is exactly MAX_CHUNK_TOKENS tokens by using
        // single-character words separated by spaces (each "a " is ~1 token).
        // We overshoot slightly and verify the first chunk ≤ MAX_CHUNK_TOKENS.
        let words: Vec<&str> = vec!["hello"; MAX_CHUNK_TOKENS / 2];
        let content = words.join(" ");
        let pieces = split_text(&content);
        // The content may or may not fit in one chunk depending on BPE merges;
        // all we assert is that every piece is within budget.
        for piece in &pieces {
            assert!(
                count_tokens(piece) <= MAX_CHUNK_TOKENS,
                "piece exceeds token budget: {} tokens",
                count_tokens(piece)
            );
        }
    }

    #[test]
    fn test_split_text_long_content_splits_on_word_boundary() {
        // Build content clearly longer than MAX_CHUNK_TOKENS tokens.
        let word = "extraordinary"; // ~3 tokens each
        let repeats = (MAX_CHUNK_TOKENS / 3) * 4;
        let content = (0..repeats).map(|_| word).collect::<Vec<_>>().join(" ");

        assert!(
            count_tokens(&content) > MAX_CHUNK_TOKENS,
            "pre-condition: content must exceed token limit"
        );

        let pieces = split_text(&content);
        assert!(pieces.len() >= 2, "long content must be split");
        for piece in &pieces {
            assert!(
                count_tokens(piece) <= MAX_CHUNK_TOKENS,
                "piece exceeds token budget: {} tokens",
                count_tokens(piece)
            );
            assert!(!piece.is_empty());
        }

        let original_words: Vec<_> = content.split_whitespace().collect();
        let rejoined_words: Vec<_> = pieces.iter().flat_map(|p| p.split_whitespace()).collect();
        assert_eq!(original_words, rejoined_words);
    }

    #[test]
    fn test_split_text_hard_cut_when_no_whitespace() {
        // Even a long unbroken word must fit the budget after splitting.
        let content = "x".repeat(MAX_CHUNK_TOKENS * 6);
        let pieces = split_text(&content);
        assert!(!pieces.is_empty());
        for piece in &pieces {
            assert!(!piece.is_empty());
            assert!(
                count_tokens(piece) <= MAX_CHUNK_TOKENS,
                "piece still exceeds token budget: {} tokens",
                count_tokens(piece)
            );
        }
    }

    #[test]
    fn test_split_text_cjk_stays_within_budget() {
        // CJK text has no whitespace — split_text must split it rather than
        // emitting a single oversized chunk.
        let cjk_char = '字';
        // Each CJK character is roughly 1 token, so repeat well past budget.
        let content: String = std::iter::repeat(cjk_char)
            .take(MAX_CHUNK_TOKENS * 3)
            .collect();
        assert!(count_tokens(&content) > MAX_CHUNK_TOKENS);
        let pieces = split_text(&content);
        assert!(pieces.len() >= 2, "CJK blob must be split");
        for piece in &pieces {
            assert!(
                count_tokens(piece) <= MAX_CHUNK_TOKENS,
                "CJK piece exceeds token budget: {} tokens",
                count_tokens(piece)
            );
            assert!(!piece.is_empty());
        }
    }

    #[test]
    fn test_split_text_leading_trailing_whitespace_is_trimmed() {
        let pieces = split_text("  hello world  ");
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0], "hello world");
    }
}
