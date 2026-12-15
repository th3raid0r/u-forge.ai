//! Keep a Component popup alive at a window-coordinate invocation point.
use crate::actions::{
    ActionTone, ContextActionId, ContextActionState, ContextScope, context_descriptors,
};
use gpui::component::menu::{PopupMenu, PopupMenuItem};
use gpui::{
    Context, DismissEvent, Entity, FocusHandle, Focusable, Pixels, Point, Subscription, Window,
    anchored, deferred, div, prelude::*,
};

pub(crate) fn context_items(
    mut menu: PopupMenu,
    scope: ContextScope,
    state: ContextActionState,
    pinned: bool,
    run: impl Fn(ContextActionId, &mut gpui::App) + Clone + 'static,
) -> PopupMenu {
    let mut section = None;
    for descriptor in context_descriptors(scope) {
        if section.is_some_and(|prev| prev != descriptor.section) {
            menu = menu.separator();
        }
        section = Some(descriptor.section);
        let label = descriptor
            .alternate_label
            .filter(|_| pinned)
            .unwrap_or(descriptor.label);
        let run = run.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .disabled(!descriptor.is_enabled(&state))
                .when(descriptor.tone == ActionTone::Danger, |item| item.danger())
                .on_click(move |_, _, cx| run(descriptor.id, cx)),
        );
    }
    menu
}

pub(crate) struct Popup {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
    _blur: Subscription,
}

impl Popup {
    pub(crate) fn open<T: 'static>(
        position: Point<Pixels>,
        target: FocusHandle,
        window: &mut Window,
        cx: &mut Context<T>,
        slot: fn(&mut T) -> &mut Option<Self>,
        build: impl FnOnce(PopupMenu) -> PopupMenu,
    ) -> Self {
        let menu = PopupMenu::build(window, cx, |menu, _, _| build(menu.action_context(target)));
        let dismiss = cx.subscribe(&menu, move |owner, _, _: &DismissEvent, cx| {
            *slot(owner) = None;
            cx.notify();
        });
        let focus = menu.focus_handle(cx);
        // Tab, F6 or another command can transfer focus without a pointer press.
        let blur = cx.on_blur(&focus, window, move |owner, _, cx| {
            *slot(owner) = None;
            cx.notify();
        });
        focus.focus(window, cx);
        cx.notify();
        Self {
            menu,
            position,
            _dismiss: dismiss,
            _blur: blur,
        }
    }

    pub(crate) fn layer(&self, window: &Window) -> impl IntoElement + use<> {
        // An outside press dismisses via PopupMenu, but must not also activate
        // the underlying control (including other right-click handlers).
        deferred(
            anchored().position(Point::default()).child(
                div()
                    .w(window.viewport_size().width)
                    .h(window.viewport_size().height)
                    .occlude()
                    .child(
                        anchored().position(self.position).child(
                            div()
                                .debug_selector(|| "command-popup".into())
                                .child(self.menu.clone()),
                        ),
                    ),
            ),
        )
        .with_priority(gpui::base::POPUP_PRIORITY)
    }
}
