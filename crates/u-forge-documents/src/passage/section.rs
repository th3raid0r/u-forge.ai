//! Keep Markdown offsets alongside source regions until the section is split.
use std::ops::Range;

use u_forge_core::{MAX_CHUNK_TOKENS, text};

use super::{CancelToken, ImportError, Passage, Region, Source};

#[derive(Default)]
pub(super) struct Section {
    headings: Vec<(usize, String)>,
    body: String,
    spans: Vec<Span>,
}

struct Span {
    bytes: Range<usize>,
    item_ref: String,
    regions: Vec<Region>,
}

impl Section {
    // Only called for a heading block, never a line of code or a table cell.
    pub(super) fn heading(&mut self, markdown: &str) {
        let title = markdown.trim_start_matches('#');
        let level = markdown.len() - title.len();
        self.headings.retain(|(parent, _)| *parent < level);
        if !title.trim().is_empty() {
            self.headings.push((level, title.trim().to_owned()));
        }
    }

    pub(super) fn path(&self) -> Vec<String> {
        self.headings.iter().map(|(_, h)| h.clone()).collect()
    }

    pub(super) fn push(&mut self, item_ref: String, regions: Vec<Region>, markdown: &str) {
        if !self.body.is_empty() {
            self.body.push_str("\n\n");
        }
        let start = self.body.len();
        self.body.push_str(markdown);
        self.spans.push(Span {
            bytes: start..self.body.len(),
            item_ref,
            regions,
        });
    }

    pub(super) fn flush(
        &mut self,
        source: &Source,
        passages: &mut Vec<Passage>,
        cancel: &CancelToken,
    ) -> Result<(), ImportError> {
        if self.spans.is_empty() {
            return Ok(());
        }
        let headings = self.path();
        // Meaning prefixes this same path on every prose input. Use the
        // graph's ordinary token budget, not bytes or a model-specific guess.
        let prefix = if headings.is_empty() {
            0
        } else {
            text::count_tokens(&format!("{}\n", headings.join(" ")))
        };
        let capacity = MAX_CHUNK_TOKENS.saturating_sub(prefix).max(1);
        let mut spans = self.spans.as_slice();
        for (offset, part) in text::splitter(capacity).chunk_indices(&self.body) {
            if cancel.is_cancelled() {
                return Err(ImportError::Cancelled);
            }
            let body = part.trim();
            if body.is_empty() {
                continue;
            }
            let start = offset + part.len() - part.trim_start().len();
            let end = start + body.len();
            spans = &spans[spans.partition_point(|span| span.bytes.end <= start)..];
            let first = &spans[0];
            // A second piece of the same item needs a distinct storage key.
            let mut item_ref = first.item_ref.clone();
            if start > first.bytes.start {
                item_ref.push_str(&format!("@{}", start - first.bytes.start));
            }
            let regions = spans
                .iter()
                .take_while(|s| s.bytes.start < end)
                .flat_map(|s| s.regions.iter().cloned())
                .collect();
            passages.push(Passage {
                source: source.clone(),
                item_ref,
                regions,
                headings: headings.clone(),
                text: body.to_owned(),
                table: None,
            });
        }
        self.body.clear();
        self.spans.clear();
        Ok(())
    }
}
