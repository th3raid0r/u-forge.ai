use super::*;
#[cfg(test)]
mod tests;
use crate::editable::{TextChanged, TextSubmit};
use gpui::{Image, ImageFormat, SharedString, Subscription, img};
use std::sync::Arc;
use u_forge_core::queue::CancellationToken;
use u_forge_core::search::WindowEnd;
use u_forge_documents::{Header, Passage, PassageEvidence, PassageSearch, Retrieval};

pub(super) struct Search {
    scope: Option<Edition>,
    query: Entity<TextFieldView>,
    submitted: SharedString,
    _submit: Subscription,
    _edit: Subscription,
    job: Option<SearchJob>,
    status: String,
    // Each publication gets a fresh identity, even for a retry at the same locator.
    results: Option<Entity<PassageEvidence>>,
    preview: Option<Preview>,
}

struct SearchJob {
    cancel: CancellationToken,
    _task: Task<()>,
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Preview {
    hit: usize,
    page_no: usize,
    task: Option<Task<()>>,
    image: Option<Arc<Image>>,
    aspect: f32,
    status: String,
}

impl LibraryDialog {
    pub(super) fn open_words(
        &mut self,
        scope: Option<Edition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse.invalidate();
        let query = cx.new(|cx| TextFieldView::new(false, "Find words in PDF passages", cx));
        let submit = cx.subscribe(&query, |this, _, _: &TextSubmit, cx| this.submit_words(cx));
        let edit = cx.subscribe(&query, |this, _, _: &TextChanged, cx| {
            // An edit is not a submission. Drop the task (and cancel its
            // worker) before any import refresh can pick up the draft.
            if let Some(search) = &mut this.search {
                search.job = None;
                search.results = None;
                search.status.clear();
                cx.notify();
            }
        });
        query.focus_handle(cx).focus(window, cx);
        self.search = Some(Search {
            scope,
            query,
            submitted: SharedString::default(),
            _submit: submit,
            _edit: edit,
            job: None,
            status: String::new(),
            results: None,
            preview: None,
        });
        cx.notify();
    }

    pub(super) fn refresh_words(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        // Keep an explicitly opened page bound to its original hit. Never
        // relabel it as the new edition or return to retired results.
        if search.preview.is_none() && (search.results.is_some() || search.job.is_some()) {
            self.search_words(cx);
        }
    }

    fn submit_words(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.search {
            // IME preedit changes the live value without emitting TextChanged.
            // Only Enter and Search may replace the query used by refresh/Back.
            search.submitted = search.query.read(cx).value(cx);
            self.search_words(cx);
        }
    }

    fn search_words(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        let query = search.submitted.clone();
        let scope = search.scope.as_ref().map(|e| e.source.document_id);
        search.results = None;
        search.preview = None;
        search.status = "Searching indexed passages…".into();
        let data_dir = self.data_dir.clone();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let worker = self.runtime.spawn(async move {
            let library =
                tokio::task::spawn_blocking(move || Library::open_in(&data_dir)).await??;
            Retrieval::from(library)
                .search(&query, scope, 25, PassageSearch::Words, &stop)
                .await
        });
        // Replacing the retained foreground task also drops its cancellation
        // token guard, so a superseded query cannot publish into a new scope.
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| Ok(r?));
            this.update(cx, |this, cx| {
                let Some(search) = &mut this.search else {
                    return;
                };
                search.job = None;
                match result {
                    Ok(words) => {
                        search.status = summary(&words);
                        if let Some(scope) = &search.scope
                            && let Some(current) = words.editions.iter().find(|e| e.current)
                            && scope.source != current.source
                        {
                            search.status =
                                format!("Edition changed from {}. {}", label(scope), search.status);
                            search.scope = Some(current.clone());
                        }
                        search.results = Some(cx.new(|_| words));
                    }
                    Err(error) => search.status = format!("Words search failed: {error}"),
                }
                cx.notify();
            })
            .ok();
        });
        search.job = Some(SearchJob {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn show_page(
        &mut self,
        hit: usize,
        page_no: usize,
        displayed: gpui::EntityId,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = &mut self.search else {
            return;
        };
        // Mouse-up can reach the last painted frame after a new snapshot arrives.
        let Some(results) = &search.results else {
            return;
        };
        if results.entity_id() != displayed {
            return;
        }
        let Some(found) = results.read(cx).hits.get(hit) else {
            return;
        };
        let citation = found.passage.clone();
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
                let Some(preview) = this.search.as_mut().and_then(|s| s.preview.as_mut()) else {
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
        search.preview = Some(Preview {
            hit,
            page_no,
            task: Some(task),
            image: None,
            aspect: 1.,
            status: "Rendering source page…".into(),
        });
        cx.notify();
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.search
            && search.preview.take().is_some()
        {
            // Leaving the results ends composition. Restore the submitted
            // text before refocusing so IME teardown cannot clear the query.
            if search.query.read(cx).is_composing(cx) {
                search
                    .query
                    .update(cx, |field, cx| field.set_content(&search.submitted, cx));
            }
            search.query.focus_handle(cx).focus(window, cx);
            self.search_words(cx);
        } else {
            self.search = None;
            self.path.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }
}

fn summary(words: &PassageEvidence) -> String {
    let count = words.hits.len();
    let mut text = if let Some(window) = words.fts {
        if window.end == WindowEnd::Truncated {
            format!("First {count} matches · narrow your search for more")
        } else if count == 0 {
            "No matching indexed passages".to_owned()
        } else {
            format!("Matching passages: {count}")
        }
    } else {
        format!(
            "Words search failed: {}",
            words
                .outcomes
                .fts
                .diagnostic
                .as_deref()
                .unwrap_or("lookup failed")
        )
    };
    for edition in words.editions.iter().filter(|e| !e.current || !complete(e)) {
        let note = if edition.current {
            coverage(edition)
        } else {
            "pending replacement, not searched".into()
        };
        text.push_str(&format!("\n{}: {note}", label(edition)));
    }
    text
}

fn evidence(p: &Passage) -> String {
    let mut lines = p.headings.clone();
    if let Some(row) = &p.table {
        lines.push(format!(
            "{} · grid row {} (zero-based)",
            p.item_ref, row.row
        ));
        lines.push(match &row.header {
            Header::RepeatedFirstRow(labels) => {
                format!("Repeated first row: {}", labels.join(" | "))
            }
            Header::Ambiguous => "Ambiguous header · no repeated first row".into(),
        });
        lines.push(row.cells.join(" | "));
    } else {
        lines.push(p.text.clone());
    }
    lines.join("\n")
}

fn title(words: &PassageEvidence, p: &Passage) -> String {
    words
        .editions
        .iter()
        .find(|e| e.source == p.source)
        .map(label)
        .unwrap_or_else(|| format!("{} · {}", p.source.document_id, p.source.revision))
}

impl Search {
    pub(super) fn back_label(&self) -> &'static str {
        if self.preview.is_some() {
            "Back to results"
        } else {
            "Back to books"
        }
    }

    pub(super) fn body(&self, cx: &mut Context<LibraryDialog>) -> gpui::AnyElement {
        if let (Some(preview), Some(words)) = (&self.preview, &self.results) {
            let words = words.read(cx);
            let p = &words.hits[preview.hit].passage;
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_none()
                .child(format!("{} · p. {}", title(words, p), preview.page_no))
                .child(div().text_sm().child(evidence(p)))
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
                })
                .into_any_element();
        }
        let scope = self
            .scope
            .as_ref()
            .map(label)
            .unwrap_or_else(|| "All books".into());
        let query = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().min_w_0().flex_1().child(self.query.clone()))
            .child(
                Button::new("library-search")
                    .label("Search")
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.submit_words(cx))),
            )
            .when(self.job.is_some(), |d| {
                d.child(
                    Button::new("words-stop")
                        .label("Stop")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(search) = &mut this.search {
                                search.job = None;
                                search.status = "Words search cancelled.".into();
                                cx.notify();
                            }
                        })),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_none()
            .child(format!("Words · {scope}"))
            .child(query)
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_sm().child(self.status.clone()))
            })
            .when_some(self.results.as_ref(), |d, results| {
                let snapshot = results.entity_id();
                let words = results.read(cx);
                d.children(words.hits.iter().enumerate().map(|(i, hit)| {
                    let p = &hit.passage;
                    let mut pages = p.regions.iter().map(|r| r.page_no).collect::<Vec<_>>();
                    pages.sort_unstable();
                    pages.dedup();
                    let buttons = div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(pages.into_iter().map(|page| {
                            Button::new(format!("library-page-{snapshot}-{i}-{page}"))
                                .label(format!("Show p. {page}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_page(i, page, snapshot, cx)
                                }))
                        }));
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(title(words, p))
                        .child(div().text_sm().child(evidence(p)))
                        .child(buttons)
                }))
            })
            .into_any_element()
    }
}
