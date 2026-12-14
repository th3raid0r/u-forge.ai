//! Ordinary Lemonade streams only. Keep the original bytes for Rig and the
//! proxy's exact duplicate marker. SseByteStream discards partial blocks at EOF
//! and its scratch retention limit is not an input bound.

use anyhow::{Context, Result, ensure};
use futures::{StreamExt, stream};
use sse_stream::{Sse, SseByteStream};

// Per wire block, including metadata, comments and delimiter, not per HTTP read.
const MAX_BLOCK_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(super) struct Blocks {
    pending: Vec<u8>,
}

impl Blocks {
    /// Consume at most one block so a busy HTTP read cannot bypass backpressure.
    pub(super) fn next(&mut self, input: &mut &[u8]) -> Result<Option<Vec<u8>>> {
        while let Some((&byte, rest)) = input.split_first() {
            ensure!(
                self.pending.len() < MAX_BLOCK_BYTES,
                "Lemonade SSE block too large"
            );
            ensure!(
                byte == b'\n' || self.pending.last() != Some(&b'\r'),
                "Invalid Lemonade SSE line ending"
            );
            self.pending.push(byte);
            *input = rest;
            if byte == b'\n'
                && (self.pending.ends_with(b"\n\n") || self.pending.ends_with(b"\n\r\n"))
            {
                return Ok(Some(std::mem::take(&mut self.pending)));
            }
        }
        Ok(None)
    }

    pub(super) fn finish(self) -> Result<()> {
        ensure!(
            self.pending.iter().all(|&b| b == b'\n'),
            "Incomplete Lemonade SSE block"
        );
        Ok(())
    }
}

/// Decode one delimited block. Comments can produce no event. Validate the
/// entire block, including comments and ignored fields, before forwarding it.
pub(super) async fn decode(block: &[u8], valid_line: impl Fn(&str) -> bool) -> Result<Option<Sse>> {
    let text = std::str::from_utf8(block).context("Lemonade SSE block was not valid UTF-8")?;
    ensure!(text.lines().all(valid_line), "Malformed Lemonade SSE field");
    let input = stream::iter([Ok::<_, std::convert::Infallible>(block)]);
    SseByteStream::new(input)
        .next()
        .await
        .transpose()
        .context("Malformed Lemonade SSE block")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fragmented_utf8_mixed_endings_comments_and_multiline_data() {
        let wire = ": ping\n\nevent: progress\r\ndata: café\ndata: 🌍\n\r\ndata: [DONE]\r\n\r\n"
            .as_bytes();
        for split in 0..=wire.len() {
            let mut blocks = Blocks::default();
            let mut events = Vec::new();
            for mut chunk in [&wire[..split], &wire[split..]] {
                while let Some(block) = blocks.next(&mut chunk).unwrap() {
                    if let Some(event) = decode(&block, |_| true).await.unwrap() {
                        events.push((event.event, event.data));
                    }
                }
            }
            blocks.finish().unwrap();
            assert_eq!(
                events,
                [
                    (Some("progress".into()), Some("café\n🌍".into())),
                    (None, Some("[DONE]".into()))
                ]
            );
        }
    }

    #[test]
    fn cap_precedes_buffer_growth_and_resets_per_block() {
        let mut bytes = vec![b'x'; MAX_BLOCK_BYTES - 2];
        bytes.extend_from_slice(b"\n\ndata: next\n\n");
        let mut chunk = bytes.as_slice();
        let mut blocks = Blocks::default();
        assert_eq!(
            blocks.next(&mut chunk).unwrap().unwrap().len(),
            MAX_BLOCK_BYTES
        );
        assert_eq!(blocks.next(&mut chunk).unwrap().unwrap(), b"data: next\n\n");
        let full = vec![b':'; MAX_BLOCK_BYTES];
        assert!(blocks.next(&mut full.as_slice()).unwrap().is_none());
        assert!(blocks.next(&mut &b"\n"[..]).is_err());
    }

    #[tokio::test]
    async fn invalid_comment_and_unterminated_block_fail() {
        assert!(decode(b": \xff\n\n", |_| true).await.is_err());
        let mut blocks = Blocks::default();
        assert!(blocks.next(&mut &b"data: [DONE]\n"[..]).unwrap().is_none());
        assert!(blocks.finish().is_err());
    }
}
