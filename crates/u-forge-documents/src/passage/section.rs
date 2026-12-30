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
    chars: Range<usize>,
    item_ref: String,
    regions: Vec<Region>,
}

impl Span {
    fn cite(&self, chunk: Range<usize>, out: &mut Vec<Region>) {
        // Docling can join one paragraph across several PDF pages. Intersect
        // item-local character spans, never byte offsets. If Markdown added
        // markup (e.g. code fences), keep the original item boxes rather than
        // claim a character mapping we don't have.
        if self
            .regions
            .last()
            .is_none_or(|r| r.charspan[1] != self.chars.len())
        {
            out.extend_from_slice(&self.regions);
            return;
        }
        let start = chunk.start.saturating_sub(self.chars.start);
        let end = chunk.end - self.chars.start;
        for r in &self.regions {
            let left = start.max(r.charspan[0]);
            let right = end.min(r.charspan[1]);
            if left < right {
                out.push(Region {
                    charspan: [left, right],
                    ..r.clone()
                });
            }
        }
    }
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
        let start = self.spans.last().map_or(0, |s| s.chars.end + 2);
        self.body.push_str(markdown);
        self.spans.push(Span {
            chars: start..start + markdown.chars().count(),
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
        for part in text::splitter(capacity).chunk_char_indices(&self.body) {
            if cancel.is_cancelled() {
                return Err(ImportError::Cancelled);
            }
            let body = part.chunk.trim();
            if body.is_empty() {
                continue;
            }
            let start =
                part.char_offset + part.chunk.chars().take_while(|c| c.is_whitespace()).count();
            let end = start + body.chars().count();
            spans = &spans[spans.partition_point(|span| span.chars.end <= start)..];
            let first = &spans[0];
            // A second piece of the same item needs a distinct storage key.
            let mut item_ref = first.item_ref.clone();
            if start > first.chars.start {
                item_ref.push_str(&format!("@{}", start - first.chars.start));
            }
            let mut regions = Vec::new();
            for span in spans.iter().take_while(|s| s.chars.start < end) {
                span.cite(start..end, &mut regions);
            }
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
