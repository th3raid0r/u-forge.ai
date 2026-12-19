//! Select owns search, cursor, focus and dismissal. Only confirmed typed
//! values cross into the draft; titles are never parsed back into keys.
use super::*;
use gpui::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui::{AnyElement, DismissEvent, SharedString};

#[derive(Clone, PartialEq)]
pub(super) struct Choice<T> {
    pub value: T,
    pub title: String,
    pub search: String,
}

impl<T: Clone + PartialEq> SelectItem for Choice<T> {
    type Value = T;
    fn title(&self) -> SharedString {
        self.title.clone().into()
    }
    fn render(&self, _: &mut Window, _: &mut gpui::App) -> impl IntoElement {
        let title = self.title();
        gpui::div()
            .id("choice-title")
            .tooltip(move |window, cx| {
                gpui::component::tooltip::Tooltip::new(title.clone()).build(window, cx)
            })
            .w_full()
            .min_w_0()
            .truncate()
            .child(self.title())
    }
    fn value(&self) -> &T {
        &self.value
    }
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {}", self.title, self.search).to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

pub(super) struct Picker<T: Clone + PartialEq + 'static> {
    state: Entity<SelectState<SearchableVec<Choice<T>>>>,
    trigger: FocusHandle,
    choices: Vec<Choice<T>>,
    _events: [Subscription; 2],
}

impl<T: Clone + PartialEq + 'static> Picker<T> {
    pub fn render(
        slot: &mut Option<Self>,
        label: &str,
        choices: Vec<Choice<T>>,
        selected: Option<&T>,
        window: &mut Window,
        cx: &mut Context<NodeEditorPanel>,
        confirm: impl Fn(
            &mut NodeEditorPanel,
            T,
            FocusHandle,
            &mut Window,
            &mut Context<NodeEditorPanel>,
        ) + 'static,
    ) -> AnyElement {
        let picker = slot.get_or_insert_with(|| {
            let state = cx.new(|cx| {
                SelectState::new(SearchableVec::<Choice<T>>::new(vec![]), None, window, cx)
                    .searchable(true)
            });
            let trigger = state.focus_handle(cx);
            let focus = trigger.clone();
            let choose = cx.subscribe_in(&state, window, move |panel, _, event, window, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    confirm(panel, value.clone(), focus.clone(), window, cx);
                    cx.notify();
                }
            });
            let dismiss = cx.subscribe(&state, |_, _, _: &DismissEvent, cx| cx.notify());
            Self {
                state,
                trigger,
                choices: vec![],
                _events: [choose, dismiss],
            }
        });
        // As for ID fields, never reorder the open menu under the cursor.
        if picker.trigger == picker.state.focus_handle(cx) {
            if picker.choices != choices {
                picker.choices = choices;
                picker.state.update(cx, |s, cx| {
                    s.set_items(SearchableVec::new(picker.choices.clone()), window, cx)
                });
            }
            let selected = selected.filter(|v| picker.choices.iter().any(|c| &c.value == *v));
            if picker.state.read(cx).selected_value() != selected {
                picker.state.update(cx, |s, cx| match selected {
                    Some(v) => s.set_selected_value(v, window, cx),
                    None => s.set_selected_index(None, window, cx),
                });
            }
        }
        Select::new(&picker.state)
            .small()
            .menu_width((window.viewport_size().width - gpui::px(20.)).min(gpui::px(480.)))
            .accessibility_label(label.to_owned())
            .placeholder(label.to_owned())
            .w_full()
            .min_w_0()
            .into_any_element()
    }
}
