//! Retain Base editors across panel/tab switches. Only presentation and application
//! events live here; Base owns the document, selection, input handler and layout.
use crate::ui::{popup::Popup, theme::UiTheme};
use gpui::base::input::{
    self, InputBaseState, InputEvent, InputModeKind, InputState, TextareaState,
};
use gpui::component::input::{Input, Textarea};
use gpui::{
    App, Context, Entity, EntityInputHandler, FocusHandle, Focusable, SharedString, Subscription,
    Window, div, prelude::*,
};
#[cfg(test)]
mod tests;
use gpui::EventEmitter;

#[derive(Clone)]
pub(crate) struct TextChanged(pub(crate) String);
#[derive(Clone)]
pub(crate) struct TextSubmit;
impl EventEmitter<TextChanged> for TextFieldView {}
impl EventEmitter<TextSubmit> for TextFieldView {}

enum Editor {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

pub(crate) struct TextFieldView {
    multiline: bool,
    textarea_rows: (usize, usize),
    placeholder: SharedString,
    pub(crate) submit_on_enter: bool,
    // Panels and their drafts can be created without a window. Only stage
    // silent assignments until the next mount; never mirror edits here.
    pending: Option<SharedString>,
    reveal_end_on_load: bool,
    editor: Option<Editor>,
    focus: FocusHandle,
    events: Option<Subscription>,
    menu: Option<Popup>,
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
            textarea_rows: (1, 5),
            placeholder: placeholder.to_owned().into(),
            submit_on_enter: false,
            pending: None,
            reveal_end_on_load: false,
            editor: None,
            focus: cx.focus_handle(),
            events: None,
            menu: None,
        }
    }

    pub(crate) fn with_rows(mut self, min: usize, max: usize) -> Self {
        self.textarea_rows = (min, max);
        self
    }

    pub(crate) fn new_path(path: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(false, "", cx);
        field.reveal_end_on_load = true;
        field.set_content(path, cx);
        field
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
        // One in-window popup, not a second native menu over it.
        state.update(cx, |s, _| s.set_context_menu_enabled(false));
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
                        .auto_grow(self.textarea_rows.0, self.textarea_rows.1)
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
                Editor::Line(s) => s.update(cx, |s, cx| {
                    s.set_value(value, window, cx);
                    if self.reveal_end_on_load {
                        // Base clamps after layout. Show the filename, not the common prefix.
                        s.set_scroll_offset(gpui::point(gpui::Pixels::MIN, gpui::px(0.)), cx);
                    }
                }),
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
}

impl Render for TextFieldView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let editor = match self.mount(window, cx) {
            Editor::Line(s) => Input::new(s)
                .text_size(theme.typography.body)
                .min_h(theme.metrics.control_height)
                .into_any_element(),
            Editor::Area(s) => Textarea::new(s)
                .text_size(theme.typography.body)
                .into_any_element(),
        };
        div()
            .id(("field", cx.entity_id()))
            .debug_selector(|| "editable-field".into())
            .w_full()
            .min_w_0()
            // A release can reach this field after its press dismissed another popup.
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|field, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    field.menu = Some(Popup::open(
                        event.position,
                        field.focus.clone(),
                        window,
                        cx,
                        |field| &mut field.menu,
                        |menu| {
                            menu.accessibility_label("Edit")
                                .menu("Copy", Box::new(input::Copy))
                                .menu("Paste", Box::new(input::Paste))
                        },
                    ));
                }),
            )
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
            .when_some(self.menu.as_ref(), |field, menu| {
                field.child(menu.layer(window))
            })
    }
}
