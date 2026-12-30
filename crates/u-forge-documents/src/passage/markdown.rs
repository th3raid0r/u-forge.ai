//! Pair Docling's streaming Markdown export with its JSON source map. PDF
//! body children are in reading order, including identical paragraphs. Never
//! locate a quote by searching for its text in the document.
use std::ops::Range;

use docling::InputFormat;
use docling_core::{ContentLayer, DoclingDocument, ImageMode, MarkdownStreamer, Node};
use serde_json::Value;

use crate::{CancelToken, Format, ImportError};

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
pub(super) fn figure(
    text: &str,
    block: &str,
    caption: bool,
    table: Option<&docling_core::Table>,
) -> Figure {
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

// Docling streams list runs as one block. Keep ordinary one-line choices
// discrete, without splitting a multiline choice at an arbitrary line break.
pub(super) fn list_items(block: &str, count: usize) -> Vec<&str> {
    if count > 1 {
        let lines = block.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>();
        if lines.len() == count {
            return lines;
        }
    }
    vec![block]
}

pub(super) fn export(doc: &DoclingDocument, cancel: &CancelToken) -> Result<Markdown, ImportError> {
    let (text, blocks) = render(doc, Format::PDF, cancel)?;
    let mut markdown = Markdown {
        text,
        ..Markdown::default()
    };
    for Block {
        node, range, count, ..
    } in blocks
    {
        let block = markdown.text[range.clone()].trim();
        match node {
            Node::ListItem { .. } => {
                let items = list_items(block, count);
                if items.len() == count {
                    markdown.lists.extend(
                        items
                            .into_iter()
                            .map(|s| markdown.text.substr_range(s).map(Range::from)),
                    );
                } else {
                    // Never let an unusual multiline run shift later PDF locations.
                    markdown.lists.extend(std::iter::repeat_n(None, count));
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
            markdown.blocks.push(range);
        }
    }
    Ok(markdown)
}

/// Both projections consume the same streaming export. The PDF projection
/// pairs these ranges with JSON geometry; other backends may lower a richer
/// item tree to different nodes, so use those rendered nodes directly.
pub(super) struct Block<'a> {
    pub node: &'a Node,
    pub range: Range<usize>,
    pub count: usize,
    pub sheet: Option<&'a str>,
    pub top_left: Option<(usize, usize)>,
}

pub(super) fn render<'a>(
    doc: &'a DoclingDocument,
    format: Format,
    cancel: &CancelToken,
) -> Result<(String, Vec<Block<'a>>), ImportError> {
    let mut writer = Writer {
        stream: MarkdownStreamer::new(
            doc.strict_markdown,
            ImageMode::Placeholder,
            doc.compact_tables,
        ),
        links: &doc.links,
        preamble: matches!(format.0, InputFormat::Html | InputFormat::Epub),
    };
    let mut text = String::new();
    let mut blocks = Vec::new();
    render_nodes(
        doc.nodes(),
        None,
        &mut writer,
        &mut text,
        &mut blocks,
        cancel,
    )?;
    text.push_str(&writer.stream.finish());
    Ok((text, blocks))
}

struct Writer<'a> {
    stream: MarkdownStreamer,
    links: &'a [(String, String)],
    preamble: bool,
}

impl Writer<'_> {
    // Docling infers furniture before the first HTML heading, including
    // EPUB's joined spine. Render opening prose, not <title> or footers.
    fn content<'a>(&mut self, run: &'a [Node]) -> &'a [Node] {
        match &run[0] {
            Node::Heading { .. } => self.preamble = false,
            Node::Furniture {
                layer: ContentLayer::Furniture,
                inner,
            } if self.preamble
                && matches!(**inner, Node::Paragraph { .. } | Node::InlineGroup { .. }) =>
            {
                return std::slice::from_ref(inner);
            }
            _ => {}
        }
        run
    }
}

fn render_nodes<'a>(
    nodes: &'a [Node],
    sheet: Option<&'a str>,
    writer: &mut Writer<'a>,
    text: &mut String,
    blocks: &mut Vec<Block<'a>>,
    cancel: &CancelToken,
) -> Result<(), ImportError> {
    for run in
        nodes.chunk_by(|a, b| matches!((a, b), (Node::ListItem { .. }, Node::ListItem { .. })))
    {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        let run = writer.content(run);
        let mut node = &run[0];
        let mut top_left = None;
        loop {
            node = match node {
                Node::Prov { inner, bbox, .. } => {
                    if sheet.is_some() {
                        top_left = Some((bbox[0] as usize, bbox[1] as usize));
                    }
                    inner
                }
                Node::Located { inner, .. }
                | Node::ScriptText { inner, .. }
                | Node::Commented { inner, .. } => inner,
                _ => break,
            };
        }
        if let Node::Group {
            children,
            label,
            name,
            layer,
        } = node
        {
            if layer.is_none() {
                let sheet = if label == "sheet" {
                    name.as_deref()
                } else {
                    sheet
                };
                render_nodes(children, sheet, writer, text, blocks, cancel)?;
            }
            continue;
        }
        let start = text.len();
        text.push_str(&writer.stream.push(run, std::mem::take(&mut writer.links)));
        // Placeholder mode holds a bare picture for lookahead until the
        // next push. Close it before measuring the next block.
        if matches!(run[0], Node::Picture { .. }) {
            text.push_str(
                &writer
                    .stream
                    .push(&[Node::PictureChildren(Vec::new())], &[]),
            );
        }
        blocks.push(Block {
            node,
            range: start..text.len(),
            count: run.len(),
            sheet,
            top_left,
        });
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
