//! Bridge windowless form requests to Component Root without retaining the form.
use gpui::component::{
    WindowExt,
    dialog::{Dialog, DialogEntrance, DialogId},
};
use gpui::{Context, Window};

#[derive(Default)]
pub(crate) struct FormDialog {
    mounted: bool,
    id: Option<DialogId>,
    #[cfg(test)]
    pub scope: Option<gpui::FocusHandle>,
}

impl FormDialog {
    pub fn mount<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<T>,
        shell: fn(&mut T) -> &mut Self,
        build: fn(&mut T, Dialog, &mut Window, &mut Context<T>) -> Dialog,
        cancel: fn(&mut T, &mut Window, &mut Context<T>),
    ) {
        if std::mem::replace(&mut self.mounted, true) {
            return;
        }
        let owner = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |form, cx| {
                    let owner = cx.weak_entity();
                    let id = window.open_dialog(cx, move |dialog, window, cx| {
                        let Some(form) = owner.upgrade() else {
                            return dialog;
                        };
                        form.update(cx, |form, cx| {
                            let dismiss =
                                cx.listener(move |form, _, window, cx| cancel(form, window, cx));
                            let dialog = dialog
                                .centered()
                                .entrance(DialogEntrance::None)
                                .overlay_closable(false)
                                // Let focused Buttons handle Enter, never implicitly submit a field.
                                .on_ok(|_, _, cx| {
                                    cx.propagate();
                                    false
                                })
                                .on_cancel(move |event, window, cx| {
                                    dismiss(event, window, cx);
                                    false // the form closes its own ID
                                });
                            build(form, dialog, window, cx)
                        })
                    });
                    shell(form).id = Some(id);
                    #[cfg(test)]
                    {
                        shell(form).scope = window.focused(cx);
                    }
                    // Successful async creation can remove the owner without a UI dismissal.
                    cx.on_release_in(window, move |form, window, cx| {
                        shell(form).close(window, cx);
                    })
                    .detach();
                })
                .ok();
        });
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut gpui::App) -> bool {
        let Some(id) = self.id.take() else {
            return false;
        };
        window.close_dialog_by_id(id, cx);
        true
    }
}
