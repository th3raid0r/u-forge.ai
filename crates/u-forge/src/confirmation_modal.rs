use gpui::component::button::{Button, ButtonVariants};
use gpui::component::{
    WindowExt,
    dialog::{Dialog, DialogEntrance, DialogFooter, DialogId},
};
use gpui::{Context, EventEmitter, FocusHandle, Render, WeakEntity, Window, prelude::*};

#[derive(Clone)]
pub(crate) struct ConfirmationAccepted;
pub(crate) struct ConfirmationAlternative;
#[derive(Clone)]
pub(crate) struct ConfirmationCancelled;

/// Modal confirmation with an owned focus scope and an explicit return target.
///
/// The first rendered frame moves focus into the dialog. Every completion path
/// restores the handle that was active before the dialog opened, before the
/// owner removes this entity from the workspace tree.
pub(crate) struct ConfirmationModal {
    title: String,
    message: String,
    confirm_label: String,
    cancel_label: String,
    alternative_label: Option<String>,
    destructive: bool,
    cancel_only: bool,
    return_focus: FocusHandle,
    pending: bool,
    dialog: Option<DialogId>,
}

impl EventEmitter<ConfirmationAccepted> for ConfirmationModal {}
impl EventEmitter<ConfirmationAlternative> for ConfirmationModal {}
impl EventEmitter<ConfirmationCancelled> for ConfirmationModal {}

impl ConfirmationModal {
    pub(crate) fn new(
        title: String,
        message: String,
        confirm_label: String,
        return_focus: FocusHandle,
    ) -> Self {
        Self {
            title,
            message,
            confirm_label,
            cancel_label: "Cancel".to_string(),
            alternative_label: None,
            destructive: true,
            cancel_only: false,
            return_focus,
            pending: true,
            dialog: None,
        }
    }

    pub(crate) fn with_alternative(mut self, label: impl Into<String>) -> Self {
        self.alternative_label = Some(label.into());
        self
    }

    pub(crate) fn with_cancel_label(mut self, label: impl Into<String>) -> Self {
        self.cancel_label = label.into();
        self
    }

    pub(crate) fn cancel_only(mut self) -> Self {
        self.cancel_only = true;
        self
    }

    pub(crate) fn non_destructive(mut self) -> Self {
        self.destructive = false;
        self
    }

    fn finish<E: 'static>(&mut self, event: E, window: &mut Window, cx: &mut Context<Self>)
    where
        Self: EventEmitter<E>,
    {
        let Some(id) = self.dialog.take() else { return };
        window.close_dialog_by_id(id, cx);
        self.return_focus.focus(window, cx);
        cx.emit(event);
    }

    fn build(&self, dialog: Dialog, owner: WeakEntity<Self>) -> Dialog {
        let cancel = owner.clone();
        let mut footer = DialogFooter::new().child(
            Button::new("confirmation-cancel")
                .label(self.cancel_label.clone())
                .on_click(move |_, window, cx| {
                    cancel
                        .update(cx, |this, cx| {
                            this.finish(ConfirmationCancelled, window, cx)
                        })
                        .ok();
                }),
        );
        if let Some(label) = self.alternative_label.clone() {
            let alternative = owner.clone();
            footer = footer.child(
                Button::new("confirmation-alternative")
                    .label(label)
                    .danger()
                    .on_click(move |_, window, cx| {
                        alternative
                            .update(cx, |this, cx| {
                                this.finish(ConfirmationAlternative, window, cx)
                            })
                            .ok();
                    }),
            );
        }
        if !self.cancel_only {
            let accept = owner.clone();
            footer = footer.child(
                Button::new("confirmation-accept")
                    .label(self.confirm_label.clone())
                    .map(|button| {
                        if self.destructive {
                            button.danger()
                        } else {
                            button.primary()
                        }
                    })
                    .on_click(move |_, window, cx| {
                        accept
                            .update(cx, |this, cx| this.finish(ConfirmationAccepted, window, cx))
                            .ok();
                    }),
            );
        }
        dialog
            .title(self.title.clone())
            .child(self.message.clone())
            .footer(footer)
            .centered()
            .entrance(DialogEntrance::None)
            .close_button(false)
            // Bare Enter must never authorize a destructive operation. Only
            // activating an explicit footer button can emit its typed outcome.
            .on_ok(|_, _, cx| {
                // Base's dialog Confirm binding otherwise consumes Enter
                // before the focused Button receives its key-down/up pair.
                cx.propagate();
                false
            })
            .on_cancel(move |_, window, cx| {
                owner
                    .update(cx, |this, cx| {
                        this.finish(ConfirmationCancelled, window, cx)
                    })
                    .ok();
                false // finish already closed this specific dialog
            })
    }
}

impl Render for ConfirmationModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.pending) {
            let owner = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                owner
                    .update(cx, |this, cx| {
                        let owner = cx.weak_entity();
                        this.dialog = Some(window.open_dialog(cx, move |dialog, _, cx| {
                            if let Some(modal) = owner.upgrade() {
                                modal.read(cx).build(dialog, owner.clone())
                            } else {
                                dialog
                            }
                        }));
                        cx.on_release_in(window, |modal, window, cx| {
                            if let Some(id) = modal.dialog.take() {
                                window.close_dialog_by_id(id, cx);
                            }
                        })
                        .detach();
                    })
                    .ok();
            });
        }
        gpui::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::UiTheme;
    use gpui::{AppContext, TestAppContext};

    #[gpui::test]
    fn confirmation_claims_focus_and_escape_restores_the_caller(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let modal = cx.new(|cx| {
            let return_focus = cx.focus_handle();
            ConfirmationModal::new(
                "Confirm".into(),
                "Continue?".into(),
                "Continue".into(),
                return_focus,
            )
        });

        let mut cancelled = cx.events::<ConfirmationCancelled, _>(&modal);
        let mut accepted = cx.events::<ConfirmationAccepted, _>(&modal);
        let (_, cx) = cx.add_window_view(|window, cx| {
            modal.read(cx).return_focus.clone().focus(window, cx);
            gpui::base::Root::new(modal.clone(), window, cx)
        });
        cx.update(|window, _app| window.refresh());
        cx.run_until_parked();
        let cancel = cx.update(|window, cx| window.focused(cx).unwrap());

        cx.simulate_keystrokes("tab");
        let first = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, _| {
            assert!(!first.is_focused(window));
            assert!(cancel.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, _| assert!(first.is_focused(window)));
        cx.simulate_keystrokes("escape");
        assert!(cancelled.try_recv().is_ok());
        assert!(cancelled.try_recv().is_err());
        assert!(accepted.try_recv().is_err());
        cx.update(|window, app| assert!(modal.read(app).return_focus.is_focused(window)));
    }
}
