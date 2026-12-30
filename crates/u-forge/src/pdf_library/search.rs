//! The sidebar owns the query, result snapshot and scroll position.
use super::*;
#[cfg(test)]
mod tests;
use crate::{
    editable::{TextChanged, TextFieldView, TextSubmit},
    ui::popup::Popup,
};
use gpui::{Entity, SharedString, Subscription, component::menu::PopupMenuItem};
use u_forge_core::search::{
    HybridSearchConfig, SearchCaller, SearchStageOutcome, SearchStageStatus, WindowEnd,
};
use u_forge_documents::{Header, Location, Passage, PassageEvidence, PassageMode, PassageRequest};

pub(crate) struct Search {
    pub(crate) owner: Option<gpui::WeakEntity<crate::AppView>>,
    pub(crate) search_config: HybridSearchConfig,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    runtime: Handle,
    data_dir: PathBuf,
    world: uuid::Uuid,
    standard: Option<InferenceQueue>,
    hq: Option<InferenceQueue>,
    books: Vec<Edition>,
    loading: Option<SearchJob>,
    menu: Option<Popup>,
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

impl Search {
    pub(crate) fn new(
        data_dir: PathBuf,
        world: uuid::Uuid,
        runtime: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| TextFieldView::new(false, "Search documents", cx));
        let submit = cx.subscribe(&query, |this, _, _: &TextSubmit, cx| this.submit(cx));
        let edit = cx.subscribe(&query, |this, _, _: &TextChanged, cx| {
            // An edit is not a submission. Drop the task (and cancel its
            // worker) before any import refresh can pick up the draft.
            this.job = None;
            this.results = None;
            this.status.clear();
            cx.notify();
        });
        let mut panel = Self {
            owner: None,
            search_config: HybridSearchConfig::default(),
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::default(),
            runtime,
            data_dir,
            world,
            standard: None,
            hq: None,
            books: vec![],
            loading: None,
            menu: None,
            scope: None,
            mode: PassageMode::Words,
            query,
            submitted: SharedString::default(),
            _submit: submit,
            _edit: edit,
            job: None,
            status: String::new(),
            results: None,
        };
        panel.reload_books(cx);
        panel
    }

    pub(crate) fn cancel_work(&mut self) {
        self.loading = None;
        self.job = None;
    }

    pub(crate) fn set_queues(
        &mut self,
        standard: Option<InferenceQueue>,
        hq: Option<InferenceQueue>,
        cx: &mut Context<Self>,
    ) {
        if self.mode != PassageMode::Words && self.job.take().is_some() {
            self.status = "Search models changed. Search again or use Words.".into();
        }
        self.standard = standard;
        self.hq = hq;
        cx.notify();
    }

    pub(super) fn invalidate_scope(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() || self.results.is_some() {
            self.job = None;
            self.results = None;
            self.status = "Document groups updated. Search again.".into();
        }
        self.reload_books(cx);
    }

    pub(super) fn reload_books(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let data_dir = self.data_dir.clone();
        let world = self.world;
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let current = cancel.clone();
        let worker = self.runtime.spawn(async move {
            let library =
                tokio::task::spawn_blocking(move || Library::open_in(&data_dir)).await??;
            Retrieval::for_world(library, world).editions(&stop).await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(u_forge_documents::LibraryError::from)
                .and_then(|r| r);
            if current.is_cancelled() {
                return;
            }
            this.update(cx, |this, cx| {
                this.loading = None;
                match result {
                    Ok(books) => this.set_books(&books),
                    Err(error) => {
                        this.books.clear();
                        this.status = format!("Could not list subscribed books: {error}");
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.loading = Some(SearchJob {
            id: uuid::Uuid::new_v4(),
            cancel,
            task: Some(task),
        });
        cx.notify();
    }

    fn set_books(&mut self, books: &[Edition]) {
        self.books = books.iter().filter(|e| e.current).cloned().collect();
        let Some(scope) = &self.scope else { return };
        // Follow replacements by document ID, but never replay an opted-out
        // query against a wider collection.
        self.scope = self
            .books
            .iter()
            .find(|e| e.source.document_id == scope.source.document_id)
            .cloned();
        if self.scope.is_none() {
            self.job = None;
            self.results = None;
            self.status =
                "Book no longer subscribed. Search all subscribed books or choose another.".into();
        }
    }

    fn choose_book(
        &mut self,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.scope.as_ref().map(|e| e.source.document_id);
        let items = std::iter::once(None)
            .chain(self.books.iter().map(Some))
            .map(|book| {
                let id = book.map(|e| e.source.document_id);
                PopupMenuItem::new(
                    book.map(label)
                        .unwrap_or_else(|| "All subscribed books".into()),
                )
                .checked(id == selected)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.loading.is_some() {
                        return;
                    }
                    this.scope = match id {
                        Some(id) => {
                            let Some(book) = this.books.iter().find(|e| e.source.document_id == id)
                            else {
                                return;
                            };
                            Some(book.clone())
                        }
                        None => None,
                    };
                    if !this.query.read(cx).value(cx).trim().is_empty() {
                        this.submit(cx);
                    }
                    cx.notify();
                }))
            })
            .collect::<Vec<_>>();
        let focus = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        self.menu = Some(Popup::open(
            event.position(),
            focus,
            window,
            cx,
            |panel| &mut panel.menu,
            |menu| {
                items.into_iter().fold(
                    menu.accessibility_label("Subscribed books")
                        .scrollable(true),
                    |menu, item| menu.item(item),
                )
            },
        ));
    }

    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if self.results.is_some() || self.job.is_some() {
            self.run_search(cx);
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        self.submitted = self.query.read(cx).value(cx);
        self.scroll = gpui::ScrollHandle::default();
        self.run_search(cx);
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.submitted.clone();
        let mode = self.mode;
        let standard = self.standard.clone();
        let hq = self.hq.clone();
        let config = self.search_config;
        let world = self.world;
        let scope = self.scope.as_ref().map(|e| e.source.document_id);
        self.results = None;
        self.status = "Searching indexed passages…".into();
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
                this.job = None;
                match result {
                    Ok(evidence_set) => {
                        this.status = summary(&evidence_set);
                        // Collection evidence includes every subscribed edition, not
                        // just matching books. Supersede any older catalog read.
                        if scope.is_none() {
                            this.loading = None;
                            this.set_books(&evidence_set.editions);
                        } else if this.books.is_empty() && this.loading.is_none() {
                            // A scoped result cannot rebuild a failed collection list.
                            this.reload_books(cx);
                        }
                        if let Some(scope) = &this.scope
                            && let Some(current) = evidence_set.editions.iter().find(|e| e.current)
                            && scope.source != current.source
                        {
                            this.status =
                                format!("Edition changed from {}. {}", label(scope), this.status);
                            this.scope = Some(current.clone());
                        }
                        this.results = Some(cx.new(|_| evidence_set));
                    }
                    Err(error) => this.status = format!("{} search failed: {error}", name(mode)),
                }
                cx.notify();
            })
            .ok();
        });
        self.job = Some(SearchJob {
            id: uuid::Uuid::new_v4(),
            cancel,
            task: Some(task),
        });
        cx.notify();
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

impl Focusable for Search {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Search {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = self
            .scope
            .as_ref()
            .map(label)
            .unwrap_or_else(|| "All subscribed books".into());
        div()
            .id("document-search-panel")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .p_2()
            .gap_2()
            .child(format!("Document Search · {}", name(self.mode)))
            .child(
                Button::new("document-scope")
                    .small()
                    .label(format!("{scope} ▾"))
                    .tooltip(scope)
                    .accessibility_label("Choose book")
                    .disabled(self.loading.is_some())
                    .on_click(cx.listener(Self::choose_book)),
            )
            .child(self.controls(cx))
            .child(
                div()
                    .id("document-results")
                    .min_h_0()
                    .flex_1()
                    .relative()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(self.results_view(cx))
                    .vertical_scrollbar(&self.scroll),
            )
            .when_some(self.menu.as_ref(), |d, menu| d.child(menu.layer(window)))
    }
}

impl Search {
    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
                            this.mode = other;
                            this.submit(cx);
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
                            if this.job.as_ref().is_some_and(|job| job.id == displayed) {
                                this.job = None;
                                this.status = format!("{} search cancelled.", name(this.mode));
                                cx.notify();
                            }
                        })),
                )
            })
    }

    fn results_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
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
                    let open = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
                        let Some(results) =
                            this.results.as_ref().filter(|r| r.entity_id() == snapshot)
                        else {
                            return;
                        };
                        let evidence = results.read(cx);
                        let hit = &evidence.hits[i].passage;
                        if let Some(edition) =
                            evidence.editions.iter().find(|e| e.source == hit.source)
                        {
                            read(
                                this.owner.clone(),
                                this.data_dir.clone(),
                                edition.clone(),
                                Some(hit.clone()),
                                w,
                                cx,
                            );
                        }
                    };

                    let text = snippet(p, &self.submitted);
                    Button::new(format!("document-hit-{snapshot}-{i}"))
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
                }))
            })
            .into_any_element()
    }
}
