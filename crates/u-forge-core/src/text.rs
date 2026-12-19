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
    O200K_BPE.count_ordinary(text)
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

    splitter(MAX_CHUNK_TOKENS)
        .chunk_indices(text)
        .map(|(_, piece)| (piece.to_owned(), count_tokens(piece)))
        .collect()
}

// text-splitter 0.33.6 implements ChunkSizer for CoreBPE using count_ordinary.
pub(crate) fn splitter(capacity: usize) -> text_splitter::TextSplitter<&'static CoreBPE> {
    text_splitter::TextSplitter::new(
        text_splitter::ChunkConfig::new(capacity)
            .with_sizer(&*O200K_BPE)
            .with_trim(false),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_harmony_keeps_special_looking_text_and_exact_chunk_limits() {
        assert_eq!(count_tokens("<|endoftext|>"), 7);
        for n in [1023, 1024, 1025] {
            let text = " a".repeat(n);
            assert_eq!(count_tokens(text.trim()), n);
            let pieces = split_text_with_counts(&text);
            assert_eq!(pieces.len(), n.div_ceil(MAX_CHUNK_TOKENS));
            assert_eq!(
                pieces.iter().map(|(s, _)| s.as_str()).collect::<String>(),
                text.trim()
            );
            for (piece, count) in pieces {
                assert_eq!(count, count_tokens(&piece));
                assert!(count <= MAX_CHUNK_TOKENS);
            }
        }
    }

    #[test]
    fn authored_text_trims_only_the_outer_whitespace_and_records_ordinary_counts() {
        assert!(split_text_with_counts(" \n\t ").is_empty());
        let source = "  Watch\n\n  <|endoftext|>  ";
        assert_eq!(
            split_text_with_counts(source),
            [(source.trim().to_owned(), count_tokens(source.trim()))]
        );
    }
}
