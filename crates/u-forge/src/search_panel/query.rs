//! Search owns submission and presentation; Base owns all text interaction.
use std::rc::Rc;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Pixels, Point, SharedString, Subscription,
    Window, anchored, deferred, div, prelude::*, px,
};
use gpui_base::input::{self, Input, InputEditorStyle, InputEvent, InputState};

use super::SearchPanel;
use crate::ui::{
    components::{ContextMenu, MenuItem},
    theme::UiTheme,
};

#[cfg(test)]
mod tests;

pub(super) struct QueryField {
    state: Entity<InputState>,
    _events: Subscription,
    menu: Option<(Point<Pixels>, FocusHandle)>,
}

impl QueryField {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SearchPanel>) -> Self {
        let panel = cx.weak_entity();
        let state = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Search nodes...");
            state.on_context_menu(Rc::new(move |_, _, position, window, cx| {
                panel
                    .update(cx, |panel, cx| {
                        if let Some(field) = &mut panel.query_field {
                            let focus = cx.focus_handle();
                            focus.focus(window, cx);
                            field.menu = Some((position, focus));
                            cx.notify();
                        }
                    })
                    .ok();
            }));
            state
        });
        let events = cx.subscribe(&state, |panel, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => panel.do_search(cx),
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
            InputEvent::Change => {}
        });
        Self {
            state,
            _events: events,
            menu: None,
        }
    }

    pub(super) fn value(&self, cx: &App) -> SharedString {
        self.state.read(cx).value()
    }

    #[cfg(test)]
    pub(super) fn set_value(&self, value: &str, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |input, cx| {
            input.set_value(value.to_owned(), window, cx)
        });
    }

    fn dismiss(panel: &mut SearchPanel, cx: &mut Context<SearchPanel>) {
        if let Some(field) = &mut panel.query_field {
            field.menu = None;
            cx.notify();
        }
    }

    pub(super) fn render(
        &self,
        window: &mut Window,
        cx: &mut Context<SearchPanel>,
    ) -> impl IntoElement + use<> {
        let theme = *UiTheme::get(cx);
        let colors = theme.colors;
        let focus = self.state.focus_handle(cx);
        self.state.update(cx, |input, _| {
            input.set_editor_style(InputEditorStyle {
                foreground: colors.text.into(),
                muted_foreground: colors.text_disabled.into(),
                caret: colors.text.into(),
                selection: colors.selected.into(),
                background: colors.elevated_surface.into(),
                ..Default::default()
            })
        });
        div()
            .id("search-query")
            .w_full()
            .h(theme.metrics.control_height)
            .flex()
            .items_center()
            .px(px(theme.metrics.space_3))
            .bg(colors.elevated_surface)
            .rounded(px(4.))
            .border_1()
            .border_color(if focus.is_focused(window) {
                colors.accent
            } else {
                colors.border
            })
            .font_family(".SystemUIMonospacedFont")
            .text_size(theme.typography.body)
            .text_color(colors.text)
            .on_mouse_down(gpui::MouseButton::Left, {
                let focus = focus.clone();
                move |_, window, cx| focus.focus(window, cx)
            })
            .child(Input::new(&self.state))
            .when_some(self.menu.clone(), |field, (position, menu_focus)| {
                let mut body = div()
                    .debug_selector(|| "search-edit-actions".into())
                    .w(px(120.));
                for (label, action) in [
                    ("Copy", Box::new(input::Copy) as Box<dyn gpui::Action>),
                    ("Paste", Box::new(input::Paste)),
                ] {
                    let panel = cx.weak_entity();
                    let target = focus.clone();
                    body =
                        body.child(MenuItem::new(label, label).on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            panel.update(cx, Self::dismiss).ok();
                            target.focus(window, cx);
                            target.dispatch_action(action.as_ref(), window, cx);
                        }));
                }
                let panel = cx.weak_entity();
                field.child(deferred(
                    anchored().position(position).child(
                        ContextMenu::new("search-edit-menu", body)
                            .focus_handle(menu_focus)
                            .return_focus(focus)
                            .on_dismiss(move |_, cx| {
                                panel.update(cx, Self::dismiss).ok();
                            }),
                    ),
                ))
            })
    }
}
