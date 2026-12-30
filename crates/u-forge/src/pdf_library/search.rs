use super::*;
#[cfg(test)]
mod tests;
use crate::editable::{TextChanged, TextFieldView, TextSubmit};
use gpui::{Entity, Image, ImageFormat, SharedString, Subscription, img};
use std::sync::Arc;
use u_forge_core::search::{SearchCaller, SearchStageOutcome, SearchStageStatus, WindowEnd};
use u_forge_documents::{Header, Location, Passage, PassageEvidence, PassageRequest, Retrieval};

pub(super) struct Search {
    scope: Option<Edition>,
    mode: PassageMode,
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
    id: uuid::Uuid,
    cancel: CancellationToken,
    task: Option<Task<()>>,
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.cancel.cancel();
        // Continue observing the worker through settlement. Its token also
        // prevents stale presentation in a new query, mode or scope.
        if let Some(task) = self.task.take() {
            task.detach();
        }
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

impl LibraryView {
    pub(super) fn open_search(
        &mut self,
        scope: Option<Edition>,
        mode: PassageMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = Search::new(scope, mode, cx);
        search.query.focus_handle(cx).focus(window, cx);
        self.scroll = gpui::ScrollHandle::default();
        self.search = Some(search);
        cx.notify();
    }
}

impl Search {
    pub(super) fn new(
        scope: Option<Edition>,
        mode: PassageMode,
        cx: &mut Context<LibraryView>,
    ) -> Self {
        let query = cx.new(|cx| TextFieldView::new(false, "Search documents", cx));
        let submit = cx.subscribe(&query, |this, _, _: &TextSubmit, cx| this.submit(cx));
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
        Self {
            scope,
            mode,
            query,
            submitted: SharedString::default(),
            _submit: submit,
            _edit: edit,
            job: None,
            status: String::new(),
            results: None,
            preview: None,
        }
    }
}

impl LibraryView {
    pub(super) fn invalidate_scope(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.search
            && (search.job.is_some() || search.results.is_some())
        {
            search.job = None;
            search.results = None;
            search.status = "Document groups updated. Search again.".into();
            cx.notify();
        }
    }

    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        // Keep an explicitly opened page bound to its original hit. Never
        // relabel it as the new edition or return to retired results.
        if search.preview.is_none() && (search.results.is_some() || search.job.is_some()) {
            self.run_search(cx);
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.search {
            // IME preedit changes the live value without emitting TextChanged.
            // Only Enter and Search may replace the query used by refresh/Back.
            search.submitted = search.query.read(cx).value(cx);
            self.scroll = gpui::ScrollHandle::default();
            self.run_search(cx);
        }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        let query = search.submitted.clone();
        let mode = search.mode;
        let standard = self.standard.clone();
        let hq = self.hq.clone();
        let config = self.search_config;
        let world = self.world;
        let scope = search.scope.as_ref().map(|e| e.source.document_id);
        search.results = None;
        search.preview = None;
        search.status = "Searching indexed passages…".into();
        let data_dir = self.data_dir.clone();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let current = cancel.clone();
        let worker = self.runtime.spawn(async move {
            let library =
                tokio::task::spawn_blocking(move || Library::open_in(&data_dir)).await??;
            let request = PassageRequest {
                search: match mode {
                    PassageMode::Words => config.words(None),
                    PassageMode::Semantic => config.meaning(None),
                    PassageMode::Hybrid => config.best_match(None, None, None),
                },
                standard: standard.as_ref(),
                hq: hq.as_ref(),
                caller: SearchCaller::User,
            };
            Retrieval::for_world(library, world)
                .search_with(&query, scope, request, &stop)
                .await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| Ok(r?));
            if current.is_cancelled() {
                return;
            }
            this.update(cx, |this, cx| {
                let Some(search) = &mut this.search else {
                    return;
                };
                search.job = None;
                match result {
                    Ok(evidence_set) => {
                        search.status = summary(&evidence_set);
                        if let Some(scope) = &search.scope
                            && let Some(current) = evidence_set.editions.iter().find(|e| e.current)
                            && scope.source != current.source
                        {
                            search.status =
                                format!("Edition changed from {}. {}", label(scope), search.status);
                            search.scope = Some(current.clone());
                        }
                        search.results = Some(cx.new(|_| evidence_set));
                    }
                    Err(error) => search.status = format!("{} search failed: {error}", name(mode)),
                }
                cx.notify();
            })
            .ok();
        });
        search.job = Some(SearchJob {
            id: uuid::Uuid::new_v4(),
            cancel,
            task: Some(task),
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
        self.scroll = gpui::ScrollHandle::default();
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
        self.scroll = gpui::ScrollHandle::default();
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
            self.run_search(cx);
        } else {
            self.search = None;
            self.focus.focus(window, cx);
            cx.notify();
        }
    }
}

fn name(mode: PassageMode) -> &'static str {
    match mode {
        PassageMode::Words => "Words",
        PassageMode::Semantic => "Meaning",
        PassageMode::Hybrid => "Best Match",
    }
}

fn stage(outcome: &SearchStageOutcome) -> &'static str {
    match outcome.status {
        SearchStageStatus::Failed => "failed",
        SearchStageStatus::Unavailable => "unavailable",
        SearchStageStatus::IntentionallySkipped => "skipped",
        SearchStageStatus::Applied => "applied",
    }
}

fn reason(outcome: &SearchStageOutcome) -> String {
    let status = stage(outcome);
    match &outcome.diagnostic {
        Some(detail) => format!("{status}: {detail}"),
        None => status.into(),
    }
}

fn summary(result: &PassageEvidence) -> String {
    let count = result.hits.len();
    let mut lines = Vec::new();
    let more = result.selected.end == WindowEnd::Truncated
        || [
            result.fts,
            result.standard_semantic,
            result.high_quality_semantic,
        ]
        .into_iter()
        .flatten()
        .any(|w| w.end == WindowEnd::Truncated);
    if result.requested == PassageMode::Hybrid {
        lines.push(format!(
            "Best Match · {}{}",
            if count == 1 {
                "1 passage".into()
            } else {
                format!("{count} passages")
            },
            if more { " · more available" } else { "" }
        ));
        lines.push(format!(
            "Words {} · Standard {} · HQ {} · Reranking {}",
            stage(&result.outcomes.fts),
            stage(&result.outcomes.standard_semantic),
            stage(&result.outcomes.high_quality_semantic),
            stage(&result.outcomes.reranking)
        ));
        if result.words_fallback {
            lines.push("Words fallback".into());
        }
    } else {
        if result.requested == PassageMode::Semantic {
            lines.push(format!(
                "Meaning {} · HQ {}",
                reason(&result.outcomes.standard_semantic),
                reason(&result.outcomes.high_quality_semantic)
            ));
        }
        if result.standard_semantic.is_some() || result.high_quality_semantic.is_some() {
            lines.push(format!(
                "Nearest passages: {count}{}. Use Words for exact matches.",
                if more { " · more available" } else { "" }
            ));
        } else {
            let words = match result.fts {
                None => format!("Words {}", reason(&result.outcomes.fts)),
                Some(_) if more => format!("First {count} matches · narrow your search for more"),
                Some(_) if count == 0 => "No matching indexed passages".into(),
                Some(_) => format!("Matching passages: {count}"),
            };
            lines.push(
                if result.requested == PassageMode::Semantic && result.fts.is_some() {
                    format!("Words fallback · {words}")
                } else {
                    words
                },
            );
        }
    }
    for edition in &result.editions {
        let mut notes = Vec::new();
        if !edition.current {
            notes.push("pending replacement, not searched".into());
        } else {
            if let Some(index) = result
                .semantic_coverage
                .iter()
                .find(|c| c.source == edition.source)
            {
                let total = edition.coverage.as_ref().map_or(0, |c| c.passage_count);
                notes.push(format!(
                    "{}/{total} passages indexed for Meaning · HQ {}/{total}",
                    index.indexed, index.high_quality
                ));
            }
            if !complete(edition) {
                notes.push(coverage(edition));
            }
        }
        if !notes.is_empty() {
            lines.push(format!("{}: {}", label(edition), notes.join(" · ")));
        }
    }
    lines.join("\n")
}

pub(super) fn evidence(p: &Passage) -> String {
    let mut lines = if p.location.is_none() {
        p.headings.clone()
    } else {
        vec![]
    };
    if let Some(row) = &p.table {
        if p.location.is_none() {
            lines.push(format!(
                "{} · grid row {} (zero-based)",
                p.item_ref, row.row
            ));
        }
        lines.push(match &row.header {
            Header::RepeatedFirstRow(labels) => {
                format!("Repeated first row: {}", labels.join(" | "))
            }
            Header::Columns(labels) => format!("Columns: {}", labels.join(" | ")),
            Header::Ambiguous if p.location.is_some() => "No column labels".into(),
            Header::Ambiguous => "Ambiguous header · no repeated first row".into(),
        });
        lines.push(row.cells.join(" | "));
    } else {
        lines.push(p.text.clone());
    }
    lines.join("\n")
}

fn snippet(p: &Passage, query: &str) -> String {
    let mut lines = if p.location.is_none() {
        p.headings.clone()
    } else {
        vec![]
    };
    let body = if let Some(row) = &p.table {
        if let Header::RepeatedFirstRow(labels) | Header::Columns(labels) = &row.header {
            lines.push(labels.join(" | "));
        }
        row.cells.join(" | ")
    } else {
        p.text.clone()
    };
    // Keep nearby sentences together even across extracted line breaks.
    // Only the display is shortened; navigation uses the untouched passage.
    lines.push(passage_excerpt(&body.replace('\n', " "), query));
    lines.join("\n")
}

fn passage_excerpt(body: &str, query: &str) -> String {
    const LIMIT: usize = 240;
    if body.chars().count() <= LIMIT {
        return body.to_owned();
    }

    // Use Words' query terms, not substrings like “aid” in “paid”. Keep
    // offsets in the original text: lowercasing can change byte lengths.
    let terms = u_forge_core::search::fts5_sanitize(query)
        .unwrap_or_default()
        .to_lowercase();
    let terms: std::collections::HashSet<_> = terms.split_whitespace().collect();
    let hit = body
        .split(|c: char| !c.is_alphanumeric())
        .find(|word| terms.contains(word.to_lowercase().as_str()))
        .and_then(|word| body.substr_range(word))
        .map_or(0, |range| range.start);

    // Keep one continuous passage around the rule. Meaning-only and
    // heading-only matches start at the beginning of the body.
    let mut excerpt = String::new();
    let mut window = body;
    if let Some((start, _)) = body[..hit].char_indices().rev().nth(96) {
        let skip = body[start..hit].find(char::is_whitespace).unwrap_or(0);
        window = body[start + skip..].trim_start();
        excerpt.push('…');
    }
    let mut chars = window.chars();
    excerpt.extend(chars.by_ref().take(LIMIT - excerpt.chars().count() - 1));
    if chars.next().is_some() {
        excerpt.push('…');
    }
    excerpt
}

pub(super) fn pages(p: &Passage) -> Vec<usize> {
    let mut pages = p.regions.iter().map(|r| r.page_no).collect::<Vec<_>>();
    pages.sort_unstable();
    pages.dedup();
    pages
}

fn column(mut n: usize) -> String {
    let mut letters = Vec::new();
    while n > 0 {
        n -= 1;
        letters.push((b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    letters.into_iter().rev().collect()
}

pub(super) fn located(mut title: String, p: &Passage) -> String {
    match &p.location {
        None => {
            for page in pages(p) {
                title.push_str(&format!(" · p. {page}"));
            }
        }
        Some(Location::Sheet {
            name,
            row,
            first_column,
        }) => {
            let last = first_column
                + p.table
                    .as_ref()
                    .map_or(0, |t| t.cells.len().saturating_sub(1));
            title.push_str(&format!(
                " · {name} · {}{row}:{}{row}",
                column(*first_column),
                column(last)
            ));
        }
        Some(Location::Record(n)) => title.push_str(&format!(" · Record {n}")),
        Some(Location::MarkdownBytes(range)) => {
            if !p.headings.is_empty() {
                title.push_str(&format!(" · {}", p.headings.join(" › ")));
            }
            if let Some(table) = &p.table {
                title.push_str(&format!(" · Row {}", table.row + 1));
            } else if p.headings.is_empty() {
                title.push_str(&format!(" · Markdown bytes {}–{}", range.start, range.end));
            }
        }
    }
    title
}

fn title(evidence_set: &PassageEvidence, p: &Passage) -> String {
    evidence_set
        .editions
        .iter()
        .find(|e| e.source == p.source)
        .map(label)
        .unwrap_or_else(|| format!("{} · {}", p.source.document_id, p.source.revision))
}

impl Search {
    pub(super) fn retire_semantic(&mut self) {
        if self.mode != PassageMode::Words && self.job.take().is_some() {
            self.status = "Search models changed. Search again or use Words.".into();
        }
    }

    pub(super) fn back_label(&self) -> &'static str {
        if self.preview.is_some() {
            "Back to results"
        } else {
            "Back to books"
        }
    }

    pub(super) fn body(&self, cx: &mut Context<LibraryView>) -> gpui::AnyElement {
        if let (Some(preview), Some(evidence_set)) = (&self.preview, &self.results) {
            let evidence_set = evidence_set.read(cx);
            let p = &evidence_set.hits[preview.hit].passage;
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_none()
                .child(format!(
                    "{} · p. {}",
                    title(evidence_set, p),
                    preview.page_no
                ))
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
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_none()
            .child(format!("{} · {scope}", name(self.mode)))
            .child(self.controls(cx))
            .child(self.results_view(false, cx))
            .into_any_element()
    }

    pub(super) fn panel(
        &self,
        scroll: &gpui::ScrollHandle,
        cx: &mut Context<LibraryView>,
    ) -> impl IntoElement + use<> {
        div()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .child(format!("{} · Subscribed groups", name(self.mode))),
            )
            .child(self.controls(cx))
            .child(
                div()
                    .id("document-results")
                    .min_h_0()
                    .flex_1()
                    .relative()
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .child(self.results_view(true, cx))
                    .vertical_scrollbar(scroll),
            )
    }

    fn controls(&self, cx: &mut Context<LibraryView>) -> impl IntoElement + use<> {
        let mode = self.mode;
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex_basis(gpui::rems(8.))
                    .child(self.query.clone()),
            )
            .child(
                Button::new("library-search")
                    .label("Search")
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            )
            .children(
                [
                    PassageMode::Words,
                    PassageMode::Semantic,
                    PassageMode::Hybrid,
                ]
                .into_iter()
                .filter(move |other| *other != mode)
                .map(|other| {
                    Button::new(("library-switch", other as usize))
                        .label(format!("Search {}", name(other)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(search) = &mut this.search {
                                search.mode = other;
                                this.submit(cx);
                            }
                        }))
                })
                .collect::<Vec<_>>(),
            )
            .when_some(self.job.as_ref(), |d, job| {
                // A release can target the last painted Stop after completion
                // or resubmission, even when the query and mode are identical.
                let displayed = job.id;
                d.child(
                    Button::new(format!("library-stop-{displayed}"))
                        .label("Stop")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(search) = &mut this.search
                                && search.job.as_ref().is_some_and(|job| job.id == displayed)
                            {
                                search.job = None;
                                search.status = format!("{} search cancelled.", name(search.mode));
                                cx.notify();
                            }
                        })),
                )
            })
    }

    fn results_view(&self, in_panel: bool, cx: &mut Context<LibraryView>) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_none()
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_sm().child(self.status.clone()))
            })
            .when_some(self.results.as_ref(), |d, results| {
                let snapshot = results.entity_id();
                let evidence_set = results.read(cx);
                d.children(evidence_set.hits.iter().enumerate().map(|(i, hit)| {
                    let p = &hit.passage;
                    let location = located(title(evidence_set, p), p);
                    let open = move |this: &mut LibraryView,
                                     w: &mut Window,
                                     cx: &mut Context<LibraryView>| {
                        let Some(results) = this
                            .search
                            .as_ref()
                            .and_then(|s| s.results.as_ref())
                            .filter(|r| r.entity_id() == snapshot)
                        else {
                            return;
                        };
                        let evidence = results.read(cx);
                        let hit = &evidence.hits[i].passage;
                        if let Some(edition) =
                            evidence.editions.iter().find(|e| e.source == hit.source)
                        {
                            this.read(edition.clone(), Some(hit.clone()), w, cx);
                        }
                    };
                    if in_panel {
                        let text = snippet(p, &self.submitted);
                        return Button::new(format!("document-hit-{snapshot}-{i}"))
                            .ghost()
                            .w_full()
                            .h_auto()
                            .px_1()
                            .py_2()
                            .accessibility_label(format!("{location}: {text}"))
                            .child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .text_sm()
                                    .child(
                                        div()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(location),
                                    )
                                    .child(text),
                            )
                            .on_click(cx.listener(move |this, _, w, cx| open(this, w, cx)))
                            .into_any_element();
                    }
                    let buttons = div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(format!("read-passage-{snapshot}-{i}"))
                                .label("Read passage")
                                .on_click(cx.listener(move |this, _, w, cx| open(this, w, cx))),
                        )
                        .children(pages(p).into_iter().map(|page| {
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
                        .child(location)
                        .child(
                            div()
                                .id(("library-snippet", i))
                                .cursor_pointer()
                                .text_sm()
                                .child(evidence(p))
                                .on_click(cx.listener(move |this, _, w, cx| open(this, w, cx))),
                        )
                        .child(buttons)
                        .into_any_element()
                }))
            })
            .into_any_element()
    }
}
