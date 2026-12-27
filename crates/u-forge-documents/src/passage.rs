use std::collections::HashSet;

use docling_core::{
    DoclingDocument,
    chunker::{ChunkItemKind, HierarchicalChunker, TableFormat},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CancelToken, ImportError, Issue, Source};

/// Within a source revision, a Docling item ref plus an optional zero-based
/// table row locates the passage. Preserve all regions of joined paragraphs.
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
    // Docling's hierarchical items point directly into its JSON export.
    // Use its heading path and reading order, not the rendered table text:
    // triplets drop row zero and can turn a data cell into a column name.
    let mut items = Vec::new();
    HierarchicalChunker.chunk_with_format(doc, TableFormat::Markdown, &mut |chunk| {
        items.push(chunk);
        !cancel.is_cancelled()
    });
    if cancel.is_cancelled() {
        return Err(ImportError::Cancelled);
    }
    let export = doc.export_to_json_value();
    let repeated = repeated_first_rows(&export);
    let mut passages = Vec::new();
    for chunk in items {
        let headings = chunk.headings.unwrap_or_default();
        for item in chunk.doc_items {
            if cancel.is_cancelled() {
                return Err(ImportError::Cancelled);
            }
            let Some(value) = item
                .self_ref
                .strip_prefix('#')
                .and_then(|path| export.pointer(path))
                .filter(|v| v["prov"].as_array().is_some_and(|p| !p.is_empty()))
            else {
                issues.push(Issue::MissingProvenance(item.self_ref));
                continue;
            };
            let regions = Vec::<Region>::deserialize(&value["prov"])?;
            let passage = |text, table| Passage {
                source: source.clone(),
                item_ref: item.self_ref.clone(),
                regions: regions.clone(),
                headings: headings.clone(),
                text,
                table,
            };
            if item.kind == ChunkItemKind::Table {
                let grid = Vec::<Vec<Cell>>::deserialize(&value["data"]["grid"])?;
                let mut header = Header::Ambiguous;
                for (row, cells) in grid.into_iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(ImportError::Cancelled);
                    }
                    let cells: Vec<_> = cells.into_iter().map(|c| c.text).collect();
                    if row == 0 && repeated.contains(item.self_ref.as_str()) {
                        header = Header::RepeatedFirstRow(cells.clone());
                    }
                    if cells.iter().any(|text| !text.trim().is_empty()) {
                        passages.push(passage(
                            cells.join("\t"),
                            Some(TableRow {
                                row,
                                cells,
                                header: header.clone(),
                            }),
                        ));
                    }
                }
            } else {
                // The export keeps full inline prose but separates the list
                // marker from its body. Docling renders checkbox state in the
                // chunk, not in the exported option text.
                let label = value["label"].as_str();
                let text = if item.kind != ChunkItemKind::Text
                    || matches!(label, Some("checkbox_selected" | "checkbox_unselected"))
                {
                    item.text.to_string()
                } else if label == Some("list_item")
                    && let Some(marker) = value["marker"].as_str().filter(|s| !s.is_empty())
                    && let Some(body) = value["text"].as_str()
                {
                    format!("{marker} {body}")
                } else {
                    value["text"].as_str().unwrap_or(&item.text).to_owned()
                };
                if !text.trim().is_empty() {
                    passages.push(passage(text, None));
                }
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(ImportError::Cancelled);
    }
    Ok(passages)
}
