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
