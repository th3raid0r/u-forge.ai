//! One workspace tab per published conversion. Use Kit's source map and
//! virtualized Markdown view; a quote need not be unique (or literal Markdown).
use super::*;
#[cfg(test)]
mod tests;
use gpui::{
    Entity, Overflow, StyleRefinement, Subscription,
    base::text::{RangeHighlight, SelectionFormat, TextView, TextViewState, TextViewStyle},
};
use std::ops::Range;
use u_forge_documents::{Passage, Reading};

pub(crate) struct Reader {
    pub(crate) edition: Edition,
    data_dir: PathBuf,
    focus: FocusHandle,
    document: Option<Entity<TextViewState>>,
    loading: Option<Task<()>>,
    parsing: Option<Subscription>,
    pending: Option<Range<usize>>,
    citation: Option<Passage>,
    status: String,
}

impl Reader {
    pub(crate) fn new(data_dir: PathBuf, edition: Edition, cx: &mut Context<Self>) -> Self {
        Self {
            edition,
            data_dir,
            focus: cx.focus_handle(),
            document: None,
            loading: None,
            parsing: None,
            pending: None,
            citation: None,
            status: String::new(),
        }
    }

    pub(crate) fn open(
        &mut self,
        citation: Option<Passage>,
        runtime: &Handle,
        cx: &mut Context<Self>,
    ) {
        let data_dir = self.data_dir.clone();
        let edition = self.edition.clone();
        self.citation = citation.clone();
        let worker = runtime.spawn_blocking(move || {
            Library::open_in(&data_dir)?.read_markdown(&edition, citation.as_ref())
        });
        // Dropping the previous presentation task prevents a late response
        // from scrolling a tab already targeted by a second click.
        self.parsing = None;
        self.pending = None;
        self.document = None;
        self.status = "Opening Markdown…".into();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(u_forge_documents::LibraryError::from)
                .and_then(|r| r);
            this.update(cx, |this, cx| {
                this.loading = None;
                match result {
                    Ok(Some(reading)) => this.show(reading, cx),
                    Ok(None) => this.unavailable(),
                    Err(error) => {
                        this.status = format!("Could not open the indexed Markdown: {error}")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn unavailable(&mut self) {
        // Cancel late presentation too. Keep the original citation and pages.
        self.loading = None;
        self.parsing = None;
        self.pending = None;
        self.document = None;
        self.status = "The indexed Markdown conversion is unavailable for this edition.".into();
    }

    pub(crate) fn revalidate(&mut self, runtime: &Handle, cx: &mut Context<Self>) {
        // Only partial publications can be replaced in place. A different
        // library handle may have committed while this tab was in the background.
        if self.document.is_none() || complete(&self.edition) {
            return;
        }
        let data_dir = self.data_dir.clone();
        let edition = self.edition.clone();
        let worker =
            runtime.spawn_blocking(move || Library::open_in(&data_dir)?.has_conversion(&edition));
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(u_forge_documents::LibraryError::from)
                .and_then(|r| r);
            this.update(cx, |this, cx| {
                this.loading = None;
                match result {
                    Ok(true) => return,
                    Ok(false) => this.unavailable(),
                    Err(error) => {
                        this.status = format!("Could not verify the indexed Markdown: {error}")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn show(&mut self, reading: Reading, cx: &mut Context<Self>) {
        self.status.clear();
        self.pending = reading.location;
        if self.pending.is_none() && self.citation.is_some() {
            self.status = "This passage has no location in the conversion.".into();
        }
        let document = cx.new(|cx| TextViewState::markdown("", cx));
        self.parsing = Some(cx.observe(&document, |this, state, cx| {
            if !state.read(cx).is_parsing() {
                this.parsing = None;
                cx.notify();
            }
        }));
        self.document = Some(document.clone());
        // As in chat, let the empty view install its Markdown configuration
        // at layout before parsing the export.
        cx.defer(move |cx| document.update(cx, |state, cx| state.set_text(&reading.text, cx)));
    }

    fn reveal(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = &self.document else { return };
        if doc.read(cx).is_parsing() || doc.read(cx).rendered_text().source().is_empty() {
            return;
        }
        let Some(source) = self.pending.take() else {
            return;
        };
        let color = gpui::base::Theme::global(cx).tokens.colors.selection;
        let marked = doc.update(cx, |state, cx| {
            let range = state.rendered_text().range_for_source(source)?;
            state
                .set_range_highlights([RangeHighlight::new(range.clone(), color)], cx)
                .ok()?;
            // Kit reveals just the line at the start of the range. Anchor a
            // split continuation at its end so the first marked line isn't
            // the only one visible at the bottom of the viewport.
            let reveal = if self
                .citation
                .as_ref()
                .is_some_and(|p| p.item_ref.contains('@'))
            {
                range.end..range.end
            } else {
                range
            };
            state.reveal_range(reveal, cx).ok()
        });
        if marked.is_none() {
            self.status = "Could not locate this passage in the rendered text.".into();
        }
    }
}

impl Focusable for Reader {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Reader {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Issue the reveal only while mounted, even if the load finished while
        // the GM was looking at another tab.
        self.reveal(cx);
        let mut table = StyleRefinement::default();
        table.overflow.x = Some(Overflow::Scroll);
        let style = TextViewStyle::from_theme(&gpui::base::Theme::global(cx)).with_table(table);
        let mut title = label(&self.edition);
        if let Some(p) = &self.citation {
            for page in search::pages(p) {
                title.push_str(&format!(" · p. {page}"));
            }
        }
        div()
            .id("document-reader")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .p_3()
            .gap_2()
            .child(div().flex_none().child(title))
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_sm().child(self.status.clone()))
            })
            .when(self.document.is_none(), |d| {
                d.when_some(self.citation.as_ref(), |d, passage| {
                    d.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(search::evidence(passage))
                            .overflow_y_scrollbar(),
                    )
                })
            })
            .when_some(self.document.as_ref(), |d, document| {
                d.child(
                    div().flex_1().min_h_0().overflow_hidden().child(
                        TextView::new(document)
                            .style(style)
                            .scrollable(true)
                            .selectable(true)
                            .selection_format(SelectionFormat::Plain)
                            .markdown_raw_html(false)
                            .link(|_, _| None)
                            .image_source(crate::chat_message::placeholder),
                    ),
                )
            })
    }
}
