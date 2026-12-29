//! A profile-level library. Use the active Standard queue, never world storage.
mod import;
mod search;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, Focusable, Task, Window,
    component::{
        ActiveTheme, Disableable,
        button::{Button, ButtonVariants},
        dialog::{Dialog, DialogFooter},
    },
    div,
    prelude::*,
    px,
};
use tokio::{runtime::Handle, sync::watch};
use u_forge_core::queue::{CancellationToken, InferenceQueue};
use u_forge_documents::{CancelToken, Edition, Library, PassageMode, PdfImporter, Retrieval};

use crate::{
    editable::TextFieldView,
    form_dialog::FormDialog,
    path_picker::{BrowseRequest, PickerMode, path_row},
};
use import::{Request, complete, coverage, label};

#[derive(Clone)]
pub(crate) struct LibraryClosed;
impl EventEmitter<LibraryClosed> for LibraryDialog {}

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

pub(crate) struct LibraryDialog {
    dialog: FormDialog,
    caller: FocusHandle,
    runtime: Handle,
    data_dir: PathBuf,
    path: Entity<TextFieldView>,
    browse: BrowseRequest,
    replacing: Option<Edition>,
    search: Option<search::Search>,
    editions: Vec<Edition>,
    importer: Option<Box<PdfImporter>>,
    job: Option<Job>,
    standard: Option<InferenceQueue>,
    status: String,
}

impl LibraryDialog {
    pub(crate) fn new(
        data_dir: PathBuf,
        runtime: Handle,
        caller: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            dialog: FormDialog::default(),
            caller,
            runtime,
            data_dir,
            path: cx.new(|cx| TextFieldView::new(false, "PDF path", cx)),
            browse: BrowseRequest::default(),
            replacing: None,
            search: None,
            editions: vec![],
            importer: None,
            job: None,
            standard: None,
            status: String::new(),
        };
        this.start(Request::Refresh, cx);
        this
    }

    fn start(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.browse.invalidate();
        self.status = match &request {
            Request::Refresh => "Opening library…",
            Request::Retry(_) => "Loading saved PDF…",
            Request::File(..) => "Reading PDF…",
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
            anyhow::Ok((importer, result, library.editions()?))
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
                    Ok((importer, result, editions)) => {
                        this.importer = importer;
                        this.editions = editions;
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

    pub(crate) fn set_standard(&mut self, queue: Option<InferenceQueue>, cx: &mut Context<Self>) {
        if let Some(Job::Index(token, _)) = &self.job {
            token.supersede();
        }
        if let Some(search) = &mut self.search {
            search.retire_semantic();
        }
        self.standard = queue.filter(|q| q.has_embedding());
        cx.notify();
    }

    fn index(&mut self, edition: &Edition, cx: &mut Context<Self>) {
        if self.job.is_some() || self.replacing.is_some() || !self.editions.contains(edition) {
            return;
        }
        let Some(queue) = self.standard.clone() else {
            self.status = "Meaning index unavailable: no Standard embedding model. Check Backend Settings or use Words.".into();
            cx.notify();
            return;
        };
        self.browse.invalidate();
        let data_dir = self.data_dir.clone();
        let source = edition.source.clone();
        let name = label(edition);
        self.status = format!("Indexing {name} for Meaning…");
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let worker = self.runtime.spawn(async move {
            let library =
                tokio::task::spawn_blocking(move || Library::open_in(&data_dir)).await??;
            Retrieval::from(library).index(&source, &queue, &stop).await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = worker
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| Ok(r?));
            this.update(cx, |this, cx| {
                let Some(job) = this.job.take() else { return };
                this.status = match result {
                    Ok(count) => format!("{name}: indexed {count} passages for Meaning."),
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
        self.browse.invalidate();
        if let Some(job) = self.job.take() {
            job.cancel();
            match job {
                Job::Index(_, task) | Job::Import(_, task) => task.detach(),
            }
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.close(window, cx) {
            self.cancel_work();
            self.caller.focus(window, cx);
            cx.emit(LibraryClosed);
        }
    }

    fn select_replacement(
        &mut self,
        target: Option<Edition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replacing = target;
        self.browse.invalidate();
        self.path.update(cx, |field, cx| field.set_content("", cx));
        self.path.focus_handle(cx).focus(window, cx);
        self.status.clear();
        cx.notify();
    }

    fn file_row(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let replacing = self.replacing.is_some();
        let path = path_row(
            self.path.clone(),
            cx.listener(|this, _, _, cx| {
                this.browse
                    .start(PickerMode::File, this.path.clone(), cx, |s| &s.browse);
            }),
        );
        let submit = Button::new("library-import")
            .label(if replacing {
                "Replace PDF"
            } else {
                "Import PDF"
            })
            .primary()
            .disabled(self.job.is_some())
            .on_click(cx.listener(|this, _, _, cx| {
                let path = PathBuf::from(this.path.read(cx).value(cx).as_ref());
                if path.as_os_str().is_empty() {
                    this.status = "Choose a PDF file or enter its path.".into();
                    cx.notify();
                    return;
                }
                let target = this.replacing.take().map(|e| e.source.document_id);
                this.start(Request::File(path, target), cx);
            }));
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(path))
            .when(replacing, |row| {
                row.child(
                    Button::new("library-keep").label("Back").on_click(
                        cx.listener(|this, _, w, cx| this.select_replacement(None, w, cx)),
                    ),
                )
            })
            .child(submit)
    }

    fn book(
        &self,
        i: usize,
        edition: &Edition,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let disabled = self.job.is_some() || self.replacing.is_some();
        let actions = div()
            .flex()
            .gap_2()
            .flex_wrap()
            .when(edition.current, |row| {
                let scope = edition.clone();
                let meaning = edition.clone();
                let target = edition.clone();
                row.child(
                    Button::new(("library-words", i))
                        .label("Words")
                        .accessibility_label(format!("Words in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_search(Some(scope.clone()), PassageMode::Words, w, cx)
                        })),
                )
                .child(
                    Button::new(("library-meaning", i))
                        .label("Meaning")
                        .accessibility_label(format!("Meaning in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_search(Some(meaning.clone()), PassageMode::Semantic, w, cx)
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
                let target = edition.clone();
                row.child(
                    Button::new(("library-replace", i))
                        .label("Replace…")
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.select_replacement(Some(target.clone()), w, cx)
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
    }

    fn books(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div().flex().flex_col().gap_2()
            .child("Books are shared across universes. Words works offline. Index a book with Standard embeddings to search by meaning.")
            .when_some(self.replacing.as_ref(), |d, e| {
                d.child(format!("Replacing {}. Words keeps using this edition until the replacement is complete.", label(e)))
            })
            .child(self.file_row(cx))
            .child(div().flex().flex_wrap().gap_2()
                .child(Button::new("library-all").label("Words · All books")
                    .on_click(cx.listener(|this, _, w, cx| this.open_search(None, PassageMode::Words, w, cx))))
                .child(Button::new("library-meaning-all").label("Meaning · All books")
                    .on_click(cx.listener(|this, _, w, cx| this.open_search(None, PassageMode::Semantic, w, cx)))))
            .when(self.editions.is_empty() && self.job.is_none(), |d| d.child("No books in this library."))
            .children(self.editions.iter().enumerate().map(|(i, e)| self.book(i, e, cx)))
    }

    fn build(&mut self, dialog: Dialog, _: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let footer = DialogFooter::new()
            .when_some(self.search.as_ref(), |footer, search| {
                footer.child(
                    Button::new("library-back")
                        .label(search.back_label())
                        .on_click(cx.listener(|this, _, w, cx| this.back(w, cx))),
                )
            })
            .when_some(self.job.as_ref(), |footer, job| {
                footer.child(
                    Button::new("library-cancel")
                        .label("Cancel")
                        .disabled(job.cancelled())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(job) = &this.job {
                                job.cancel();
                                this.status = match job {
                                    Job::Import(..) => {
                                        "Cancelling… A running page may finish first."
                                    }
                                    Job::Index(..) => "Cancelling indexing…",
                                }
                                .into();
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                Button::new("library-close")
                    .label("Close")
                    .on_click(cx.listener(|this, _, w, cx| this.close(w, cx))),
            );
        dialog
            .title("PDF Library")
            .w(px(880.))
            .close_button(false)
            .when(
                !self.status.is_empty() && (self.search.is_none() || self.job.is_some()),
                |d| d.child(div().text_sm().child(self.status.clone())),
            )
            .child(match &self.search {
                Some(search) => search.body(cx),
                None => self.books(cx).into_any_element(),
            })
            .footer(footer)
    }
}

impl Drop for LibraryDialog {
    fn drop(&mut self) {
        self.cancel_work();
    }
}

impl Render for LibraryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.dialog
            .mount(window, cx, |s| &mut s.dialog, Self::build, Self::close);
        gpui::Empty
    }
}
