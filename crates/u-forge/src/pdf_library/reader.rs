//! One workspace tab per published conversion. Use Kit's source map and
//! virtualized Markdown view; a quote need not be unique (or literal Markdown).
use super::*;
#[cfg(test)]
mod tests;
use gpui::{
    Entity, Image, ImageFormat, Overflow, StyleRefinement, Subscription,
    base::text::{RangeHighlight, SelectionFormat, TextView, TextViewState, TextViewStyle},
    img,
};
use std::{ops::Range, sync::Arc};
use u_forge_documents::{Passage, Reading};

struct Preview {
    page_no: usize,
    task: Option<Task<()>>,
    image: Option<Arc<Image>>,
    aspect: f32,
    status: String,
}

pub(crate) struct Reader {
    runtime: Handle,
    preview: Option<Preview>,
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
    pub(crate) fn new(
        data_dir: PathBuf,
        edition: Edition,
        runtime: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            edition,
            runtime,
            preview: None,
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

    pub(crate) fn open(&mut self, citation: Option<Passage>, cx: &mut Context<Self>) {
        self.preview = None;
        let data_dir = self.data_dir.clone();
        let edition = self.edition.clone();
        self.citation = citation.clone();
        let worker = self.runtime.spawn_blocking(move || {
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

    pub(crate) fn revalidate(&mut self, cx: &mut Context<Self>) {
        // Only partial publications can be replaced in place. A different
        // library handle may have committed while this tab was in the background.
        if self.document.is_none() || complete(&self.edition) {
            return;
        }
        let data_dir = self.data_dir.clone();
        let edition = self.edition.clone();
        let worker = self
            .runtime
            .spawn_blocking(move || Library::open_in(&data_dir)?.has_conversion(&edition));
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

    pub(crate) fn back_to_passage(&mut self, cx: &mut Context<Self>) {
        if self.preview.take().is_some() {
            cx.notify();
        }
    }

    fn show_page(&mut self, citation: &Passage, page_no: usize, cx: &mut Context<Self>) {
        // A release from the previous frame must not retarget a newer hit.
        if self.citation.as_ref() != Some(citation) {
            return;
        }
        let citation = citation.clone();
        let data_dir = self.data_dir.clone();
        let worker = self
            .runtime
            .spawn_blocking(move || Library::open_in(&data_dir)?.source_page(&citation, page_no));
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| Ok(r?));
            this.update(cx, |this, cx| {
                let Some(preview) = this.preview.as_mut() else {
                    return;
                };
                preview.task = None;
                preview.status = match result {
                    Ok(Some(page)) => {
                        preview.aspect = page.width as f32 / page.height as f32;
                        preview.image =
                            Some(Arc::new(Image::from_bytes(ImageFormat::Png, page.png)));
                        if page.omissions.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "Preview incomplete: {} omitted images",
                                page.omissions.len()
                            )
                        }
                    }
                    Ok(None) => "This exact citation is no longer available.".into(),
                    Err(error) => format!("Could not show source page: {error}"),
                };
                cx.notify();
            })
            .ok();
        });
        self.preview = Some(Preview {
            page_no,
            task: Some(task),
            image: None,
            aspect: 1.,
            status: "Rendering source page…".into(),
        });
        cx.notify();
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
            title = search::located(title, p);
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
            .when_some(self.citation.as_ref(), |d, p| {
                if let Some(preview) = &self.preview {
                    return d
                        .child(
                            Button::new("back-to-passage")
                                .label("Back to passage")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.back_to_passage(cx);
                                })),
                        )
                        .child(
                            div().flex_1().min_h_0().overflow_y_scrollbar().child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(format!("Source page {}", preview.page_no))
                                    .child(div().text_sm().child(search::evidence(p)))
                                    .child(div().text_sm().child(format!(
                                        "Document {} · {}",
                                        p.source.document_id, p.item_ref
                                    )))
                                    .child(
                                        div()
                                            .text_sm()
                                            .child(format!("Revision {}", p.source.revision)),
                                    )
                                    .when(!preview.status.is_empty(), |d| {
                                        d.child(preview.status.clone())
                                    })
                                    .when_some(preview.image.as_ref(), |d, image| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .w_full()
                                                .aspect_ratio(preview.aspect)
                                                .child(img(image.clone()).size_full()),
                                        )
                                    }),
                            ),
                        );
                }
                let pages = search::pages(p);
                d.when(!pages.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(pages.into_iter().map(|page| {
                                let citation = p.clone();
                                Button::new(("show-page", page))
                                    .label(format!("Show p. {page}"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.show_page(&citation, page, cx)
                                    }))
                            })),
                    )
                })
            })
            .when(self.preview.is_none(), |d| {
                d.when(!self.status.is_empty(), |d| {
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
            })
    }
}
