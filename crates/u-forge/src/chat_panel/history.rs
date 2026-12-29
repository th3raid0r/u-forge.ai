//! Chat session persistence and active-history list transitions.

use super::*;

impl ChatPanel {
    // ── Chat history methods ────────────────────────────────────────────────

    /// Title for the current session (for the header dropdown button).
    pub(super) fn session_title(&self) -> String {
        if let Some(sid) = &self.current_session_id {
            self.session_list
                .iter()
                .find(|s| s.id == *sid)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "Assistant".to_string())
        } else {
            "New Chat".to_string()
        }
    }

    /// Save the current messages to the active session (creating one if needed).
    pub(super) fn save_current_session(&mut self, cx: &mut App) -> bool {
        let store = match &self.history_store {
            Some(s) => s.clone(),
            None => return false,
        };

        // Derive a title from the first user message.
        let title = self
            .messages
            .iter()
            .find_map(|h| {
                let m = h.read(cx);
                if m.role.starts_turn() {
                    Some(m.text().to_string())
                } else {
                    None
                }
            })
            .map(|t| {
                let t = t.trim();
                if t.len() > 60 {
                    format!("{}…", &t[..t.floor_char_boundary(60)])
                } else {
                    t.to_string()
                }
            })
            .unwrap_or_else(|| "New Chat".to_string());

        // Ensure we have a session ID.
        let session_id = match &self.current_session_id {
            Some(id) => id.clone(),
            None => match self
                .workspace
                .as_ref()
                .map(|(graph, _)| graph.world_id())
                .transpose()
                .and_then(|origin| store.create_session(&title, origin))
            {
                Ok(id) => {
                    self.current_session_id = Some(id.clone());
                    id
                }
                Err(e) => {
                    eprintln!("Failed to create chat session: {e}");
                    return false;
                }
            },
        };

        if let Err(error) = Self::commit_legacy_pins(&store, &self.messages, cx) {
            tracing::warn!(%error, "Could not retain legacy citations before saving chat");
            return false;
        }
        let stored: Vec<StoredChatMessage> = self
            .messages
            .iter()
            .map(|h| h.read(cx).to_stored())
            .collect();
        if let Err(e) = store.save_session(&session_id, &title, &stored) {
            eprintln!("Failed to save chat session: {e}");
            return false;
        }

        self.clear_reopen_notice();
        // Refresh the cached session list.
        self.session_list = store.list_sessions().unwrap_or_default();
        self.history_list_state.reset(self.session_list.len());
        true
    }

    /// Start a new empty chat session.
    ///
    /// No-op while streaming: swapping `self.messages` mid-stream would cause
    /// in-flight `TextDelta` / `ReasoningDelta` events to append to the new
    /// session and terminal run cleanup to save the polluted list under the
    /// wrong session_id. The Send button is already gated on `streaming`.
    pub(super) fn new_session(&mut self, cx: &mut Context<Self>) {
        if self.controls_locked() {
            tracing::debug!("new_session suppressed: Assistant is busy");
            return;
        }
        // Save current session before switching.
        if !self.messages.is_empty() {
            self.save_current_session(cx);
        }

        self.messages.clear();
        self.current_session_id = None;
        self.history_dropdown_open = false;
        self.toolbar_menu = None;
        self.reset_transcript(cx);
        cx.notify();
    }

    /// Switch to an existing session by ID.
    ///
    /// No-op while streaming — see `new_session` for the race it prevents.
    pub(super) fn load_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.controls_locked() {
            tracing::debug!(%session_id, "load_session suppressed: Assistant is busy");
            return;
        }
        // Save current session before switching.
        if !self.messages.is_empty() {
            self.save_current_session(cx);
        }

        let store = match &self.history_store {
            Some(s) => s.clone(),
            None => return,
        };

        let Some(session) = self.session_list.iter().find(|s| s.id == session_id) else {
            return;
        };
        let graph = self.workspace.as_ref().map(|(graph, _)| graph.as_ref());
        match Self::restore_messages(&store, session, graph, cx) {
            Ok(msgs) => {
                self.messages = msgs;
                self.current_session_id = Some(session_id.to_string());
                self.history_dropdown_open = false;
                self.reset_transcript(cx);
                cx.notify();
            }
            Err(e) => {
                eprintln!("Failed to load chat session: {e}");
            }
        }
    }

    /// Generated rows after this prompt, or around this response fragment.
    /// Tool calls, reasoning and reports can all exist without a final answer.
    pub(super) fn response_range(&self, ix: usize, cx: &App) -> std::ops::Range<usize> {
        let starts_turn = |m: &Entity<ChatMessageView>| m.read(cx).role.starts_turn();
        let start = self.messages[..=ix]
            .iter()
            .rposition(starts_turn)
            .map_or(0, |i| i + 1);
        let end = self.messages[start..]
            .iter()
            .position(starts_turn)
            .map_or(self.messages.len(), |i| start + i);
        start..end
    }

    /// Delete one response or the trailing prompt.
    ///
    /// No-op while streaming — the last message during streaming is the
    /// in-flight assistant response; allowing delete mid-stream would race
    /// with `append_text`. The button is also not rendered when streaming.
    pub(super) fn delete_message_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.streaming {
            tracing::debug!(ix, "delete_message_at suppressed: stream in progress");
            return;
        }
        let Some(message) = self.messages.get(ix) else {
            return;
        };
        let range = if message.read(cx).role.starts_turn() {
            if ix + 1 != self.messages.len() {
                return;
            }
            ix..ix + 1
        } else {
            self.response_range(ix, cx)
        };
        self.messages.drain(range.clone());
        self.transcript
            .update(cx, |state, cx| state.splice(range, 0, cx));
        self.save_current_session(cx);
        cx.notify();
    }

    /// Delete a session from history. If it's the current session, clear the chat.
    ///
    /// Deleting the **active** session while streaming is suppressed (it would
    /// clear `self.messages` out from under the in-flight stream). Deleting a
    /// different session is always safe.
    pub(super) fn delete_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.streaming && self.current_session_id.as_deref() == Some(session_id) {
            tracing::debug!(%session_id, "delete_session suppressed: active session is streaming");
            return;
        }
        let store = match &self.history_store {
            Some(s) => s.clone(),
            None => return,
        };

        if let Err(e) = store.delete_session(session_id) {
            eprintln!("Failed to delete chat session: {e}");
            return;
        }

        // If we just deleted the active session, clear the chat.
        if self.current_session_id.as_deref() == Some(session_id) {
            self.messages.clear();
            self.current_session_id = None;
            self.reset_transcript(cx);
        }

        // Refresh the cached session list.
        self.session_list = store.list_sessions().unwrap_or_default();
        self.history_list_state.reset(self.session_list.len());
        cx.notify();
    }
}
