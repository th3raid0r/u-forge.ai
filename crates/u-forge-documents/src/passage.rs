use std::collections::HashSet;

use docling_core::DoclingDocument;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CancelToken, ImportError, Issue, Source};

mod markdown;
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
    pub headings: Vec<String>,
    pub text: String,
    pub table: Option<TableRow>,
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

#[derive(Deserialize)]
struct Cell {
    text: String,
}

pub(super) fn extract(
    doc: &DoclingDocument,
    source: &Source,
    issues: &mut Vec<Issue>,
    cancel: &CancelToken,
) -> Result<Vec<Passage>, ImportError> {
    let export = doc.export_to_json_value();
    let repeated = repeated_first_rows(&export);
    let markdown = markdown::export(doc, cancel)?;
    let mut blocks = markdown
        .blocks
        .iter()
        .map(|range| &markdown.text[range.clone()]);
    let mut items = Vec::new();
    markdown::body(&export, &export["body"], &mut items);
    let mut passages = Vec::new();
    let mut section = section::Section::default();
    for item in items {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        let label = item["label"].as_str().unwrap_or_default();
        let item_ref = item["self_ref"].as_str().unwrap_or_default();
        let table = matches!(label, "table" | "document_index");
        if table || label == "picture" {
            section.flush(source, &mut passages, cancel)?;
            for caption in markdown::references(&export, &item["captions"]) {
                standalone(
                    caption,
                    caption["text"].as_str().unwrap_or_default(),
                    &section,
                    source,
                    issues,
                    &mut passages,
                )?;
            }
            if table && let Some(regions) = regions(item, issues)? {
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
                        passages.push(Passage {
                            source: source.clone(),
                            item_ref: item_ref.to_owned(),
                            regions: regions.clone(),
                            headings: section.path(),
                            text: cells.join("\t"),
                            table: Some(TableRow {
                                row,
                                cells,
                                header: header.clone(),
                            }),
                        });
                    }
                }
            }
            for note in markdown::references(&export, &item["footnotes"]) {
                standalone(
                    note,
                    note["text"].as_str().unwrap_or_default(),
                    &section,
                    source,
                    issues,
                    &mut passages,
                )?;
            }
            continue;
        }

        if label == "list_item" {
            section.flush(source, &mut passages, cancel)?;
            let marker = item["marker"].as_str().unwrap_or_default();
            let body = item["text"].as_str().unwrap_or_default();
            standalone(
                item,
                format!("{marker} {body}").trim(),
                &section,
                source,
                issues,
                &mut passages,
            )?;
            continue;
        }

        let block = blocks.next().ok_or(ImportError::MarkdownMismatch)?;
        let body = block.trim();
        if matches!(label, "title" | "section_header") {
            section.flush(source, &mut passages, cancel)?;
            section.heading(body);
        } else if matches!(label, "checkbox_selected" | "checkbox_unselected") {
            section.flush(source, &mut passages, cancel)?;
            standalone(item, body, &section, source, issues, &mut passages)?;
        } else if !body.is_empty()
            && let Some(regions) = regions(item, issues)?
        {
            section.push(item_ref.to_owned(), regions, body);
        }
    }
    if blocks.next().is_some() {
        return Err(ImportError::MarkdownMismatch);
    }
    section.flush(source, &mut passages, cancel)?;
    Ok(passages)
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

fn standalone(
    item: &Value,
    text: &str,
    section: &section::Section,
    source: &Source,
    issues: &mut Vec<Issue>,
    passages: &mut Vec<Passage>,
) -> Result<(), ImportError> {
    if !text.is_empty()
        && let Some(regions) = regions(item, issues)?
    {
        passages.push(Passage {
            source: source.clone(),
            item_ref: item["self_ref"].as_str().unwrap_or_default().to_owned(),
            regions,
            headings: section.path(),
            text: text.to_owned(),
            table: None,
        });
    }
    Ok(())
}
