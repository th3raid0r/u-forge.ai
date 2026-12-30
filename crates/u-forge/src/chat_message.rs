//! Per-message view entity for the chat panel.
//!
//! Each chat message is its own `Entity<ChatMessageView>`. Streaming token
//! deltas update only the target entity, so the parent `ChatPanel`'s header,
//! input field, dropdowns, and sibling messages don't re-render per token.

use gpui::{
    App, Context, Entity, Hsla, IntoElement, ParentElement, Render, SharedString, Styled, Window,
    div, prelude::*, px, rgb, rgba,
};
use gpui::{
    assets::IconName,
    component::{
        Sizable,
        button::{Button, ButtonVariants},
    },
};
use std::sync::Arc;
use tracing::trace_span;
use u_forge_agent::ScriptSources;

use crate::chat_history::{StoredChatMessage, StoredRole, StoredToolCall};
mod body;
mod markdown;
mod references;

use markdown::Answer;
pub(crate) use markdown::{InlineLink, InlineLinks, placeholder};

use body::MessageBody;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatMessageRole {
    User,
    Macro,
    Assistant,
    Recovery,
    /// Model thinking/reasoning — rendered separately from content.
    Thinking,
    /// A tool call made by the agent during the response loop.
    ToolCall,
}

impl ChatMessageRole {
    pub(crate) fn starts_turn(self) -> bool {
        matches!(self, Self::User | Self::Macro)
    }
}

/// Operation IDs distinguish repeated delivery from fresh evidence of the
/// same UUID. None for an old or incomplete receipt with no usable identity.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReceiptEvidence {
    pub operation: Option<uuid::Uuid>,
    pub replayed: Option<bool>,
    pub ids: Vec<u_forge_core::ObjectId>,
}

/// Only the host constructs this row. Store its references alongside its text
/// so reopening a conversation does not require parsing model or script output.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Recovery {
    #[serde(default)]
    pub earlier: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<ReceiptEvidence>,
    pub summary: String,
    pub details: String,
    pub ids: Vec<u_forge_core::ObjectId>,
}

/// A single message in the chat, backed by its own GPUI entity.
pub(crate) struct ChatMessageView {
    pub(crate) role: ChatMessageRole,
    pub(crate) citations: Option<crate::chat_history::CitationBindings>,
    /// Uncommitted legacy lookup: never displayed or serialized as evidence.
    pub(crate) pending_pin: Option<(i64, crate::chat_history::CitationBindings)>,
    pub(crate) chat: Option<crate::chat_history::ChatTurn>,
    pub(crate) context_open: bool,
    pub(crate) mutation_run: Option<u_forge_core::MutationRun>,
    /// Main text content (or tool name for `ToolCall` entries).
    /// Stored as SharedString so render clones are O(1) Arc refcount bumps
    /// rather than O(n) heap allocations per frame during streaming.
    text: SharedString,
    /// For `ToolCall` entries: the pretty-printed JSON arguments.
    tool_args: Option<String>,
    /// For `ToolCall` entries: the tool result text (filled in when available).
    tool_result: Option<String>,
    /// Stable ID correlating a `ToolCall` entry with its result event.
    tool_internal_id: Option<String>,
    /// Whether the block body is collapsed. Defaults true for Thinking blocks.
    collapsed: bool,
    show_top_collapse: bool,
    body_click_pending: bool,
    /// Read-only selectable body for User/Assistant/Thinking messages.
    /// ToolCall messages keep plain div rendering and have no body entity.
    body: Option<Entity<MessageBody>>,
    recovery: Option<Recovery>,
    answer: Option<Answer>,
    pub(crate) supplied_sources: Option<Arc<ScriptSources>>,
    live_answer: bool,
    // Parse delivered evidence once, not per frame or token.
    references: std::cell::OnceCell<Vec<u_forge_core::ObjectId>>,
    tool_evidence: std::cell::OnceCell<references::ToolEvidence>,
}

impl ChatMessageView {
    pub(crate) fn new_text(role: ChatMessageRole, text: String, cx: &mut Context<Self>) -> Self {
        let is_thinking = role == ChatMessageRole::Thinking;
        let body_color = if is_thinking {
            Hsla::from(rgba(0x6c7086ff))
        } else {
            Hsla::from(rgba(0xcdd6f4ff))
        };
        let body = (role != ChatMessageRole::ToolCall)
            .then(|| cx.new(|cx| MessageBody::new(&text, body_color, cx)));
        Self {
            role,
            pending_pin: None,
            citations: None,
            mutation_run: None,
            chat: None,
            context_open: false,
            text: SharedString::new(text),
            tool_args: None,
            tool_result: None,
            tool_internal_id: None,
            supplied_sources: None,
            collapsed: is_thinking,
            show_top_collapse: false,
            body_click_pending: false,
            recovery: None,
            body,
            tool_evidence: Default::default(),
            references: Default::default(),
            answer: None,
            live_answer: false,
        }
    }

    pub(crate) fn new_tool_call(
        internal_id: String,
        name: String,
        args: String,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            role: ChatMessageRole::ToolCall,
            pending_pin: None,
            citations: None,
            mutation_run: None,
            chat: None,
            context_open: false,
            text: SharedString::new(name),
            tool_args: Some(args),
            tool_result: None,
            tool_internal_id: Some(internal_id),
            supplied_sources: None,
            collapsed: true,
            show_top_collapse: false,
            body_click_pending: false,
            recovery: None,
            body: None,
            tool_evidence: Default::default(),
            references: Default::default(),
            answer: None,
            live_answer: false,
        }
    }

    pub(crate) fn new_recovery(report: Recovery, cx: &mut Context<Self>) -> Self {
        let mut row = Self::new_text(ChatMessageRole::Recovery, report.summary.clone(), cx);
        row.collapsed = true;
        row.recovery = Some(report);
        row
    }

    pub(crate) fn recovery(&self) -> Option<&Recovery> {
        self.recovery.as_ref()
    }

    pub(crate) fn from_stored(
        msg: StoredChatMessage,
        sources: Option<Arc<ScriptSources>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let role = match msg.role {
            StoredRole::User => ChatMessageRole::User,
            StoredRole::Macro => ChatMessageRole::Macro,
            StoredRole::Assistant => ChatMessageRole::Assistant,
            StoredRole::Recovery => {
                let report = serde_json::from_str(&msg.text).unwrap_or_else(|_| Recovery {
                    earlier: false,
                    receipts: vec![],
                    summary: "Saved changes could not be read. Check the universe before resuming."
                        .into(),
                    details: String::new(),
                    ids: vec![],
                });
                let mut row = Self::new_recovery(report, cx);
                row.citations = msg.citations;
                return row;
            }
            StoredRole::Thinking => ChatMessageRole::Thinking,
            StoredRole::ToolCall => ChatMessageRole::ToolCall,
        };
        let mut row = Self::new_text(role, msg.text, cx);
        if let Some(tc) = msg.tool_call {
            row.tool_internal_id = Some(tc.internal_id);
            row.tool_args = Some(tc.args);
            row.tool_result = tc.result;
            row.collapsed = tc.collapsed;
        }
        row.citations = msg.citations;
        row.mutation_run = msg.mutation_run;
        row.chat = msg.chat;
        if role == ChatMessageRole::Assistant {
            row.supplied_sources = sources;
            row.finish_answer(markdown::restored_answer_end(row.text()), cx);
        }
        row
    }

    pub(crate) fn to_stored(&self) -> StoredChatMessage {
        let stored_role = match self.role {
            ChatMessageRole::User => StoredRole::User,
            ChatMessageRole::Macro => StoredRole::Macro,
            ChatMessageRole::Assistant => StoredRole::Assistant,
            ChatMessageRole::Recovery => StoredRole::Recovery,
            ChatMessageRole::Thinking => StoredRole::Thinking,
            ChatMessageRole::ToolCall => StoredRole::ToolCall,
        };
        let tool_call = if self.role == ChatMessageRole::ToolCall {
            Some(StoredToolCall {
                internal_id: self.tool_internal_id.clone().unwrap_or_default(),
                args: self.tool_args.clone().unwrap_or_default(),
                result: self.tool_result.clone(),
                collapsed: self.collapsed,
            })
        } else {
            None
        };
        StoredChatMessage {
            role: stored_role,
            chat: self.chat.clone(),
            citations: self.citations.clone(),
            mutation_run: self.mutation_run.clone(),
            text: self.recovery.as_ref().map_or_else(
                || self.text.to_string(),
                |report| serde_json::to_string(report).expect("recovery contains text and IDs"),
            ),
            tool_call,
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn visible_references(&self) -> &[u_forge_core::ObjectId] {
        if self.role == ChatMessageRole::ToolCall && self.collapsed {
            return &[];
        }
        self.reference_ids()
    }

    pub(crate) fn has_references(&self) -> bool {
        // A symbolic-only answer has no IDs until we bind it to its origin.
        self.has_answer_handles() || !self.reference_ids().is_empty()
    }

    fn has_answer_handles(&self) -> bool {
        !self.inline_destinations().is_empty()
            || self.answer_source().is_some_and(|s| s.contains("[cite: "))
    }

    pub(crate) fn bind_answer_handles(
        &self,
        bind: impl FnMut(&str) -> Option<u_forge_core::ObjectId>,
    ) -> Option<Vec<u_forge_core::ObjectId>> {
        let source = self.answer_source()?;
        self.has_answer_handles().then(|| {
            references::answer(
                source,
                self.supplied_sources.as_deref(),
                self.inline_destinations(),
                bind,
            )
        })
    }

    pub(crate) fn set_citations(&mut self, pins: crate::chat_history::CitationBindings) {
        self.references.take();
        self.citations = Some(pins);
    }

    pub(crate) fn reference_ids(&self) -> &[u_forge_core::ObjectId] {
        match self.role {
            ChatMessageRole::Recovery => &self.recovery.as_ref().unwrap().ids,
            ChatMessageRole::ToolCall => &self.tool_evidence().ids,
            ChatMessageRole::Assistant if !self.live_answer => {
                let Some(source) = self.answer_source() else {
                    return &[];
                };
                self.references.get_or_init(|| {
                    // Never retry a missing spelling against a later world or
                    // a newly created record. Only the saved pins are eligible.
                    references::answer(
                        source,
                        self.supplied_sources.as_deref(),
                        self.inline_destinations(),
                        |handle| {
                            self.citations
                                .as_ref()?
                                .handles
                                .iter()
                                .find_map(|(&id, pin)| (pin == handle).then_some(id))
                        },
                    )
                })
            }
            _ => &[],
        }
    }

    fn tool_evidence(&self) -> &references::ToolEvidence {
        self.tool_evidence.get_or_init(|| {
            self.tool_result
                .as_deref()
                .map(|result| references::tool_evidence(self.text(), result))
                .unwrap_or_default()
        })
    }

    pub(crate) fn tool_handle(&self, id: u_forge_core::ObjectId) -> Option<&str> {
        self.tool_evidence().handles.get(&id).map(String::as_str)
    }

    pub(crate) fn receipts(&self) -> &[ReceiptEvidence] {
        match self.role {
            ChatMessageRole::Recovery => &self.recovery.as_ref().unwrap().receipts,
            ChatMessageRole::ToolCall => &self.tool_evidence().receipts,
            _ => &[],
        }
    }

    pub(crate) fn script_sources(&self) -> Option<&Arc<ScriptSources>> {
        self.tool_evidence().sources.as_ref()
    }

    pub(crate) fn hidden_source(&self, id: u_forge_core::ObjectId) -> Option<String> {
        let source = self.answer_source()?;
        if let Some(sources) = &self.supplied_sources {
            let (label, _) = sources.entries.iter().find(|(_, target)| **target == id)?;
            return self
                .has_script_sources()
                .then(|| format!("{label}: `{id}` (unavailable)"));
        }
        let suffix = &source[references::legacy_prose(source).len()..];
        let entry = suffix
            .lines()
            .find(|line| references::source_id(line) == Some(id))?;
        Some(format!("{} (unavailable)", entry.trim_start_matches("- ")))
    }

    pub(crate) fn successful_script(&self) -> Option<u_forge_agent::ScriptMacro> {
        if self.role != ChatMessageRole::ToolCall || self.text() != "run_js" {
            return None;
        }
        let result: serde_json::Value = serde_json::from_str(self.tool_result.as_ref()?).ok()?;
        result["value"].as_str()?;
        let args: serde_json::Value = serde_json::from_str(self.tool_args.as_ref()?).ok()?;
        Some(u_forge_agent::ScriptMacro {
            name: String::new(),
            description: String::new(),
            code: args["code"].as_str()?.into(),
            params: args["params"].as_object().cloned().unwrap_or_default(),
        })
    }

    pub(crate) fn copy_text(&self) -> String {
        match self.role {
            ChatMessageRole::ToolCall => {
                let mut buf = self.text.to_string();
                if let Some(args) = &self.tool_args {
                    buf.push_str("\nArgs:\n");
                    buf.push_str(args);
                }
                if let Some(result) = &self.tool_result {
                    buf.push_str("\nResult:\n");
                    buf.push_str(result);
                }
                buf
            }
            ChatMessageRole::Recovery => {
                let report = self.recovery.as_ref().unwrap();
                let mut text = if report.earlier {
                    format!("Earlier attempt:\n{}", report.summary)
                } else {
                    report.summary.clone()
                };
                if !report.details.is_empty() {
                    text.push_str(&format!("\n{}", report.details));
                }
                for (index, id) in report.ids.iter().enumerate() {
                    text.push_str(&format!("\n#{} [id: {id}]", index + 1));
                }
                text
            }
            _ => self.text.to_string(),
        }
    }

    /// Hot path: called on every streamed token. Only this entity notifies.
    /// Rebuilds the SharedString once here so render's clone is O(1).
    pub(crate) fn append_text(&mut self, delta: &str, cx: &mut Context<Self>) {
        let _span = trace_span!(
            "chat_message::append_text",
            delta_len = delta.len(),
            prev_len = self.text.len(),
        )
        .entered();
        let mut buf = String::with_capacity(self.text.len() + delta.len());
        buf.push_str(&self.text);
        buf.push_str(delta);
        self.text = SharedString::new(buf.clone());
        if let Some(ref body) = self.body {
            body.update(cx, |tf, cx| {
                tf.replace_content_preserving_selection(&buf, cx);
            });
        }
        cx.notify();
    }

    /// Replace the complete message body. Used by the pending Assistant row so
    /// model-readiness progress can turn into the first streamed response
    /// without inserting a second message.
    pub(crate) fn replace_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.text = SharedString::new(text.clone());
        if let Some(ref body) = self.body {
            body.update(cx, |field, cx| {
                field.replace_content_preserving_selection(&text, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn set_tool_result(&mut self, result: String, cx: &mut Context<Self>) {
        self.tool_evidence.take();
        self.citations = None;
        self.tool_result = Some(result);
        cx.notify();
    }

    /// Returns selected text from the body if any, otherwise the full copyable text.
    pub(crate) fn copy_text_for_context(&self, cx: &App) -> String {
        if let Some(selected) = self.answer.as_ref().and_then(|a| a.selected_text(cx)) {
            return selected;
        }
        if let Some(ref body) = self.body
            && let Some(sel) = body.read(cx).selected_text()
        {
            return sel;
        }
        self.copy_text()
    }

    pub(crate) fn section_expanded(&self) -> Option<bool> {
        match self.role {
            ChatMessageRole::Thinking | ChatMessageRole::ToolCall => Some(!self.collapsed),
            ChatMessageRole::Recovery => self
                .recovery
                .as_ref()
                .filter(|report| !report.details.is_empty())
                .map(|_| !self.collapsed),
            _ => None,
        }
    }

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    /// A button handles the first click before it bubbles to the section.
    /// Only pair two body clicks: the first click can replace a button with
    /// content (or another button) under the pointer. Return true on collapse.
    pub(crate) fn section_click(
        &mut self,
        was_expanded: bool,
        clicks: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if clicks == 2 && self.body_click_pending {
            self.toggle_collapsed(cx);
        }
        let changed = self.section_expanded() != Some(was_expanded);
        self.body_click_pending = clicks == 1 && !changed;
        was_expanded && changed
    }

    fn section(
        &self,
        summary: Option<gpui::Div>,
        expand: Button,
        collapse_label: &'static str,
        content: impl FnOnce() -> gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let toggle = || {
            cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                if event.click_count() == 1 {
                    this.toggle_collapsed(cx);
                }
            })
        };
        let section = div().flex().flex_col().w_full();
        if self.collapsed {
            return section.children(summary).child(
                expand
                    .ghost()
                    .small()
                    .aria_expanded(false)
                    .on_click(toggle()),
            );
        }

        let collapse = |id: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .icon(IconName::ChevronUp)
                .label(collapse_label)
                .aria_expanded(true)
                .on_click(toggle())
        };
        let message = cx.entity();
        section
            .when(self.show_top_collapse, |el| {
                el.child(collapse("collapse-top"))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .children(summary)
                    .child(content())
                    .child(collapse("collapse-bottom"))
                    // The list clips each row to its viewport. Compare the natural
                    // wrapped height, excluding the optional button itself, so
                    // scrolling or resizing near the threshold can't flip it.
                    .on_children_prepainted(move |bounds, window, cx| {
                        let bottom = bounds.last().expect("collapse button").bottom();
                        let height = bottom - bounds[0].top();
                        let viewport = window.content_mask().bounds.size.height;
                        let overflow = height > viewport;
                        if viewport > px(0.) && message.read(cx).show_top_collapse != overflow {
                            message.update(cx, |row, cx| {
                                row.show_top_collapse = overflow;
                                cx.notify();
                            });
                        }
                    }),
            )
    }

    fn render_text(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let (bg, label_color, label, text_color) = match self.role {
            ChatMessageRole::Macro => (rgb(0x313244), rgba(0x89b4faff), "Macro", rgba(0xcdd6f4ff)),
            ChatMessageRole::User => (rgb(0x313244), rgba(0x89b4faff), "You", rgba(0xcdd6f4ff)),
            ChatMessageRole::Recovery => (
                rgb(0x1e1e2e),
                rgba(0x89b4faff),
                if self.recovery.as_ref().is_some_and(|r| r.earlier) {
                    "Earlier attempt · Universe changes"
                } else {
                    "Universe changes"
                },
                rgba(0xcdd6f4ff),
            ),
            ChatMessageRole::Assistant => (
                rgb(0x1e1e2e),
                rgba(0xa6e3a1ff),
                "Assistant",
                rgba(0xcdd6f4ff),
            ),
            ChatMessageRole::Thinking | ChatMessageRole::ToolCall => unreachable!(),
        };

        let body_el = self.render_answer(cx).unwrap_or_else(|| {
            self.body
                .as_ref()
                .expect("text row")
                .clone()
                .into_any_element()
        });

        let body = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_base()
                    .text_color(label_color)
                    .pb(px(2.0))
                    .child(label),
            )
            .child(body_el);
        let message = if let Some(report) = self.recovery.as_ref().filter(|r| !r.details.is_empty())
        {
            self.section(
                Some(body),
                Button::new("recovery-details").label("Show details"),
                "Hide details",
                || div().text_sm().child(report.details.clone()),
                cx,
            )
        } else {
            body
        };
        message.w_full().px_2().py_1().bg(bg).text_color(text_color)
    }

    /// Collapsible thinking block. Collapsed by default so the virtual list
    /// measures only a single header line when scrolling past it, avoiding the
    /// full text-layout cost of a potentially large reasoning block. When
    /// expanded, the body grows to its natural height and the outer list
    /// scrolls normally — matches Zed's agent-panel UX (no inner scrollbar).
    fn render_thinking(&self, cx: &mut Context<Self>) -> gpui::Div {
        let _span = trace_span!(
            "chat_message::render_thinking",
            text_len = self.text.len(),
            collapsed = self.collapsed,
        )
        .entered();
        div().px_2().py_1().bg(rgb(0x181825)).child(
            self.section(
                None,
                Button::new("thinking-hdr")
                    .icon(IconName::ChevronRight)
                    .tooltip("Expand thinking")
                    .label("Thinking"),
                "Collapse thinking",
                || {
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().child("Thinking"))
                        .child(self.body.clone().expect("thinking body"))
                },
                cx,
            ),
        )
    }

    fn render_tool_call(&self, cx: &mut Context<Self>) -> gpui::Div {
        let script = self.text() == "run_js";
        let envelope = self
            .tool_result
            .as_deref()
            .filter(|_| script)
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let warning = script
            && !envelope.as_ref().is_some_and(|result| {
                result["value"].is_string()
                    && result["refused"].as_array().is_some_and(Vec::is_empty)
            });
        let status = self.tool_result.as_ref().map(|_| {
            if warning {
                IconName::Info
            } else {
                IconName::Check
            }
        });
        let details = || {
            let header = div()
                .flex()
                .items_center()
                .gap_1()
                .text_sm()
                .child(self.text.clone())
                .when_some(status, |el, icon| {
                    el.child(gpui::component::Icon::new(icon).small())
                });
            let mut el = div().flex().flex_col().child(header);
            // Present the program and returned text, not the JSON transport
            // escapes. Copy and history still use the original wire values.
            let args = self.tool_args.as_deref().unwrap_or_default();
            let program = script
                .then(|| serde_json::from_str::<serde_json::Value>(args).ok())
                .flatten();
            let tool_args = program
                .as_ref()
                .and_then(|p| p["code"].as_str())
                .unwrap_or(args);
            el = el.child(
                div()
                    .mt_1()
                    .px_2()
                    .py_1()
                    .bg(rgb(0x181825))
                    .rounded(px(3.0))
                    .child(
                        div()
                            .text_base()
                            .text_color(rgba(0x6c7086ff))
                            .child(if script { "JavaScript:" } else { "Args:" }),
                    )
                    .child(
                        div()
                            .text_base()
                            .text_color(rgba(0xcdd6f4cc))
                            .child(tool_args.to_owned()),
                    ),
            );
            if let Some(raw) = &self.tool_result {
                let mut host = None;
                let mut result = raw.clone();
                if let Some(serde_json::Value::Object(mut envelope)) = envelope
                    && let Some(serde_json::Value::String(value)) = envelope.remove("value")
                {
                    result = value;
                    host = Some(format!("Host: {}", serde_json::Value::Object(envelope)));
                }
                let color = if warning {
                    rgba(0xf9e2afff)
                } else {
                    rgba(0xa6e3a1cc)
                };
                el = el.child(
                    div()
                        .mt_1()
                        .px_2()
                        .py_1()
                        .bg(rgb(0x181825))
                        .rounded(px(3.0))
                        .child(
                            div()
                                .text_base()
                                .text_color(rgba(0x6c7086ff))
                                .child("Result:"),
                        )
                        .child(div().text_base().text_color(color).child(result))
                        .when_some(host, |el, host| {
                            el.child(
                                div()
                                    .mt_1()
                                    .text_sm()
                                    .text_color(rgba(0xcdd6f4cc))
                                    .child(host),
                            )
                        }),
                );
            }
            el
        };
        div()
            .px_2()
            .py_1()
            .bg(rgb(0x1e1e2e))
            .border_l_1()
            .border_color(rgba(0xcba6f7aa))
            .child(
                self.section(
                    None,
                    Button::new("tc-hdr")
                        .icon(IconName::ChevronRight)
                        .tooltip("Expand tool details")
                        .label(self.text.clone())
                        .when_some(status, |button, icon| {
                            button.child(gpui::component::Icon::new(icon).small())
                        }),
                    "Collapse tool details",
                    details,
                    cx,
                ),
            )
    }
}

impl Render for ChatMessageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _span = trace_span!(
            "chat_message::render",
            role = ?self.role,
            text_len = self.text.len(),
            collapsed = self.collapsed,
        )
        .entered();
        match self.role {
            ChatMessageRole::ToolCall => self.render_tool_call(cx),
            ChatMessageRole::Thinking => self.render_thinking(cx),
            _ => self.render_text(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::UiTheme;
    use gpui::Focusable;

    #[gpui::test]
    fn streaming_keeps_read_only_selection_and_copy(cx: &mut gpui::TestAppContext) {
        cx.update(UiTheme::init);
        let message = cx
            .new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, "Café 🧙".into(), cx));
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(message.clone(), window, cx));
        cx.update(|window, cx| {
            message
                .read(cx)
                .body
                .as_ref()
                .unwrap()
                .focus_handle(cx)
                .focus(window, cx);
        });
        cx.simulate_keystrokes("ctrl-a");
        message.update(cx, |message, cx| message.append_text(" continued", cx));
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("Café 🧙")
        );
        message.read_with(cx, |message, cx| {
            assert_eq!(message.copy_text_for_context(cx), "Café 🧙");
            assert_eq!(message.text(), "Café 🧙 continued");
        });
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("old".into()));
        let pos = cx.debug_bounds("message-body").unwrap().center();
        cx.simulate_mouse_down(pos, gpui::MouseButton::Right, Default::default());
        cx.simulate_mouse_up(pos, gpui::MouseButton::Right, Default::default());
        message.update(cx, |message, cx| {
            message.append_text(" again", cx);
            message.finish_answer(message.text().len(), cx);
        });
        cx.run_until_parked();
        crate::ui::click_control(cx, "Copy");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("Café 🧙")
        );
        cx.update(|window, cx| {
            assert!(
                message
                    .read(cx)
                    .body
                    .as_ref()
                    .unwrap()
                    .focus_handle(cx)
                    .is_focused(window)
            )
        });
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
        message.read_with(cx, |message, cx| {
            assert!(message.body.is_none());
            assert_eq!(message.copy_text_for_context(cx), "Café 🧙 continued again");
        });
    }
}
