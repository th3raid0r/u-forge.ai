//! Presentation only. Never use the document as the source of a turn.
use super::*;
use gpui::base::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, RangeHighlight,
    RenderedText, SelectionFormat, TextView, TextViewState, TextViewStyle, markdown_ast::Node,
};
use gpui::component::tooltip::Tooltip;
use gpui::{AnyElement, Image, ImageFormat, ImageSource, Overflow, StyleRefinement, Subscription};
use std::ops::Range;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, Ordering},
};

// Kit omits images from plain text. Observe its existing parse (possibly on a
// worker) without replacing any nodes or changing how their URLs are handled.
#[derive(Clone, Default)]
struct ImagePresence(Arc<AtomicBool>);

impl MarkdownPlugin for ImagePresence {
    fn name(&self) -> &str {
        "chat-image-presence"
    }

    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        if matches!(node, Node::Image(_) | Node::ImageReference(_)) {
            self.0.store(true, Ordering::Relaxed);
        }
        None
    }
}

// Delivery can precede the first layout (or the row may never be mounted).
// Ask Kit's own Markdown parser which destinations to pin, once at completion.
// In particular a code sample is not evidence and cannot hide a script link.
#[derive(Clone, Default)]
struct CitationDestinations(Arc<parking_lot::Mutex<Vec<String>>>);

impl MarkdownPlugin for CitationDestinations {
    fn name(&self) -> &str {
        "chat-citation-destinations"
    }

    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        if let Node::Link(link) = node
            && !link.children.is_empty()
            && (link.url.starts_with("cite:") || link.url.starts_with("id:"))
        {
            self.0.lock().push(link.url.clone());
        }
        None
    }
}

fn destinations(prose: &str) -> Vec<String> {
    if !prose.contains("](") || !(prose.contains("cite:") || prose.contains("id:")) {
        return Vec::new();
    }
    let urls = CitationDestinations::default();
    let extensions = MarkdownExtensions::default()
        .raw_html(false)
        .plugin(urls.clone());
    if gpui::base::text::editor_host::parse_markdown(prose, Arc::new(extensions)).is_err() {
        return Vec::new();
    }
    std::mem::take(&mut *urls.0.lock())
}

pub(crate) struct InlineLink {
    pub label: String,
    pub open: Arc<dyn Fn(&mut App) + Send + Sync>,
}

pub(crate) type InlineLinks = std::collections::HashMap<String, InlineLink>;

#[derive(Default)]
pub(super) struct Answer {
    destinations: Vec<String>,
    links: Arc<InlineLinks>,
    /// Prose before this range goes to Markdown; diagnostics after it stay literal.
    /// The intervening script citations are presented as links only.
    sources: Range<usize>,
    document: Option<Entity<TextViewState>>,
    images: ImagePresence,
    observer: Option<Subscription>,
    literal: bool,
    reconcile_references: bool,
    parser_revision: u64,
    wait_for_deselection: Option<Subscription>,
    // Source bytes, not window coordinates or a search for repeated words.
    selection: Option<AnchoredSelection>,
}

struct AnchoredSelection {
    source: Range<usize>,
    rendered: RenderedText,
    range: Range<usize>,
}

impl AnchoredSelection {
    fn paint(
        source: Range<usize>,
        previous: Option<&Self>,
        doc: &Entity<TextViewState>,
        cx: &mut App,
    ) -> Option<Self> {
        let rendered = doc.read(cx).rendered_text();
        let mut range = rendered.range_for_source(source.clone())?;
        // Closing a fence can assign the last spaces to the following
        // newline in Kit's source map. Only recover trailing whitespace:
        // new markup can put a different token at the same rendered offset.
        if let Some(previous) = previous {
            let old = &previous.rendered.as_str()[previous.range.clone()];
            if rendered.as_str()[range.start..].starts_with(old)
                && range.len() >= old.trim_end().len()
            {
                range.end = range.start + old.len();
            }
        }
        let color = gpui::base::Theme::global(cx).tokens.colors.selection;
        doc.update(cx, |state, cx| {
            state.clear_selection(cx);
            state.set_range_highlights([RangeHighlight::new(range.clone(), color)], cx)
        })
        .ok()?;
        Some(Self {
            source,
            rendered,
            range,
        })
    }
}

impl Answer {
    fn literal_text<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.sources.is_empty() {
            return text.into();
        }
        [&text[..self.sources.start], &text[self.sources.end..]]
            .concat()
            .into()
    }

    pub(super) fn selected_text(&self, cx: &App) -> Option<String> {
        if let Some(selection) = &self.selection {
            return Some(selection.rendered.as_str()[selection.range.clone()].to_owned());
        }
        let doc = self.document.as_ref()?.read(cx);
        let mut text = doc.selected_text();
        // Base serializes a block separator even for a drag inside one
        // line. Remove only a provably synthetic newline, never indentation.
        if let Some(line) = text.strip_suffix('\n')
            && let Some(range) = doc.selected_source_range()
            && {
                let rendered = doc.rendered_text();
                rendered.source().get(range.clone()) == Some(line)
                    || (!rendered.source().ends_with('\n')
                        && rendered
                            .range_for_source(range)
                            .is_some_and(|r| &rendered.as_str()[r] == line))
            }
        {
            text.pop();
        }
        (!text.is_empty()).then_some(text)
    }
}

// History has no separate diagnostic field. Recognize the terminal strings
// written by ChatRunTerminal::assistant_text without rewriting stored bytes.
pub(super) fn restored_answer_end(text: &str) -> usize {
    let mut end = text.len();
    for marker in [
        "\n[Assistant reached the model call limit (",
        "\n[Agent budget stop:",
        "\n[Agent repeat stop:",
        "\n[Agent error:",
        "\n[Error:",
        "\n[Agent stream closed without a terminal event]",
        "\n[native Rig answer stream closed without a terminal event]",
    ] {
        if text.ends_with(']')
            && let Some(i) = text.rfind(marker)
        {
            end = end.min(i);
        }
    }
    for status in [
        "[Cancelled]",
        "[Superseded]",
        "[Chat receiver closed]",
        "Chat unavailable — Lemonade Server not connected.",
        "No response was received.",
    ] {
        if let Some(prefix) = text.strip_suffix(status) {
            end = end.min(prefix.trim_end_matches('\n').len());
        }
    }
    if let Some(i) = text.rfind("Runtime profile reload failed: ") {
        end = end.min(i);
    }
    end
}

impl ChatMessageView {
    pub(crate) fn inline_destinations(&self) -> &[String] {
        self.answer.as_ref().map_or(&[], |a| &a.destinations)
    }

    pub(crate) fn set_inline_links(&mut self, links: InlineLinks) {
        if let Some(answer) = &mut self.answer {
            answer.links = Arc::new(links);
        }
    }

    pub(crate) fn has_script_sources(&self) -> bool {
        self.answer
            .as_ref()
            .is_some_and(|answer| !answer.sources.is_empty())
    }

    pub(crate) fn answer_source(&self) -> Option<&str> {
        self.answer.as_ref().map(|a| &self.text[..a.sources.end])
    }

    #[cfg(any(test, feature = "ui-driver"))]
    pub(crate) fn document(&self) -> Option<Entity<TextViewState>> {
        self.answer.as_ref()?.document.clone()
    }

    pub(crate) fn append_answer(&mut self, delta: &str, cx: &mut Context<Self>) {
        self.append_text(delta, cx);
        self.live_answer = true;
        self.anchor_selection(cx);
        if let Some(answer) = &mut self.answer {
            let previous = answer.sources.start;
            let prose = references::prose(&self.text, self.supplied_sources.as_deref());
            answer.sources = prose.len()..self.text.len();
            if let Some(doc) = &answer.document {
                if previous < prose.len() {
                    doc.update(cx, |state, cx| state.push_str(&prose[previous..], cx));
                } else if previous > prose.len() {
                    // A streamed block may have arrived across multiple deltas.
                    doc.update(cx, |state, cx| state.set_text(prose, cx));
                }
            }
            self.sync_literal_sources(cx);
        }
    }

    // Base Select All covers the current document and drag endpoints can
    // move on reflow. Hand a settled selection back as a fixed Kit highlight.
    fn anchor_selection(&mut self, cx: &mut App) {
        if let Some(answer) = &mut self.answer
            && answer.selection.is_none()
            && let Some(doc) = &answer.document
            && !doc.read(cx).is_selecting()
            && let Some(source) = doc.read(cx).selected_source_range()
        {
            answer.selection = AnchoredSelection::paint(source, None, doc, cx);
        }
    }

    pub(crate) fn clear_anchor(&mut self, cx: &mut App) {
        if let Some(answer) = &mut self.answer
            && answer.selection.take().is_some()
            && let Some(doc) = &answer.document
        {
            doc.update(cx, |state, cx| state.clear_range_highlights(cx));
        }
    }

    pub(crate) fn finish_answer(&mut self, end: usize, cx: &mut Context<Self>) {
        debug_assert_eq!(self.role, ChatMessageRole::Assistant);
        // A definition can resolve a reference outside Kit's append tail.
        // Reparse once at the segment boundary, on the same offline view.
        if self.live_answer
            && let Some(answer) = &mut self.answer
            && answer.document.is_some()
            && self.text[..end].contains("]:")
        {
            answer.reconcile_references = true;
        }
        self.live_answer = false;
        if self.answer.is_none() {
            self.prepare_answer(end);
        }
        if let Some(answer) = &mut self.answer {
            answer.destinations = destinations(&self.text[..answer.sources.start]);
        }
        self.sync_literal_sources(cx);
        cx.notify();
    }

    fn sync_literal_sources(&self, cx: &mut App) {
        if let Some(answer) = &self.answer
            && !answer.sources.is_empty()
            && let Some(body) = &self.body
        {
            body.update(cx, |field, cx| {
                field.replace_content_preserving_selection(&answer.literal_text(&self.text), cx);
            });
        }
    }

    fn prepare_answer(&mut self, end: usize) {
        if !self.text[..end].trim().is_empty() {
            self.answer = Some(Answer {
                sources: references::prose(&self.text[..end], self.supplied_sources.as_deref())
                    .len()..end,
                ..Default::default()
            });
        }
    }

    fn document_changed(&mut self, doc: Entity<TextViewState>, cx: &mut Context<Self>) {
        let state = doc.read(cx);
        if state.is_parsing() {
            return;
        }
        let Some(answer) = &mut self.answer else {
            return;
        };
        if answer.document.as_ref() != Some(&doc) {
            return;
        }
        let rendered = state.rendered_text();
        if let Some(selection) = &answer.selection
            && selection.rendered != rendered
        {
            answer.selection =
                AnchoredSelection::paint(selection.source.clone(), Some(selection), &doc, cx);
        }
        if rendered.source().len() < answer.sources.start && !rendered.source().is_empty() {
            return;
        }
        // A prefix such as an empty heading can gain visible content
        // on the next append. Keep its configured parser even while
        // the selectable literal fallback is on screen.
        let literal = rendered.is_empty()
            && (rendered.source().is_empty() || !answer.images.0.load(Ordering::Relaxed));
        if literal != answer.literal {
            answer.literal = literal;
            cx.notify();
        }
        if literal {
            self.body.get_or_insert_with(|| {
                cx.new(|cx| {
                    MessageBody::new(
                        &answer.literal_text(&self.text),
                        rgba(0xcdd6f4ff).into(),
                        cx,
                    )
                })
            });
        } else if !self
            .body
            .as_ref()
            .is_some_and(|body| body.read(cx).selection_active())
        {
            self.body = None;
        }
        // Wait for any pending layout-time reference reconciliation.
        if !self.live_answer && !answer.reconcile_references {
            answer.observer = None;
        }
    }

    pub(super) fn render_answer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.live_answer && self.answer.is_none() {
            self.prepare_answer(self.text.len());
            self.sync_literal_sources(cx);
        }
        let answer = self.answer.as_mut()?;
        if answer.literal {
            return None;
        }
        // Pending or incomplete markup may still have a literal selection.
        if let Some(body) = &self.body
            && body.read(cx).selection_active()
        {
            answer.wait_for_deselection.get_or_insert_with(|| {
                cx.observe(body, |_, body, cx| {
                    if !body.read(cx).selection_active() {
                        cx.notify();
                    }
                })
            });
            return None;
        }
        if answer.wait_for_deselection.take().is_some() && answer.document.is_some() {
            self.body = None;
        }
        if answer.document.is_none() {
            // Base parses constructor input immediately. Configure the empty
            // view at layout before supplying any untrusted text.
            let state = cx.new(|cx| TextViewState::markdown("", cx));
            let source = self.text.clone();
            let end = answer.sources.start;
            let document = state.clone();
            cx.defer(move |cx| {
                document.update(cx, |state, cx| state.set_text(&source[..end], cx));
            });
            answer.observer = Some(cx.observe(&state, Self::document_changed));
            answer.document = Some(state);
        }
        if std::mem::take(&mut answer.reconcile_references) {
            answer.parser_revision += 1;
            // Kit can apply the revision synchronously during layout without
            // notifying observers. Remap after layout, or on async settlement.
            let doc = answer.document.clone()?;
            let row = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = row.update(cx, |row, cx| row.document_changed(doc, cx));
            });
        }
        let mut table = StyleRefinement::default();
        table.overflow.x = Some(Overflow::Scroll);
        let colors = crate::UiTheme::get(cx).colors;
        let style = TextViewStyle::from_theme(&gpui::base::Theme::global(cx))
            .with_link(colors.accent.into())
            .with_link_hover(colors.focus.into())
            .with_table(table);
        let row = cx.weak_entity();
        let links = answer.links.clone();
        let tooltips = links.clone();
        let actions = links.clone();
        let view = TextView::new(answer.document.as_ref()?)
            .style(style)
            .selectable(true)
            .selection_format(SelectionFormat::Plain)
            .on_selection_change(move |selection, window, cx| {
                if selection.is_some() {
                    let _ = row.update(cx, |row, cx| {
                        if row.live_answer {
                            row.anchor_selection(cx);
                            // Clearing just the view leaves Base's window drag
                            // endpoints active, painting over later tokens.
                            if row.answer.as_ref().is_some_and(|a| a.selection.is_some()) {
                                gpui::base::TextSelection::clear(window, cx);
                            }
                        }
                    });
                }
            })
            .scrollable(false)
            .markdown_extensions(
                MarkdownExtensions::default().parser_revision(answer.parser_revision),
            )
            .markdown_raw_html(false)
            .plugin(answer.images.clone())
            .link(move |link, _| links.contains_key(link.url.as_str()).then(|| link.clone()))
            .link_tooltip(move |url, window, cx| {
                Tooltip::new(tooltips[url.as_str()].label.clone()).build(window, cx)
            })
            .on_link_click(move |url, event, _, cx| {
                if event.standard_click()
                    && let Some(link) = actions.get(url.as_str())
                {
                    (link.open)(cx);
                }
            })
            .image_source(placeholder);
        // Base's default Copy trims the window selection, losing code indentation.
        let mut content = div()
            .w_full()
            .min_w_0()
            .capture_any_mouse_down(cx.listener(|row, event: &gpui::MouseDownEvent, _, cx| {
                if event.button == gpui::MouseButton::Left {
                    row.clear_anchor(cx);
                }
            }))
            .capture_action(cx.listener(|row, _: &gpui::base::input::SelectAll, _, cx| {
                row.clear_anchor(cx);
            }))
            .capture_action(cx.listener(|row, _: &gpui::base::input::Copy, _, cx| {
                if let Some(text) = row.answer.as_ref().and_then(|a| a.selected_text(cx)) {
                    cx.stop_propagation();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }))
            .child(view);
        if answer.sources.end < self.text.len() {
            content = content.child(self.text[answer.sources.end..].to_owned());
        }
        Some(content.into_any_element())
    }
}

// Authoritative for both intrinsic measurement and paint, including data URIs.
pub(crate) fn placeholder(_uri: &gpui::SharedUri) -> ImageSource {
    #[cfg(test)]
    tests::IMAGES.with_borrow_mut(|log| log.push(_uri.to_string()));
    static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M1 1h14v14H1zM1 15L15 1" fill="none" stroke="#9399b2"/></svg>"##;
        Arc::new(Image::from_bytes(ImageFormat::Svg, svg.to_vec()))
    });
    ImageSource::Image(ICON.clone())
}

#[cfg(test)]
mod tests;
