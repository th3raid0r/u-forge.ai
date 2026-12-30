//! For reflowable documents, Docling's rendered nodes (not its JSON tree)
//! determine reading order and the exact ranges in the shared reader.
use docling::InputFormat;
use docling_core::{DoclingDocument, Node, Table};

use super::{Extracted, Header, Location, Passage, TableRow, markdown, section::Section};
use crate::{CancelToken, Conversion, Format, ImportError, Source};

pub(crate) fn extract(
    doc: &DoclingDocument,
    source: &Source,
    format: Format,
    cancel: &CancelToken,
) -> Result<(Vec<Passage>, Conversion), ImportError> {
    let (text, blocks) = markdown::render(doc, format, cancel)?;
    let mut out = Extracted::default();
    let mut section = Section::default();
    let mut sheet = None;
    for (i, block) in blocks.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        let body = text[block.range.clone()].trim();
        if body.is_empty() {
            continue;
        }
        if sheet != block.sheet {
            section.flush(source, &mut out, cancel)?;
            section = Section::default();
            sheet = block.sheet;
            if let Some(name) = sheet {
                section.heading(name);
            }
        }
        let item_ref = format!("#/nodes/{i}");
        match block.node {
            Node::Heading { .. } => {
                section.flush(source, &mut out, cancel)?;
                section.heading(body);
            }
            Node::ListItem { .. } | Node::CheckboxItem { .. } => {
                section.flush(source, &mut out, cancel)?;
                for (n, item) in choices(body, block.count).into_iter().enumerate() {
                    section.unpaged(format!("{item_ref}/{n}"), &text, item);
                    section.flush(source, &mut out, cancel)?;
                }
            }
            Node::Table(table) => {
                section.flush(source, &mut out, cancel)?;
                let caption = table.caption.as_ref().is_some_and(|s| !s.is_empty());
                let figure = markdown::figure(&text, body, caption, Some(table));
                if let Some(range) = figure.caption {
                    section.unpaged(format!("{item_ref}/caption"), &text, &text[range]);
                    section.flush(source, &mut out, cancel)?;
                }
                let header = columns(table);
                for (row, cells) in table.rows.iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(ImportError::Cancelled);
                    }
                    if cells.iter().all(|v| v.trim().is_empty()) {
                        continue;
                    }
                    let range = figure
                        .rows
                        .get(row)
                        .ok_or(ImportError::MarkdownMismatch)?
                        .clone();
                    let location = match (sheet, block.top_left) {
                        (Some(name), Some((left, top))) => Location::Sheet {
                            name: name.to_owned(),
                            row: top + row + 1,
                            first_column: left + 1,
                        },
                        _ if format.0 == InputFormat::Csv => Location::Record(row + 1),
                        _ => Location::MarkdownBytes(range.clone()),
                    };
                    out.push(
                        Passage {
                            source: source.clone(),
                            item_ref: item_ref.clone(),
                            regions: vec![],
                            location: Some(location),
                            headings: section.path(),
                            text: cells.join("\t"),
                            table: Some(TableRow {
                                row,
                                cells: cells.clone(),
                                header: header.clone(),
                            }),
                        },
                        Some(range),
                    );
                }
                for (n, range) in figure.notes.into_iter().enumerate() {
                    section.unpaged(format!("{item_ref}/note/{n}"), &text, &text[range]);
                    section.flush(source, &mut out, cancel)?;
                }
            }
            Node::Picture { caption, .. } => {
                if caption.as_ref().is_some_and(|c| !c.is_empty()) {
                    let figure = markdown::figure(&text, body, true, None);
                    if let Some(range) = figure.caption {
                        section.unpaged(item_ref, &text, &text[range]);
                    }
                }
            }
            _ => section.unpaged(item_ref, &text, body),
        }
    }
    section.flush(source, &mut out, cancel)?;
    Ok((
        out.passages,
        Conversion {
            text,
            ranges: out.ranges,
        },
    ))
}

// Docling emits a hard break inside an item as two spaces and a newline.
// Keep the original slice (including that break) for the reader's byte range.
fn choices(block: &str, count: usize) -> Vec<&str> {
    if count == 1 || !block.contains("  \n") {
        return markdown::list_items(block, count);
    }
    let mut items = Vec::with_capacity(count);
    let mut start = 0;
    for (end, _) in block.match_indices('\n') {
        let item = &block[start..end];
        if item.ends_with("  ") {
            continue;
        }
        if !item.is_empty() {
            items.push(item);
        }
        start = end + 1;
    }
    items.push(&block[start..]);
    if items.len() == count {
        items
    } else {
        vec![block]
    }
}

impl Section {
    fn unpaged(&mut self, item_ref: String, text: &str, body: &str) {
        let range = text.substr_range(body).map(Into::into);
        self.push(item_ref, vec![], range, body, "");
    }
}

// Use the converter's flagged header rows, not GFM's mandatory first line.
fn columns(table: &Table) -> Header {
    let count = table.column_header_row_count();
    if count == 0 {
        return Header::Ambiguous;
    }
    let mut labels = Vec::new();
    for row in table.rows.iter().take(count) {
        for (column, value) in row.iter().enumerate() {
            if column == labels.len() {
                labels.push(String::new());
            }
            let label = &mut labels[column];
            if !value.is_empty() && value != label {
                if !label.is_empty() {
                    label.push_str(" / ");
                }
                label.push_str(value);
            }
        }
    }
    Header::Columns(labels)
}
