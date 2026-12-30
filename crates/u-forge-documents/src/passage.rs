use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use docling_core::DoclingDocument;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CancelToken, Conversion, ImportError, Issue, Source};

mod markdown;
mod unpaged;
pub(super) use unpaged::extract as unpaged;
mod section;
#[cfg(test)]
mod tests;

/// A passage is anchored at its first Docling item. A continuation appends
/// `@<character offset>` within that rendered item. Grid rows keep the exact
/// table ref and zero-based row instead. Regions are in reading order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Passage {
    pub source: Source,
    pub item_ref: String,
    pub regions: Vec<Region>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    pub headings: Vec<String>,
    pub text: String,
    pub table: Option<TableRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    /// Byte range in this revision's Markdown, not in the original file.
    MarkdownBytes(Range<usize>),
    /// One-based CSV record (including the first row).
    Record(usize),
    /// One-based absolute worksheet coordinates, independent of grid offsets.
    Sheet {
        name: String,
        row: usize,
        first_column: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    /// One-based PDF page. For a row the box is the enclosing table's.
    pub page_no: usize,
    pub bbox: Bounds,
    pub charspan: [usize; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub l: f64,
    pub t: f64,
    pub r: f64,
    pub b: f64,
    pub coord_origin: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableRow {
    /// Zero-based grid row, including row zero even if it resembles a header.
    pub row: usize,
    /// The index is the zero-based grid column, including empty cells.
    pub cells: Vec<String>,
    pub header: Header,
}

/// Geometric grids mark *every* first row as a header. Report observed
/// repetition rather than inferring labels across a page break.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Header {
    RepeatedFirstRow(Vec<String>),
    Columns(Vec<String>),
    Ambiguous,
}

fn repeated_first_rows(export: &Value) -> HashSet<&str> {
    let mut repeated = HashSet::new();
    if let Some(tables) = export["tables"].as_array() {
        for [left, right] in tables.array_windows() {
            let page = |t: &Value| t["prov"][0]["page_no"].as_u64();
            if let (Some(a), Some(b)) = (page(left), page(right))
                && b == a + 1
                && left["data"]["grid"][0] == right["data"]["grid"][0]
            {
                repeated.extend(
                    [left, right]
                        .into_iter()
                        .filter_map(|t| t["self_ref"].as_str()),
                );
            }
        }
    }
    repeated
}

pub(super) type Ranges = HashMap<(String, Option<usize>), Range<usize>>;

#[derive(Default)]
struct Extracted {
    passages: Vec<Passage>,
    ranges: Ranges,
}

impl Passage {
    pub(crate) fn locator(&self) -> (String, Option<usize>) {
        (self.item_ref.clone(), self.table.as_ref().map(|t| t.row))
    }
}

impl Extracted {
    fn push(&mut self, passage: Passage, location: Option<Range<usize>>) {
        if let Some(range) = location {
            self.ranges.insert(passage.locator(), range);
        }
        self.passages.push(passage);
    }
}

#[derive(Deserialize)]
struct Cell {
    text: String,
}

pub(super) fn extract(
    doc: &DoclingDocument,
    source: &Source,
    issues: &mut Vec<Issue>,
    cancel: &CancelToken,
) -> Result<(Vec<Passage>, Conversion), ImportError> {
    let export = doc.export_to_json_value();
    let repeated = repeated_first_rows(&export);
    let markdown = markdown::export(doc, cancel)?;
    let mut blocks = markdown
        .blocks
        .iter()
        .map(|range| &markdown.text[range.clone()]);
    let mut items = Vec::new();
    markdown::body(&export, &export["body"], &mut items);
    let mut passages = Extracted::default();
    let mut lists = markdown.lists.into_iter();
    let mut pictures = markdown.pictures.into_iter();
    let mut tables = markdown.tables.into_iter();
    let mut section = section::Section::default();
    for item in items {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        let label = item["label"].as_str().unwrap_or_default();
        let item_ref = item["self_ref"].as_str().unwrap_or_default();
        // Row zero may itself be data. Use the original grid, not the
        // Markdown separator row or an inferred column name.
        if matches!(label, "table" | "document_index" | "picture") {
            let figure = if label == "picture" {
                pictures.next()
            } else {
                tables.next()
            }
            .unwrap_or_default();
            // A decorative image contributes no passage or section break.
            let annotations = |key: &str| {
                markdown::references(&export, &item[key])
                    .filter_map(|a| {
                        let text = a["text"].as_str()?;
                        (!text.trim().is_empty()).then_some((a, text))
                    })
                    .peekable()
            };
            let mut captions = annotations("captions");
            let mut notes = annotations("footnotes");
            if label == "picture" && captions.peek().is_none() && notes.peek().is_none() {
                continue;
            }
            section.flush(source, &mut passages, cancel)?;
            for (caption, text) in captions {
                push_text(&mut section, caption, text, figure.caption.clone(), issues)?;
                section.flush(source, &mut passages, cancel)?;
            }
            if label != "picture"
                && let Some(regions) = regions(item, issues)?
            {
                let grid = Vec::<Vec<Cell>>::deserialize(&item["data"]["grid"])?;
                let mut header = Header::Ambiguous;
                for (row, cells) in grid.into_iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(ImportError::Cancelled);
                    }
                    let cells: Vec<_> = cells.into_iter().map(|c| c.text).collect();
                    if row == 0 && repeated.contains(item_ref) {
                        header = Header::RepeatedFirstRow(cells.clone());
                    }
                    if cells.iter().any(|text| !text.trim().is_empty()) {
                        passages.push(
                            Passage {
                                source: source.clone(),
                                item_ref: item_ref.to_owned(),
                                regions: regions.clone(),
                                location: None,
                                headings: section.path(),
                                text: cells.join("\t"),
                                table: Some(TableRow {
                                    row,
                                    cells,
                                    header: header.clone(),
                                }),
                            },
                            figure.rows.get(row).cloned(),
                        );
                    }
                }
            }
            for (i, (note, text)) in notes.enumerate() {
                push_text(
                    &mut section,
                    note,
                    text,
                    figure.notes.get(i).cloned(),
                    issues,
                )?;
                section.flush(source, &mut passages, cancel)?;
            }
            continue;
        }

        let list_text;
        let (body, location) = if label == "list_item" {
            let marker = item["marker"].as_str().unwrap_or_default();
            let body = item["text"].as_str().unwrap_or_default();
            list_text = format!("{marker} {body}");
            let text = list_text.trim();
            let location = lists.next().flatten().map(|range| {
                // Docling may prepend indentation or a bullet ("- (74) ").
                // Align within this item, keeping the original retrieval text
                // and the splitter's byte offsets even for repeated entries.
                if markdown.text[range.clone()].ends_with(text) {
                    range.end - text.len()..range.end
                } else {
                    range
                }
            });
            (text, location)
        } else {
            let text = blocks.next().ok_or(ImportError::MarkdownMismatch)?.trim();
            (text, markdown.text.substr_range(text).map(Range::from))
        };
        if matches!(label, "title" | "section_header") {
            section.flush(source, &mut passages, cancel)?;
            section.heading(body);
            continue;
        }
        // Keep numbered lookups and individual checkbox states discrete,
        // but split long items with the same heading budget as other prose.
        let discrete = matches!(
            label,
            "list_item" | "checkbox_selected" | "checkbox_unselected"
        );
        if discrete {
            section.flush(source, &mut passages, cancel)?;
        }
        push_text(&mut section, item, body, location, issues)?;
        if discrete {
            section.flush(source, &mut passages, cancel)?;
        }
    }
    if blocks.next().is_some() {
        return Err(ImportError::MarkdownMismatch);
    }
    section.flush(source, &mut passages, cancel)?;
    Ok((
        passages.passages,
        Conversion {
            ranges: passages.ranges,
            text: markdown.text,
        },
    ))
}

fn regions(item: &Value, issues: &mut Vec<Issue>) -> Result<Option<Vec<Region>>, ImportError> {
    let regions = Vec::<Region>::deserialize(&item["prov"])?;
    if regions.is_empty() {
        issues.push(Issue::MissingProvenance(
            item["self_ref"].as_str().unwrap_or_default().to_owned(),
        ));
        Ok(None)
    } else {
        Ok(Some(regions))
    }
}

fn push_text(
    section: &mut section::Section,
    item: &Value,
    text: &str,
    location: Option<Range<usize>>,
    issues: &mut Vec<Issue>,
) -> Result<(), ImportError> {
    if !text.is_empty()
        && let Some(regions) = regions(item, issues)?
    {
        section.push(
            item["self_ref"].as_str().unwrap_or_default().to_owned(),
            regions,
            location,
            text,
            item["text"].as_str().unwrap_or_default(),
        );
    }
    Ok(())
}
