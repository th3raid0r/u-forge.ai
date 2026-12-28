//! A profile-level library. No graph, queue, model selection or world paths.
mod import;
#[cfg(test)]
mod tests;
mod words;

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
use u_forge_documents::{CancelToken, Edition, Library, PdfImporter};

use crate::{
    editable::TextFieldView,
    form_dialog::FormDialog,
    path_picker::{BrowseRequest, PickerMode, path_row},
};
use import::{Request, complete, coverage, label};

#[derive(Clone)]
pub(crate) struct LibraryClosed;
impl EventEmitter<LibraryClosed> for LibraryDialog {}

struct ImportJob {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for ImportJob {
    fn drop(&mut self) {
        self.cancel.cancel();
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
    search: Option<words::Search>,
    editions: Vec<Edition>,
    importer: Option<Box<PdfImporter>>,
    job: Option<ImportJob>,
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
                    if this.job.as_ref().is_some_and(|j| !j.cancel.is_cancelled()) {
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
                        this.refresh_words(cx);
                        this.status = result.unwrap_or_else(|e| import::message(&e));
                    }
                    Err(e) => this.status = import::message(&e),
                }
                cx.notify();
            })
            .ok();
        });
        self.job = Some(ImportJob {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.close(window, cx) {
            self.job = None;
            self.search = None;
            self.browse.invalidate();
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
            .when(edition.current, |row| {
                let scope = edition.clone();
                row.child(
                    Button::new(("library-words", i))
                        .label("Words")
                        .accessibility_label(format!("Words in {}", label(edition)))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_words(Some(scope.clone()), w, cx)
                        })),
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
            .child("Books are shared across worlds. Import once; search indexed passages with Words.")
            .when_some(self.replacing.as_ref(), |d, e| {
                d.child(format!("Replacing {}. Words keeps using this edition until the replacement is complete.", label(e)))
            })
            .child(self.file_row(cx))
            .child(div().child(Button::new("library-all").label("Words · All books")
                .on_click(cx.listener(|this, _, w, cx| this.open_words(None, w, cx)))))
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
                        .disabled(job.cancel.is_cancelled())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(job) = &this.job {
                                job.cancel.cancel();
                                this.status = "Cancelling… A running page may finish first.".into();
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

impl Render for LibraryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.dialog
            .mount(window, cx, |s| &mut s.dialog, Self::build, Self::close);
        gpui::Empty
    }
}
