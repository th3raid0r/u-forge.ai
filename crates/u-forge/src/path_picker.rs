use gpui::component::button::{Button, ButtonVariants};
use std::path::PathBuf;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Task, Window,
    deferred, div, prelude::*, px, rgb, rgba,
};

use crate::editable::TextFieldView;

use crate::ui::theme::UiTheme;
use gpui::base::FocusTrapElement as _;

// ── Picker mode & kind ────────────────────────────────────────────────────────

pub(crate) enum PickerMode {
    File,
    Directory,
}

/// Which AppView operation the picker is driving.
pub(crate) enum PathPickerKind {
    DataFile,
    SchemaDir,
    ExportDir,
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
    title: String,
    confirm_label: String,
    pub(crate) path_field: Entity<TextFieldView>,
    focus: FocusHandle,
    return_focus: FocusHandle,
    browse_generation: u64,
    browse_task: Option<Task<()>>,
}

impl EventEmitter<PreviousRequested> for PathPickerModal {}
impl EventEmitter<PathConfirmed> for PathPickerModal {}
impl EventEmitter<PathCancelled> for PathPickerModal {}

impl Focusable for PathPickerModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PathPickerModal {
    pub(crate) fn new(
        mode: PickerMode,
        title: &str,
        confirm_label: &str,
        initial_path: &str,
        return_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = initial_path.to_string();
        let path_field = cx.new(|cx| {
            let mut field = TextFieldView::new(false, "", cx);
            field.set_content(&initial, cx);
            field
        });
        Self {
            mode,
            offer_previous: false,
            title: title.to_string(),
            confirm_label: confirm_label.to_string(),
            path_field,
            focus: cx.focus_handle(),
            return_focus,
            browse_generation: 0,
            browse_task: None,
        }
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let (files, directories) = match self.mode {
            PickerMode::File => (true, false),
            PickerMode::Directory => (false, true),
        };
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: None,
        });
        self.browse_generation = self.browse_generation.wrapping_add(1);
        let generation = self.browse_generation;
        self.browse_task.take();
        self.browse_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path_str = path.to_string_lossy().into_owned();

            this.update(cx, |modal, cx| {
                if modal.browse_generation != generation {
                    return;
                }
                modal.path_field.update(cx, |field, cx| {
                    field.set_content(&path_str, cx);
                });
            })
            .ok();
        }));
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_browse();
        let path = PathBuf::from(self.path_field.read(cx).value(cx).to_string());
        self.return_focus.focus(window, cx);
        cx.emit(PathConfirmed(path));
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_browse();
        self.return_focus.focus(window, cx);
        cx.emit(PathCancelled);
    }

    fn invalidate_browse(&mut self) {
        self.browse_generation = self.browse_generation.wrapping_add(1);
        self.browse_task = None;
    }
}

// ── Render ────────────────────────────────────────────────────────────────────

impl Render for PathPickerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let title = self.title.clone();
        let confirm_label = self.confirm_label.clone();
        let path_field = self.path_field.clone();

        // Full-screen semi-transparent backdrop rendered last (via deferred) so
        // it sits above all other content.
        deferred(
            div()
                .focus_trap("path-picker-backdrop", &self.focus)
                .key_context("Dialog")
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.colors.overlay)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.cancel(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .id("path-picker-dialog")
                        .w(px(520.0))
                        .bg(rgb(0x313244))
                        .border_1()
                        .border_color(rgb(0x45475a))
                        .rounded(px(6.0))
                        // ── title bar ────────────────────────────────────────
                        .child(
                            div()
                                .px_3()
                                .h(px(36.0))
                                .flex()
                                .items_center()
                                .bg(rgb(0x1e1e2e))
                                .border_b_1()
                                .border_color(rgb(0x45475a))
                                .text_color(rgba(0xcdd6f4ff))
                                .text_sm()
                                .child(title),
                        )
                        // ── path row ──────────────────────────────────────────
                        .child(
                            div()
                                .px_3()
                                .h(px(52.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    // text field takes all but the browse button
                                    div()
                                        .w(px(428.0))
                                        .border_1()
                                        .border_color(rgb(0x45475a))
                                        .rounded(px(4.0))
                                        .child(path_field),
                                )
                                .child(
                                    Button::new("path-picker-browse")
                                        .ghost()
                                        .icon(gpui::assets::IconName::FolderOpen)
                                        .accessibility_label("Browse for a path")
                                        .tooltip("Browse for a path")
                                        .on_click(cx.listener(|this, _, _, cx| this.browse(cx))),
                                ),
                        )
                        // ── footer ────────────────────────────────────────────
                        .child(
                            div()
                                .px_3()
                                .h(px(48.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .border_t_1()
                                .border_color(rgb(0x45475a))
                                .when(self.offer_previous, |row| {
                                    row.child(
                                        Button::new("preview-previous")
                                            .label("Preview previous")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.invalidate_browse();
                                                this.return_focus.focus(window, cx);
                                                cx.emit(PreviousRequested);
                                            })),
                                    )
                                })
                                .child(Button::new("path-picker-cancel").label("Cancel").on_click(
                                    cx.listener(|this, _, window, cx| this.cancel(window, cx)),
                                ))
                                .child(
                                    Button::new("path-picker-confirm")
                                        .label(confirm_label)
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm(window, cx)
                                        })),
                                ),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{click_control, theme::UiTheme};
    use gpui::TestAppContext;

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
        let (_, cx) = cx.add_window_view(|window, cx| {
            picker
                .read(cx)
                .path_field
                .focus_handle(cx)
                .focus(window, cx);
            gpui::base::Root::new(picker.clone(), window, cx)
        });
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
