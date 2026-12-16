//! Presentation only. Never use the document as the source of a turn.
use super::*;
use gpui::base::text::{
    MarkdownNode, MarkdownParseContext, MarkdownPlugin, SelectionFormat, TextView, TextViewState,
    TextViewStyle, markdown_ast::Node,
};
use gpui::{AnyElement, Image, ImageFormat, ImageSource, Overflow, StyleRefinement, Subscription};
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

pub(super) struct Answer {
    /// App diagnostics share the stored string but must not enter the parser.
    end: usize,
    document: Option<Entity<TextViewState>>,
    images: ImagePresence,
    observer: Option<Subscription>,
}

impl Answer {
    pub(super) fn selected_text(&self, cx: &App) -> Option<String> {
        let doc = self.document.as_ref()?.read(cx);
        let mut text = doc.selected_text();
        // Base serializes a block separator even for a drag inside one
        // line. Remove only a provably synthetic newline, never indentation.
        if let Some(line) = text.strip_suffix('\n')
            && let Some(range) = doc.selected_source_range()
            && doc.rendered_text().source().get(range) == Some(line)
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
    #[cfg(test)]
    pub(crate) fn answer_source(&self) -> Option<&str> {
        self.answer.as_ref().map(|a| &self.text[..a.end])
    }

    #[cfg(test)]
    pub(crate) fn document(&self) -> Option<Entity<TextViewState>> {
        self.answer.as_ref()?.document.clone()
    }

    pub(crate) fn finish_answer(&mut self, end: usize, cx: &mut Context<Self>) {
        debug_assert_eq!(self.role, ChatMessageRole::Assistant);
        if self.text[..end].trim().is_empty() {
            return;
        }
        let mut answer = Answer {
            end,
            document: None,
            images: ImagePresence::default(),
            observer: None,
        };
        // Keep literal byte offsets valid through mouse-up and until deselection.
        if let Some(body) = &self.body
            && body.read(cx).selection_active()
        {
            answer.observer = Some(cx.observe(body, |_, body, cx| {
                if !body.read(cx).selection_active() {
                    cx.notify();
                }
            }));
        }
        self.answer = Some(answer);
        cx.notify();
    }

    pub(super) fn render_answer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let answer = self.answer.as_mut()?;
        if self
            .body
            .as_ref()
            .is_some_and(|b| b.read(cx).selection_active())
        {
            return None;
        }
        if answer.document.is_none() {
            // Base parses constructor input immediately. Configure the empty
            // view at layout before supplying any untrusted text.
            let state = cx.new(|cx| TextViewState::markdown("", cx));
            let source = self.text.clone();
            let end = answer.end;
            let document = state.clone();
            cx.defer(move |cx| {
                document.update(cx, |state, cx| state.set_text(&source[..end], cx));
            });
            let images = answer.images.clone();
            answer.observer = Some(cx.observe(&state, move |row, doc, cx| {
                let state = doc.read(cx);
                if state.is_parsing() {
                    return;
                }
                // Failed parses leave the initial empty document in place.
                let rendered = state.rendered_text();
                if rendered.is_empty()
                    && (rendered.source().is_empty() || !images.0.load(Ordering::Relaxed))
                {
                    row.answer = None;
                    cx.notify();
                } else {
                    row.body = None;
                    if let Some(answer) = &mut row.answer {
                        answer.observer = None;
                    }
                }
            }));
            answer.document = Some(state);
        }
        let mut table = StyleRefinement::default();
        table.overflow.x = Some(Overflow::Scroll);
        let style = TextViewStyle::from_theme(&gpui::base::Theme::global(cx)).with_table(table);
        let view = TextView::new(answer.document.as_ref()?)
            .style(style)
            .selectable(true)
            .selection_format(SelectionFormat::Plain)
            .scrollable(false)
            .markdown_raw_html(false)
            .plugin(answer.images.clone())
            .link(|_, _| None)
            .on_link_click(|_, _, _, _| {})
            .image_source(placeholder);
        // Base's default Copy trims the window selection, losing code indentation.
        let mut content = div()
            .w_full()
            .min_w_0()
            .capture_action(cx.listener(|row, _: &gpui::base::input::Copy, _, cx| {
                if let Some(text) = row.answer.as_ref().and_then(|a| a.selected_text(cx)) {
                    cx.stop_propagation();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }))
            .child(view);
        if answer.end < self.text.len() {
            content = content.child(self.text[answer.end..].to_owned());
        }
        Some(content.into_any_element())
    }
}

// Authoritative for both intrinsic measurement and paint, including data URIs.
fn placeholder(_uri: &gpui::SharedUri) -> ImageSource {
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
