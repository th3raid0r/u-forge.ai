//! Keep a Component popup alive at a window-coordinate invocation point.
use gpui::component::menu::PopupMenu;
use gpui::{
    Context, DismissEvent, Entity, FocusHandle, Focusable, Pixels, Point, Subscription, Window,
    anchored, deferred, div, prelude::*,
};

pub(crate) struct Popup {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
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
        menu.focus_handle(cx).focus(window, cx);
        cx.notify();
        Self {
            menu,
            position,
            _dismiss: dismiss,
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
