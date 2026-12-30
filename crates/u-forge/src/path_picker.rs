use gpui::component::button::{Button, ButtonVariants};
use std::path::PathBuf;

use crate::{
    editable::{TextChanged, TextFieldView},
    form_dialog::FormDialog,
};
use gpui::component::dialog::{Dialog, DialogFooter};
use gpui::{Context, Entity, EventEmitter, FocusHandle, Task, Window, div, prelude::*, px};

// ── Picker mode & kind ────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub(crate) enum PickerMode {
    File,
    Directory,
    Schema,
}

/// One native prompt per form. Bind the target at launch, not on reply.
#[derive(Default)]
pub(crate) struct BrowseRequest {
    generation: u64,
    task: Option<Task<()>>,
}

impl BrowseRequest {
    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
    }

    pub(crate) fn start<T: 'static>(
        &mut self,
        mode: PickerMode,
        field: Entity<TextFieldView>,
        cx: &mut Context<T>,
        owner: fn(&T) -> &Self,
    ) {
        self.choose(mode, cx, owner, move |_, result, cx| {
            if let Ok(Some(path)) = result {
                field.update(cx, |field, cx| {
                    let path = path.to_string_lossy();
                    field.set_content(&path, cx);
                    // Choosing a path is a user edit, unlike the silent initial prefill.
                    cx.emit(TextChanged(path.into_owned()));
                });
            }
        });
    }

    /// Preserve native paths and distinguish a cancelled prompt from a failed one.
    pub(crate) fn choose<T: 'static>(
        &mut self,
        mode: PickerMode,
        cx: &mut Context<T>,
        owner: fn(&T) -> &Self,
        complete: impl FnOnce(&mut T, Result<Option<PathBuf>, ()>, &mut Context<T>) + 'static,
    ) {
        self.invalidate();
        let generation = self.generation;
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: matches!(mode, PickerMode::File),
            directories: matches!(mode, PickerMode::Directory | PickerMode::Schema),
            multiple: false,
            prompt: None,
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                _ => Err(()),
            };
            this.update(cx, |form, cx| {
                if owner(form).generation == generation {
                    complete(form, result, cx);
                }
            })
            .ok();
        }));
    }
}

/// Which AppView operation the picker is driving.
pub(crate) enum PathPickerKind {
    Pdf { replace: Option<uuid::Uuid> },
    DataFile,
    SchemaDir,
    ExportDir,
    WorldExportDir,
}

// ── Events ────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct PathConfirmed(pub(crate) PathBuf);
pub(crate) struct PathCancelled;
#[derive(Clone)]
pub(crate) struct PreviousRequested;

// ── PathPickerModal ───────────────────────────────────────────────────────────

pub(crate) struct PathPickerModal {
    mode: PickerMode,
    pub(crate) offer_previous: bool,
    pub(crate) pdf_groups: Vec<u_forge_documents::Group>,
    pub(crate) pdf_group: i64,
    pub(crate) description: Option<&'static str>,
    title: String,
    confirm_label: String,
    pub(crate) path_field: Entity<TextFieldView>,
    pub(crate) dialog: FormDialog,
    return_focus: FocusHandle,
    browse: BrowseRequest,
}

impl EventEmitter<PreviousRequested> for PathPickerModal {}
impl EventEmitter<PathConfirmed> for PathPickerModal {}
impl EventEmitter<PathCancelled> for PathPickerModal {}

impl PathPickerModal {
    pub(crate) fn new(
        mode: PickerMode,
        title: &str,
        confirm_label: &str,
        initial_path: &str,
        return_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let path_field = cx.new(|cx| TextFieldView::new_path(initial_path, cx));
        Self {
            mode,
            offer_previous: false,
            pdf_groups: Vec::new(),
            pdf_group: u_forge_documents::UNGROUPED,
            description: None,
            title: title.to_string(),
            confirm_label: confirm_label.to_string(),
            path_field,
            dialog: FormDialog::default(),
            return_focus,
            browse: BrowseRequest::default(),
        }
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        self.browse
            .start(self.mode, self.path_field.clone(), cx, |form| &form.browse);
    }

    fn finish<E: 'static>(&mut self, event: E, window: &mut Window, cx: &mut Context<Self>)
    where
        Self: EventEmitter<E>,
    {
        if !self.dialog.close(window, cx) {
            return;
        }
        self.browse.invalidate();
        self.return_focus.focus(window, cx);
        cx.emit(event);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(PathCancelled, window, cx);
    }

    fn build(&mut self, dialog: Dialog, _: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let mut footer = DialogFooter::new();
        if self.offer_previous {
            footer = footer.child(
                Button::new("preview-previous")
                    .label("Preview previous")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish(PreviousRequested, window, cx)
                    })),
            );
        }
        dialog
            .title(self.title.clone())
            .w(px(520.))
            .close_button(false)
            .when_some(self.description, |d, help| {
                d.child(div().text_sm().child(help))
            })
            .when(matches!(self.mode, PickerMode::Schema), |dialog| {
                dialog
                    .child(div().text_sm().child("For definitions only, browse for a folder or choose schema.json. For a package upgrade, choose the target .ontology.json file with its earlier releases in the same folder."))
            })
            .child(path_row(
                self.path_field.clone(),
                cx.listener(|this, _, _, cx| this.browse(cx)),
            ))
            .when(!self.pdf_groups.is_empty(), |dialog| {
                dialog.child(div().flex().items_center().gap_2().flex_wrap()
                    .child("Group for new books:")
                    .children(self.pdf_groups.iter().map(|group| {
                        let id = group.id;
                        gpui::component::radio::Radio::new(format!("pdf-group-{id}"))
                            .label(group.name.clone())
                            .checked(id == self.pdf_group)
                            .on_change(cx.listener(move |this, _, _, cx| {
                                this.pdf_group = id;
                                cx.notify();
                            }))
                    })))
            })
            .when(matches!(self.mode, PickerMode::Schema), |dialog| {
                dialog.child(
                    Button::new("browse-schema-file")
                        .label("Choose file…")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browse.start(
                                PickerMode::File,
                                this.path_field.clone(),
                                cx,
                                |form| &form.browse,
                            );
                        })),
                )
            })
            .footer(
                footer
                    .child(
                        Button::new("path-picker-cancel")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(
                        Button::new("path-picker-confirm")
                            .label(self.confirm_label.clone())
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                let path =
                                    PathBuf::from(this.path_field.read(cx).value(cx).to_string());
                                this.finish(PathConfirmed(path), window, cx);
                            })),
                    ),
            )
    }
}

pub(crate) fn path_row(
    field: Entity<TextFieldView>,
    browse: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w_0().child(field))
        .child(
            Button::new("browse-path")
                .ghost()
                .icon(gpui::assets::IconName::FolderOpen)
                .accessibility_label("Browse for a path")
                .tooltip("Browse for a path")
                .on_click(browse),
        )
}

impl Render for PathPickerModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.dialog.mount(
            window,
            cx,
            |this| &mut this.dialog,
            Self::build,
            Self::cancel,
        );
        gpui::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{click_control, theme::UiTheme};
    use gpui::{Focusable, TestAppContext};

    #[gpui::test]
    fn picker_only_confirms_the_edited_path_on_explicit_activation(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let picker = cx.new(|cx| {
            PathPickerModal::new(
                PickerMode::File,
                "Choose data",
                "Import",
                "old",
                cx.focus_handle(),
                cx,
            )
        });
        let mut confirmed = cx.events::<PathConfirmed, _>(&picker);
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(picker.clone(), window, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                picker
                    .read(cx)
                    .path_field
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(
                gpui::base::test_support::snapshots(window)
                    .iter()
                    .any(|el| el.role() == Some(gpui::Role::Dialog)
                        && el.label() == Some("Choose data"))
            );
        });
        click_control(cx, "Browse for a path");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec!["new".into()])
        });
        cx.run_until_parked();
        for response in [None, Some(vec![])] {
            click_control(cx, "Browse for a path");
            cx.simulate_path_prompt_response(|_| response);
            cx.run_until_parked();
            assert_eq!(
                picker.read_with(cx, |p, cx| p.path_field.read(cx).value(cx).to_string()),
                "new"
            );
            assert!(confirmed.try_recv().is_err());
        }
        cx.update(|window, cx| {
            picker
                .read(cx)
                .path_field
                .focus_handle(cx)
                .focus(window, cx)
        });
        cx.simulate_keystrokes("end");
        cx.simulate_input(".jsonl");
        cx.simulate_keystrokes("enter");
        assert!(confirmed.try_recv().is_err());
        cx.simulate_keystrokes("shift-tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(confirmed.try_recv().unwrap().0, PathBuf::from("new.jsonl"));
        assert!(confirmed.try_recv().is_err());
        cx.update(|window, cx| assert!(picker.read(cx).return_focus.is_focused(window)));
    }

    #[gpui::test]
    fn preview_previous_rejects_late_browse_and_never_confirms(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let picker = cx.new(|cx| {
            let mut picker = PathPickerModal::new(
                PickerMode::Directory,
                "Choose schema",
                "Preview",
                "prefilled",
                cx.focus_handle(),
                cx,
            );
            picker.offer_previous = true;
            picker
        });
        let mut previous = cx.events::<PreviousRequested, _>(&picker);
        let mut confirmed = cx.events::<PathConfirmed, _>(&picker);
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(picker.clone(), window, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let value = |cx: &mut gpui::VisualTestContext| {
            picker.read_with(cx, |picker, cx| {
                picker.path_field.read(cx).value(cx).to_string()
            })
        };
        assert_eq!(value(cx), "prefilled");
        cx.simulate_keystrokes("enter");
        click_control(cx, "Browse for a path");
        assert!(cx.did_prompt_for_paths());
        click_control(cx, "Preview previous");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec!["late".into()])
        });
        cx.run_until_parked();
        assert_eq!(value(cx), "prefilled");
        assert!(previous.try_recv().is_ok());
        assert!(previous.try_recv().is_err());
        assert!(confirmed.try_recv().is_err());
        cx.update(|window, cx| assert!(picker.read(cx).return_focus.is_focused(window)));
    }
}
