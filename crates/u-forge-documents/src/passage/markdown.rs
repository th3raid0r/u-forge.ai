//! Pair Docling's streaming Markdown export with its JSON source map. PDF
//! body children are in reading order, including identical paragraphs. Never
//! locate a quote by searching for its text in the document.
use std::ops::Range;

use docling_core::{DoclingDocument, ImageMode, MarkdownStreamer, Node};
use serde_json::Value;

use crate::{CancelToken, ImportError};

#[derive(Default)]
pub(super) struct Markdown {
    pub text: String,
    pub blocks: Vec<Range<usize>>,
    pub lists: Vec<Option<Range<usize>>>,
    pub tables: Vec<Figure>,
    pub pictures: Vec<Figure>,
}

#[derive(Default)]
pub(super) struct Figure {
    pub caption: Option<Range<usize>>,
    pub rows: Vec<Range<usize>>,
    pub notes: Vec<Range<usize>>,
}

// Docling emits caption, grid and notes as separate blocks. The grid has
// one flattened header (possibly empty), one separator, then the body.
fn figure(text: &str, block: &str, caption: bool, table: Option<&docling_core::Table>) -> Figure {
    let location = |s: &str| text.substr_range(s).map(Range::from);
    let mut parts = block.split("\n\n");
    let mut figure = Figure::default();
    if caption {
        figure.caption = parts.next().and_then(location);
    }
    if let Some(table) = table {
        let headers = table.header_row_count().min(table.rows.len());
        let mut lines = parts.next().unwrap_or_default().lines();
        if let Some(header) = lines.next().and_then(location) {
            figure.rows.resize(headers, header);
            figure.rows.extend(lines.skip(1).filter_map(location));
        }
        figure.notes.extend(parts.filter_map(location));
    }
    figure
}

pub(super) fn export(doc: &DoclingDocument, cancel: &CancelToken) -> Result<Markdown, ImportError> {
    let mut stream = MarkdownStreamer::new(
        doc.strict_markdown,
        ImageMode::Placeholder,
        doc.compact_tables,
    );
    let mut markdown = Markdown::default();
    let mut links = doc.links.as_slice();
    render(doc.nodes(), &mut stream, &mut links, &mut markdown, cancel)?;
    markdown.text.push_str(&stream.finish());
    Ok(markdown)
}

fn render(
    nodes: &[Node],
    stream: &mut MarkdownStreamer,
    links: &mut &[(String, String)],
    markdown: &mut Markdown,
    cancel: &CancelToken,
) -> Result<(), ImportError> {
    // A list run is a single Markdown block, but the JSON has the original
    // marker and location of each item. Keep those as discrete lookups.
    for run in
        nodes.chunk_by(|a, b| matches!((a, b), (Node::ListItem { .. }, Node::ListItem { .. })))
    {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        let mut node = &run[0];
        while let Node::Located { inner, .. }
        | Node::Prov { inner, .. }
        | Node::ScriptText { inner, .. } = node
        {
            node = inner;
        }
        if let Node::Group { children, .. } = node {
            render(children, stream, links, markdown, cancel)?;
            continue;
        }
        let start = markdown.text.len();
        markdown
            .text
            .push_str(&stream.push(run, std::mem::take(links)));
        // Placeholder mode holds a bare picture for lookahead until the
        // next push. Close its block with an empty child list so its caption
        // and marker don't become part of the next paragraph or heading.
        if matches!(run[0], Node::Picture { .. }) {
            markdown
                .text
                .push_str(&stream.push(&[Node::PictureChildren(Vec::new())], &[]));
        }
        let block = markdown.text[start..].trim();
        match node {
            Node::ListItem { .. } => {
                // PDF list items occupy one line each. Never let an unusual
                // multiline run shift the locations of later lists.
                let lines = block.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>();
                if run.len() == 1 {
                    markdown
                        .lists
                        .push(markdown.text.substr_range(block).map(Range::from));
                } else if lines.len() == run.len() {
                    markdown.lists.extend(
                        lines
                            .into_iter()
                            .map(|s| markdown.text.substr_range(s).map(Range::from)),
                    );
                } else {
                    markdown.lists.extend(std::iter::repeat_n(None, run.len()));
                }
            }
            Node::Table(t) => markdown.tables.push(figure(
                &markdown.text,
                block,
                t.caption.as_ref().is_some_and(|c| !c.is_empty()),
                Some(t),
            )),
            Node::Picture { caption, .. } => markdown.pictures.push(figure(
                &markdown.text,
                block,
                caption.as_ref().is_some_and(|c| !c.is_empty()),
                None,
            )),
            _ => {}
        }
        if matches!(
            node,
            Node::Heading { .. }
                | Node::Paragraph { .. }
                | Node::LabeledText { .. }
                | Node::Code { .. }
                | Node::CheckboxItem { .. }
                | Node::Formula { .. }
                | Node::Caption { .. }
        ) {
            markdown.blocks.push(start..markdown.text.len());
        }
    }
    Ok(())
}

pub(super) fn body<'a>(export: &'a Value, parent: &'a Value, items: &mut Vec<&'a Value>) {
    for item in references(export, &parent["children"]) {
        if item["content_layer"] != "body" {
            continue;
        }
        if item["self_ref"]
            .as_str()
            .is_some_and(|r| r.starts_with("#/groups/"))
        {
            body(export, item, items);
        } else {
            items.push(item);
            if item["label"] == "list_item" {
                body(export, item, items);
            }
        }
    }
}

pub(super) fn references<'a>(
    export: &'a Value,
    refs: &'a Value,
) -> impl Iterator<Item = &'a Value> {
    refs.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| export.pointer(r["$ref"].as_str()?.strip_prefix('#')?))
}
