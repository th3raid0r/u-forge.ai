//! Access the live Assistant through its owning workspace, not a second test panel.
use super::{ChatMessageRole, ChatRunEvent};
use crate::{AppView, GraphOnlyDriver};
use gpui::{App, Entity, base::text::TextViewState};

impl GraphOnlyDriver {
    pub fn stream_delta(view: &Entity<AppView>, delta: &str, cx: &mut App) {
        let panel = view.read(cx).chat_panel.clone();
        panel.update(cx, |panel, cx| {
            if panel.messages.is_empty() {
                panel.push_text_message(ChatMessageRole::User, "Describe Moonrise.".into(), cx);
                panel.run_reducer.begin();
            }
            panel.apply_run_event(ChatRunEvent::TextDelta(delta.into()), cx);
        });
    }

    pub fn stream_scroll_top(view: &Entity<AppView>, cx: &App) -> gpui::ListOffset {
        view.read(cx)
            .chat_panel
            .read(cx)
            .transcript
            .read(cx)
            .logical_scroll_top()
    }

    pub fn streaming_document(view: &Entity<AppView>, cx: &App) -> Option<Entity<TextViewState>> {
        let panel = view.read(cx).chat_panel.read(cx);
        panel.streaming_assistant.as_ref()?.read(cx).document()
    }
}
