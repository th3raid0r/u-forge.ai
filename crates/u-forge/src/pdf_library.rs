//! A profile-level library. Use the active retrieval queues, never world storage.
mod groups;
mod import;
mod reader;
mod search;
pub(crate) use reader::Reader;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Task, Window,
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
};
use tokio::{runtime::Handle, sync::watch};
use u_forge_core::{
    queue::{CancellationToken, InferenceQueue},
    search::HybridSearchConfig,
};
use u_forge_documents::{
    CancelToken, Edition, Group, Library, PassageMode, PdfImporter, Retrieval, UNGROUPED,
};

pub(crate) use import::label;
use import::{Request, complete, coverage};

pub(crate) struct PickPdf {
    pub replace: Option<uuid::Uuid>,
    pub title: String,
}

impl EventEmitter<PickPdf> for LibraryView {}

enum Job {
    Import(CancelToken, Task<()>),
    Index(CancellationToken, Task<()>),
}

impl Job {
    fn cancel(&self) {
        match self {
            Self::Import(token, _) => token.cancel(),
            Self::Index(token, _) => token.cancel(),
        }
    }

    fn cancelled(&self) -> bool {
        match self {
            Self::Import(token, _) => token.is_cancelled(),
            Self::Index(token, _) => token.is_cancelled(),
        }
    }
}

pub(crate) struct LibraryView {
    pub(crate) owner: Option<gpui::WeakEntity<crate::AppView>>,
    scroll: gpui::ScrollHandle,
    focus: FocusHandle,
    runtime: Handle,
    data_dir: PathBuf,
    search: Option<search::Search>,
    in_panel: bool,
    world: uuid::Uuid,
    pub(crate) groups: Vec<Group>,
    editor: Option<groups::Editor>,
    moving: Option<uuid::Uuid>,
    saving: Option<Task<()>>,
    editions: Vec<Edition>,
    importer: Option<Box<PdfImporter>>,
    job: Option<Job>,
    standard: Option<InferenceQueue>,
    hq: Option<InferenceQueue>,
    pub(crate) search_config: HybridSearchConfig,
    status: String,
}

impl LibraryView {
    pub(crate) fn new(
        data_dir: PathBuf,
        world: uuid::Uuid,
        runtime: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::empty(data_dir, world, runtime, cx);
        this.start(Request::Refresh, cx);
        this
    }

    /// Independent search state, without starting catalog management or an import.
    pub(crate) fn panel(
        data_dir: PathBuf,
        world: uuid::Uuid,
        runtime: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::empty(data_dir, world, runtime, cx);
        this.in_panel = true;
        this.search = Some(search::Search::new(None, PassageMode::Words, cx));
        this
    }

    fn empty(
        data_dir: PathBuf,
        world: uuid::Uuid,
        runtime: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            owner: None,
            in_panel: false,
            scroll: gpui::ScrollHandle::default(),
            focus: cx.focus_handle(),
            runtime,
            data_dir,
            search: None,
            world,
            groups: vec![],
            editor: None,
            moving: None,
            saving: None,
            editions: vec![],
            importer: None,
            job: None,
            standard: None,
            hq: None,
            search_config: HybridSearchConfig::default(),
            status: String::new(),
        }
    }

    fn start(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let world = self.world;
        self.status = match &request {
            Request::Refresh => "Opening Document Library…",
            Request::Retry(_) => "Loading saved document…",
            Request::File(..) => "Reading document…",
        }
        .into();
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let data_dir = self.data_dir.clone();
        let mut importer = self.importer.take();
        let (progress, mut updates) = watch::channel(self.status.clone());
        let worker = self.runtime.spawn_blocking(move || {
            let mut library = Library::open_in(&data_dir)?;
            let result = import::run(&mut library, &mut importer, request, &stop, progress);
            // Staging may have succeeded even if conversion failed or was cancelled.
            anyhow::Ok((
                importer,
                result,
                library.editions()?,
                library.groups(world)?,
            ))
        });
        let task = cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let status = updates.borrow_and_update().clone();
                this.update(cx, |this, cx| {
                    if this.job.as_ref().is_some_and(|j| !j.cancelled()) {
                        this.status = status;
                        cx.notify();
                    }
                })
                .ok();
            }
            let result = worker.await.map_err(anyhow::Error::from).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.job = None;
                match result {
                    Ok((importer, result, editions, groups)) => {
                        this.groups = groups;
                        this.importer = importer;
                        this.editions = editions;
                        this.refresh_readers(cx);
                        this.refresh_search(cx);
                        this.status = result.unwrap_or_else(|e| import::message(&e));
                    }
                    Err(e) => this.status = import::message(&e),
                }
                cx.notify();
            })
            .ok();
        });
        self.job = Some(Job::Import(cancel, task));
        cx.notify();
    }

    fn refresh_readers(&self, cx: &mut Context<Self>) {
        // The GM can switch back to the old tab before a retry finishes.
        // A missing catalog entry may just be a retired, still readable file.
        let Some(owner) = self.owner.as_ref().and_then(|owner| owner.upgrade()) else {
            return;
        };
        for reader in owner.read(cx).readers.clone() {
            let open = &reader.read(cx).edition;
            if self
                .editions
                .iter()
                .any(|e| e.source == open.source && e.publication != open.publication)
            {
                reader.update(cx, |reader, cx| {
                    reader.unavailable();
                    cx.notify();
                });
            }
        }
    }

    pub(crate) fn set_queues(
        &mut self,
        queue: Option<InferenceQueue>,
        hq: Option<InferenceQueue>,
        cx: &mut Context<Self>,
    ) {
        if let Some(Job::Index(token, _)) = &self.job {
            token.supersede();
        }
        if let Some(search) = &mut self.search {
            search.retire_semantic();
        }
        self.standard = queue;
        self.hq = hq;
        cx.notify();
    }

    fn index(&mut self, edition: &Edition, cx: &mut Context<Self>) {
        if self.busy() || !self.editions.contains(edition) {
            return;
        }
        let Some(queue) = self.standard.clone().filter(|q| q.has_embedding()) else {
            self.status = "Meaning index unavailable: no Standard embedding model. Check Backend Settings or use Words.".into();
            cx.notify();
            return;
        };
        let data_dir = self.data_dir.clone();
        let source = edition.source.clone();
        let name = label(edition);
        let hq = self.hq.clone();
        self.status = format!("Indexing {name} for Meaning…");
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let worker = self.runtime.spawn(async move {
            let library =
                tokio::task::spawn_blocking(move || Library::open_in(&data_dir)).await??;
            Retrieval::from(library)
                .index_for_meaning(&source, &queue, hq.as_ref(), &stop)
                .await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| Ok(r?));
            this.update(cx, |this, cx| {
                let Some(job) = this.job.take() else { return };
                this.status = match result {
                    Ok(coverage) => {
                        let hq = coverage.hq.map_or_else(
                            || "off or unavailable".to_owned(),
                            |n| format!("{n} passages"),
                        );
                        format!(
                            "{name}: indexed {} passages for Meaning (Standard). HQ: {hq}.",
                            coverage.standard
                        )
                    }
                    Err(_) if job.cancelled() => format!("{name}: indexing cancelled."),
                    Err(e) => format!("{name}: indexing failed: {e}"),
                };
                cx.notify();
            })
            .ok();
        });
        self.job = Some(Job::Index(cancel, task));
        cx.notify();
    }

    pub(crate) fn cancel_work(&mut self) {
        self.search = None;
        if let Some(save) = self.saving.take() {
            save.detach();
        }
        if let Some(job) = self.job.take() {
            job.cancel();
            match job {
                Job::Index(_, task) | Job::Import(_, task) => task.detach(),
            }
        }
    }

    pub(crate) fn import_file(
        &mut self,
        path: PathBuf,
        replace: Option<uuid::Uuid>,
        group: i64,
        cx: &mut Context<Self>,
    ) {
        if path.as_os_str().is_empty() {
            self.status = "Choose a document or enter its path.".into();
            cx.notify();
            return;
        }
        self.start(Request::File(path, replace, group), cx);
    }

    fn read(
        &self,
        edition: Edition,
        citation: Option<u_forge_documents::Passage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.owner.clone() else {
            return;
        };
        let data_dir = self.data_dir.clone();
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |app, cx| {
                    app.open_document(data_dir, edition, citation, window, cx)
                })
                .ok();
        });
    }

    fn book(
        &self,
        i: usize,
        edition: &Edition,
        subscribed: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let disabled = self.busy();
        let document = edition.source.document_id;
        let actions = div()
            .flex()
            .gap_2()
            .flex_wrap()
            .child({
                let book = edition.clone();
                Button::new(("library-read", i))
                    .label("Read")
                    .accessibility_label(format!("Read {}", label(edition)))
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.read(book.clone(), None, w, cx)),
                    )
            })
            .when(edition.current, |row| {
                let scope = edition.clone();
                let meaning = edition.clone();
                let best = edition.clone();
                let target = edition.clone();
                row.child(
                    Button::new(("library-words", i))
                        .label("Words")
                        .disabled(!subscribed || self.saving.is_some())
                        .accessibility_label(format!("Words in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_search(Some(scope.clone()), PassageMode::Words, w, cx)
                        })),
                )
                .child(
                    Button::new(("library-meaning", i))
                        .label("Meaning")
                        .disabled(!subscribed || self.saving.is_some())
                        .accessibility_label(format!("Meaning in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_search(Some(meaning.clone()), PassageMode::Semantic, w, cx)
                        })),
                )
                .child(
                    Button::new(("library-best", i))
                        .label("Best Match")
                        .disabled(!subscribed || self.saving.is_some())
                        .accessibility_label(format!("Best Match in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_search(Some(best.clone()), PassageMode::Hybrid, w, cx)
                        })),
                )
                .child(
                    Button::new(("library-index", i))
                        .label("Index for Meaning")
                        .accessibility_label(format!("Index {} for Meaning", label(edition)))
                        .disabled(
                            disabled
                                || !edition
                                    .coverage
                                    .as_ref()
                                    .is_some_and(|c| c.passage_count > 0),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.index(&target, cx))),
                )
            })
            .when(!complete(edition), |row| {
                let source = edition.source.clone();
                row.child(
                    Button::new(("library-retry", i))
                        .label("Retry")
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start(Request::Retry(source.clone()), cx)
                        })),
                )
            })
            .when(edition.current, |row| {
                let replace = Some(edition.source.document_id);
                let title = format!("Replace {}", label(edition));
                row.child(
                    Button::new(("library-replace", i))
                        .label("Replace…")
                        .disabled(disabled)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(PickPdf {
                                replace,
                                title: title.clone(),
                            })
                        })),
                )
            })
            .when(edition.current && self.groups.len() > 1, |row| {
                row.child(
                    Button::new(("library-move", i))
                        .label("Move…")
                        .accessibility_label(format!("Move {}", label(edition)))
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.moving = Some(document);
                            cx.notify();
                        })),
                )
            });
        div()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(label(edition))
            .child(div().text_sm().child(coverage(edition)))
            .when(!edition.current, |d| {
                d.child("Pending replacement · not searched")
            })
            .child(actions)
            .when(edition.current && self.moving == Some(document), |row| {
                row.child(self.destinations(edition, cx))
            })
    }

    fn books(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div().flex().flex_col().gap_2()
            .child("Manage all books here. Check groups to include them in this universe’s search and Assistant results.")
            .child(div().flex().flex_wrap().gap_2()
                .child(Button::new("library-import").label("Import document…").primary()
                    .disabled(self.busy())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PickPdf {
                        replace: None,
                        title: "Import document".into(),
                    }))))
                .child(Button::new("library-all").label("Words · All books")
                    .disabled(self.saving.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.open_search(None, PassageMode::Words, w, cx))))
                .child(Button::new("library-meaning-all").label("Meaning · All books")
                    .disabled(self.saving.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.open_search(None, PassageMode::Semantic, w, cx))))
                .child(Button::new("library-best-all").label("Best Match · All books")
                    .disabled(self.saving.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.open_search(None, PassageMode::Hybrid, w, cx))))
                .child(Button::new("library-group-add").label("New group…")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, w, cx| this.edit_group(None, w, cx)))))
            .when_some(self.editor.as_ref().filter(|e| e.id.is_none()), |row, editor| row.child(self.group_editor(editor, cx)))
            .when(self.editions.is_empty() && self.job.is_none(), |d| d.child("No books in the Document Library."))
            .when(!self.groups.is_empty() && !self.groups.iter().any(|g| g.subscribed), |d| d.child("No groups selected. Searches in this universe will return no books."))
            .children(self.groups.iter().map(|group| self.group(group, cx)))
    }
}

impl Drop for LibraryView {
    fn drop(&mut self) {
        self.cancel_work();
    }
}

impl Focusable for LibraryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LibraryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.in_panel {
            return div()
                .id("document-search-panel")
                .track_focus(&self.focus)
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .p_2()
                .gap_2()
                .child("Document Search")
                .when_some(self.search.as_ref(), |panel, search| {
                    panel.child(search.panel(&self.scroll, cx))
                })
                .into_any_element();
        }
        let searching_during_job = self.search.is_some() && self.job.is_some();
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(searching_during_job, |bar| bar.flex_wrap().gap_y_0())
            .when_some(self.search.as_ref(), |bar, search| {
                bar.child(
                    Button::new("library-back")
                        .label(search.back_label())
                        .when(searching_during_job, |button| button.xsmall())
                        .on_click(cx.listener(|this, _, w, cx| this.back(w, cx))),
                )
            })
            .when_some(self.job.as_ref(), |bar, job| {
                bar.child(
                    Button::new("library-cancel")
                        .label("Cancel")
                        .when(searching_during_job, |button| button.xsmall())
                        .disabled(job.cancelled())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(job) = &this.job {
                                job.cancel();
                                this.status = match job {
                                    Job::Import(..) => {
                                        "Cancelling… The current conversion step may finish first."
                                    }
                                    Job::Index(..) => "Cancelling indexing…",
                                }
                                .into();
                                cx.notify();
                            }
                        })),
                )
            })
            .when(!self.status.is_empty(), |bar| {
                // Keep the full error scrollable without displacing the book actions.
                bar.child(
                    div()
                        .debug_selector(|| "library-status".into())
                        .flex_1()
                        .min_w_0()
                        .when(searching_during_job, |status| {
                            status.flex_basis(gpui::rems(8.))
                        })
                        .text_sm()
                        .line_height(gpui::rems(1.25))
                        .h_auto()
                        .max_h(gpui::rems(2.5))
                        .child(self.status.clone())
                        .overflow_y_scrollbar(),
                )
            });
        div()
            .id("library-view")
            .debug_selector(|| "library-view".into())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .p_3()
            .gap_2()
            // Leave a full input row below the two-line progress readout.
            .when(searching_during_job, |view| view.py_0p5().gap_1())
            .when(self.search.is_some() || !self.status.is_empty(), |view| {
                view.child(toolbar)
            })
            .child(
                div()
                    .id(if self.search.is_some() {
                        "library-results"
                    } else {
                        "library-books"
                    })
                    .min_h_0()
                    .flex_1()
                    .relative()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(match &self.search {
                        Some(search) => search.body(cx),
                        None => self.books(cx).into_any_element(),
                    })
                    .vertical_scrollbar(&self.scroll),
            )
            .into_any_element()
    }
}
