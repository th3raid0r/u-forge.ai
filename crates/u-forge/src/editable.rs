//! Retain Base editors across panel/tab switches. Only presentation and application
//! events live here; Base owns the document, selection, input handler and layout.
use crate::ui::{
    components::{ContextMenu, MenuItem},
    theme::UiTheme,
};
use gpui::base::input::{
    self, Input, InputBaseState, InputEditorStyle, InputEvent, InputModeKind, InputState, Textarea,
    TextareaState,
};
use gpui::{
    App, Context, Entity, EntityInputHandler, FocusHandle, Focusable, Pixels, Point, SharedString,
    Subscription, Window, anchored, deferred, div, prelude::*, px,
};
use std::rc::Rc;
#[cfg(test)]
mod tests;
use gpui::EventEmitter;

#[derive(Clone)]
pub(crate) struct TextChanged(pub(crate) String);
#[derive(Clone)]
pub(crate) struct TextSubmit;
#[derive(Clone)]
pub(crate) struct TextArrowKey(pub(crate) bool);
impl EventEmitter<TextChanged> for TextFieldView {}
impl EventEmitter<TextSubmit> for TextFieldView {}
impl EventEmitter<TextArrowKey> for TextFieldView {}

enum Editor {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

pub(crate) struct TextFieldView {
    multiline: bool,
    placeholder: SharedString,
    pub(crate) submit_on_enter: bool,
    pub(crate) picker: bool,
    // Panels and their drafts can be created without a window. Only stage
    // silent assignments until the next mount; never mirror edits here.
    pending: Option<SharedString>,
    editor: Option<Editor>,
    focus: FocusHandle,
    events: Option<Subscription>,
    menu: Option<(Point<Pixels>, FocusHandle)>,
}

impl Focusable for TextFieldView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextFieldView {
    pub(crate) fn new(multiline: bool, placeholder: &str, cx: &mut Context<Self>) -> Self {
        Self {
            multiline,
            placeholder: placeholder.to_owned().into(),
            submit_on_enter: false,
            picker: false,
            pending: None,
            editor: None,
            focus: cx.focus_handle(),
            events: None,
            menu: None,
        }
    }

    pub(crate) fn value(&self, cx: &App) -> SharedString {
        self.pending.clone().unwrap_or_else(|| match &self.editor {
            Some(Editor::Line(s)) => s.read(cx).value(),
            Some(Editor::Area(s)) => s.read(cx).value(),
            None => SharedString::default(),
        })
    }

    pub(crate) fn selected_text(&self, cx: &App) -> String {
        match &self.editor {
            Some(Editor::Area(s)) if self.pending.is_none() => {
                s.read(cx).selected_value().to_string()
            }
            Some(Editor::Line(s)) if self.pending.is_none() => {
                s.read(cx).selected_value().to_string()
            }
            _ => String::new(),
        }
    }

    pub(crate) fn set_content(&mut self, value: &str, cx: &mut Context<Self>) {
        self.pending = Some(value.to_owned().into());
        cx.notify();
    }

    fn attach<M: InputModeKind>(
        &mut self,
        state: &Entity<InputBaseState<M>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let requested = self.focus.is_focused(window);
        self.focus = state.focus_handle(cx);
        if requested {
            self.focus.focus(window, cx);
        }
        let field = cx.weak_entity();
        state.update(cx, |s, _| {
            s.on_context_menu(Rc::new(move |_, _, position, window, cx| {
                field
                    .update(cx, |field, cx| {
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);
                        field.menu = Some((position, focus));
                        cx.notify();
                    })
                    .ok();
            }))
        });
        self.events = Some(cx.subscribe(
            state,
            |field, state, event: &InputEvent, cx| match event {
                InputEvent::Change if field.pending.is_none() => {
                    cx.emit(TextChanged(state.read(cx).value().to_string()))
                }
                InputEvent::PressEnter { shift, secondary }
                    if field.pending.is_none()
                        && (!field.multiline
                            || *secondary
                            || (field.submit_on_enter && !shift)) =>
                {
                    cx.emit(TextSubmit)
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            },
        ));
    }

    fn mount(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &Editor {
        if self.editor.is_none() {
            self.editor = Some(if self.multiline {
                let s = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, 5)
                        .placeholder(self.placeholder.clone())
                        .submit_on_enter(self.submit_on_enter)
                });
                self.attach(&s, window, cx);
                Editor::Area(s)
            } else {
                let s =
                    cx.new(|cx| InputState::new(window, cx).placeholder(self.placeholder.clone()));
                self.attach(&s, window, cx);
                Editor::Line(s)
            });
        }
        let editor = self.editor.as_ref().unwrap();
        if let Some(value) = self.pending.take() {
            match editor {
                Editor::Line(s) => s.update(cx, |s, cx| s.set_value(value, window, cx)),
                Editor::Area(s) => s.update(cx, |s, cx| s.set_value(value, window, cx)),
            }
        }
        editor
    }

    pub(crate) fn set_submit_on_enter(&mut self, submit: bool, cx: &mut Context<Self>) {
        self.submit_on_enter = submit;
        if let Some(Editor::Area(s)) = &self.editor {
            s.update(cx, |s, cx| s.set_submit_on_enter(submit, cx));
        }
        cx.notify();
    }

    pub(crate) fn insert_at_cursor(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.mount(window, cx) {
            Editor::Line(s) => {
                s.update(cx, |s, cx| s.replace_text_in_range(None, text, window, cx))
            }
            Editor::Area(s) => {
                s.update(cx, |s, cx| s.replace_text_in_range(None, text, window, cx))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn line(&self) -> Entity<InputState> {
        let Some(Editor::Line(state)) = &self.editor else {
            panic!("expected mounted input")
        };
        state.clone()
    }

    #[cfg(test)]
    pub(crate) fn area(&self) -> Entity<TextareaState> {
        let Some(Editor::Area(state)) = &self.editor else {
            panic!("expected mounted textarea")
        };
        state.clone()
    }

    pub(crate) fn is_composing(&self, cx: &App) -> bool {
        match &self.editor {
            Some(Editor::Line(s)) => s.read(cx).is_composing(),
            Some(Editor::Area(s)) => s.read(cx).is_composing(),
            None => false,
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }
}

impl Render for TextFieldView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let colors = theme.colors;
        let style = InputEditorStyle {
            foreground: colors.text.into(),
            muted_foreground: colors.text_disabled.into(),
            caret: colors.text.into(),
            selection: colors.selected.into(),
            background: colors.elevated_surface.into(),
            ..Default::default()
        };
        let editor = match self.mount(window, cx) {
            Editor::Line(s) => {
                s.update(cx, |s, _| s.set_editor_style(style));
                Input::new(s).into_any_element()
            }
            Editor::Area(s) => {
                s.update(cx, |s, _| s.set_editor_style(style));
                Textarea::new(s).into_any_element()
            }
        };
        let focus = self.focus.clone();
        div()
            .id(("field", cx.entity_id()))
            .debug_selector(|| "editable-field".into())
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            // Base's row limit already bounds growth. A pixel cap can
            // clip the last line before the editor starts scrolling.
            .min_h(theme.metrics.control_height)
            .when(self.multiline, |el| el.py(px(4.)))
            .overflow_hidden()
            .px(px(6.))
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
            // Base opens its menu on mouse-up. Do not also open a parent
            // menu (notably ChatPanel's surrounding input area) on press.
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .when(self.picker, |el| {
                el.capture_action(cx.listener(|_, _: &input::MoveUp, _, cx| {
                    cx.stop_propagation();
                    cx.emit(TextArrowKey(false));
                }))
                .capture_action(cx.listener(|_, _: &input::MoveDown, _, cx| {
                    cx.stop_propagation();
                    cx.emit(TextArrowKey(true));
                }))
            })
            // A platform may dispatch Enter before committing marked text.
            // Do not turn preedit into a newline or a form submission.
            .capture_action(cx.listener(|field, _: &input::Enter, _, cx| {
                if field.is_composing(cx) || field.pending.is_some() {
                    cx.stop_propagation();
                }
            }))
            // Base propagates submit actions (base/state.rs::enter). Consume
            // them here so the platform fallback cannot insert a second LF.
            .on_action(|_: &input::Enter, _, cx| cx.stop_propagation())
            .child(editor)
            .when_some(self.menu.clone(), |field, (position, menu_focus)| {
                let mut body = div()
                    .debug_selector(|| "field-edit-actions".into())
                    .w(px(120.));
                for (label, action) in [
                    ("Copy", Box::new(input::Copy) as Box<dyn gpui::Action>),
                    ("Paste", Box::new(input::Paste)),
                ] {
                    let field = cx.weak_entity();
                    let target = focus.clone();
                    body =
                        body.child(MenuItem::new(label, label).on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            field.update(cx, Self::dismiss).ok();
                            target.focus(window, cx);
                            target.dispatch_action(action.as_ref(), window, cx);
                        }));
                }
                let owner = cx.weak_entity();
                field.child(deferred(
                    anchored().position(position).child(
                        ContextMenu::new("field-edit-menu", body)
                            .focus_handle(menu_focus)
                            .return_focus(focus)
                            .on_dismiss(move |_, cx| {
                                owner.update(cx, Self::dismiss).ok();
                            }),
                    ),
                ))
            })
    }
}
