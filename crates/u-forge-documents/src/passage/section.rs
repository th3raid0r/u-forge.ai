//! Keep Markdown offsets alongside source regions until the section is split.
use std::ops::Range;

use u_forge_core::{MAX_CHUNK_TOKENS, text};

use super::{CancelToken, Extracted, ImportError, Passage, Region, Source};

#[derive(Default)]
pub(super) struct Section {
    headings: Vec<(usize, String)>,
    body: String,
    spans: Vec<Span>,
}

struct Span {
    chars: Range<usize>,
    bytes: Range<usize>,
    location: Option<Range<usize>>,
    item_ref: String,
    regions: Vec<Region>,
    offsets: Offsets,
}

enum Offsets {
    Direct,
    // Rendered character boundary for each source character boundary.
    Escaped(Vec<usize>),
    Unknown,
}

impl Offsets {
    fn new(markdown: &str, len: usize, source: &str, source_len: usize) -> Self {
        if len == source_len {
            return Self::Direct;
        }
        // Docling's PDF prose is already escaped in Markdown, but JSON
        // provenance counts unescaped Unicode characters. Verify the whole
        // correspondence; don't guess at other markup such as code fences.
        let mut rest = markdown;
        let mut boundaries = vec![0];
        let mut offset = 0;
        for ch in source.chars() {
            let mut buf = [0; 4];
            let rendered = match ch {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '_' => "\\_",
                _ => ch.encode_utf8(&mut buf),
            };
            let Some(tail) = rest.strip_prefix(rendered) else {
                return Self::Unknown;
            };
            rest = tail;
            offset += rendered.chars().count();
            boundaries.push(offset);
        }
        if rest.is_empty() && boundaries.len() - 1 == source_len {
            Self::Escaped(boundaries)
        } else {
            Self::Unknown
        }
    }
}

impl Span {
    fn cite(&self, chunk: Range<usize>, out: &mut Vec<Region>) {
        let start = chunk.start.saturating_sub(self.chars.start);
        let end = chunk.end.min(self.chars.end) - self.chars.start;
        let (start, end) = match &self.offsets {
            Offsets::Direct => (start, end),
            // Round outwards if a split lands inside a single escape.
            Offsets::Escaped(boundaries) => (
                boundaries.partition_point(|&i| i <= start) - 1,
                boundaries.partition_point(|&i| i < end),
            ),
            Offsets::Unknown => {
                out.extend_from_slice(&self.regions);
                return;
            }
        };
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

    pub(super) fn push(
        &mut self,
        item_ref: String,
        regions: Vec<Region>,
        location: Option<Range<usize>>,
        markdown: &str,
        source: &str,
    ) {
        if !self.body.is_empty() {
            self.body.push_str("\n\n");
        }
        let start = self.spans.last().map_or(0, |s| s.chars.end + 2);
        self.body.push_str(markdown);
        let len = markdown.chars().count();
        let source_len = regions.last().map_or(0, |r| r.charspan[1]);
        self.spans.push(Span {
            chars: start..start + len,
            bytes: self.body.len() - markdown.len()..self.body.len(),
            location,
            offsets: if regions.is_empty() {
                Offsets::Direct
            } else {
                Offsets::new(markdown, len, source, source_len)
            },
            item_ref,
            regions,
        });
    }

    pub(super) fn flush(
        &mut self,
        source: &Source,
        passages: &mut Extracted,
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
            let mut last = first;
            for span in spans.iter().take_while(|s| s.chars.start < end) {
                last = span;
                span.cite(start..end, &mut regions);
            }
            // Splitter bytes address the section, not the original export:
            // an uncited item or picture can sit between contributing spans.
            let location = first
                .location
                .as_ref()
                .zip(last.location.as_ref())
                .map(|(a, b)| {
                    let offset =
                        part.byte_offset + part.chunk.len() - part.chunk.trim_start().len();
                    // A grid annotation or list marker can differ from the
                    // exported syntax. Mark its block rather than guessing offsets.
                    if a.len() != first.bytes.len() || b.len() != last.bytes.len() {
                        return a.start..b.end;
                    }
                    a.start + (offset - first.bytes.start)
                        ..b.start + (offset + body.len() - last.bytes.start)
                });
            passages.push(
                Passage {
                    source: source.clone(),
                    item_ref,
                    location: if first.regions.is_empty() {
                        location.clone().map(super::Location::MarkdownBytes)
                    } else {
                        None
                    },
                    regions,
                    headings: headings.clone(),
                    text: body.to_owned(),
                    table: None,
                },
                location,
            );
        }
        self.body.clear();
        self.spans.clear();
        Ok(())
    }
}
