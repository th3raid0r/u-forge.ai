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
use tracing::trace_span;

use crate::chat_history::{StoredChatMessage, StoredRole, StoredToolCall};
mod body;
mod markdown;
mod references;

use markdown::Answer;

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

/// Only the host constructs this row. Store its references alongside its text
/// so reopening a conversation does not require parsing model or script output.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Recovery {
    #[serde(default)]
    pub earlier: bool,
    pub summary: String,
    pub details: String,
    pub ids: Vec<u_forge_core::ObjectId>,
}

/// A single message in the chat, backed by its own GPUI entity.
pub(crate) struct ChatMessageView {
    pub(crate) role: ChatMessageRole,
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
    /// Read-only selectable body for User/Assistant/Thinking messages.
    /// ToolCall messages keep plain div rendering and have no body entity.
    body: Option<Entity<MessageBody>>,
    recovery: Option<Recovery>,
    answer: Option<Answer>,
    live_answer: bool,
    // Parse only visible evidence, once per message (not per frame or token).
    references: std::cell::OnceCell<Vec<u_forge_core::ObjectId>>,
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
            mutation_run: None,
            text: SharedString::new(text),
            tool_args: None,
            tool_result: None,
            tool_internal_id: None,
            collapsed: is_thinking,
            recovery: None,
            body,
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
            mutation_run: None,
            text: SharedString::new(name),
            tool_args: Some(args),
            tool_result: None,
            tool_internal_id: Some(internal_id),
            collapsed: true,
            recovery: None,
            body: None,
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

    pub(crate) fn earlier_recovery(&self) -> Option<Recovery> {
        let mut report = self.recovery.clone()?;
        report.earlier = true;
        Some(report)
    }

    pub(crate) fn from_stored(msg: StoredChatMessage, cx: &mut Context<Self>) -> Self {
        let role = match msg.role {
            StoredRole::User => ChatMessageRole::User,
            StoredRole::Macro => ChatMessageRole::Macro,
            StoredRole::Assistant => ChatMessageRole::Assistant,
            StoredRole::Recovery => {
                let report = serde_json::from_str(&msg.text).unwrap_or_else(|_| Recovery {
                    earlier: false,
                    summary: "Saved changes could not be read. Check the world before resuming."
                        .into(),
                    details: String::new(),
                    ids: vec![],
                });
                return Self::new_recovery(report, cx);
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
        row.mutation_run = msg.mutation_run;
        if role == ChatMessageRole::Assistant {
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
        match self.role {
            ChatMessageRole::Recovery => &self.recovery.as_ref().unwrap().ids,
            ChatMessageRole::ToolCall if !self.collapsed => {
                let Some(result) = &self.tool_result else {
                    return &[];
                };
                self.references
                    .get_or_init(|| references::tool(self.text(), result))
            }
            ChatMessageRole::Assistant if !self.live_answer => {
                let Some(source) = self.answer_source() else {
                    return &[];
                };
                self.references.get_or_init(|| references::answer(source))
            }
            _ => &[],
        }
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
        self.references.take();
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

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    fn render_text(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let (bg, label_color, label, text_color) = match self.role {
            ChatMessageRole::Macro => (rgb(0x313244), rgba(0x89b4faff), "Macro", rgba(0xcdd6f4ff)),
            ChatMessageRole::User => (rgb(0x313244), rgba(0x89b4faff), "You", rgba(0xcdd6f4ff)),
            ChatMessageRole::Recovery => (
                rgb(0x1e1e2e),
                rgba(0x89b4faff),
                if self.recovery.as_ref().is_some_and(|r| r.earlier) {
                    "Earlier attempt · World changes"
                } else {
                    "World changes"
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

        div()
            .flex()
            .flex_col()
            .w_full()
            .px_2()
            .py_1()
            .bg(bg)
            .text_color(text_color)
            .child(
                div()
                    .text_base()
                    .text_color(label_color)
                    .pb(px(2.0))
                    .child(label),
            )
            .child(body_el)
            .when_some(
                self.recovery.as_ref().filter(|r| !r.details.is_empty()),
                |el, report| {
                    el.child(
                        Button::new("recovery-details")
                            .ghost()
                            .small()
                            .aria_expanded(!self.collapsed)
                            .label(if self.collapsed {
                                "Show details"
                            } else {
                                "Hide details"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_collapsed(cx))),
                    )
                    .when(!self.collapsed, |el| {
                        el.child(div().text_sm().child(report.details.clone()))
                    })
                },
            )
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
        let collapsed = self.collapsed;
        let chevron = if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };

        let mut el = div()
            .flex()
            .flex_col()
            .w_full()
            .px_2()
            .py_1()
            .bg(rgb(0x181825))
            .child(
                Button::new("thinking-hdr")
                    .ghost()
                    .small()
                    .icon(chevron)
                    .aria_expanded(!collapsed)
                    .tooltip(if collapsed {
                        "Expand thinking"
                    } else {
                        "Collapse thinking"
                    })
                    .label("Thinking")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_collapsed(cx))),
            );

        if !collapsed {
            let body_el = self
                .body
                .clone()
                .map(|b| b.into_any_element())
                .unwrap_or_else(|| {
                    div()
                        .text_base()
                        .text_color(rgba(0x6c7086ff))
                        .mt_1()
                        .child(self.text.clone())
                        .into_any_element()
                });
            el = el.child(body_el);
        }

        el
    }

    fn render_tool_call(&self, cx: &mut Context<Self>) -> gpui::Div {
        let collapsed = self.collapsed;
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
        let chevron = if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };

        let mut el = div()
            .flex()
            .flex_col()
            .w_full()
            .px_2()
            .py_1()
            .bg(rgb(0x1e1e2e))
            .border_l_1()
            .border_color(rgba(0xcba6f7aa))
            .child(
                Button::new("tc-hdr")
                    .ghost()
                    .small()
                    .icon(chevron)
                    .aria_expanded(!collapsed)
                    .tooltip(if collapsed {
                        "Expand tool details"
                    } else {
                        "Collapse tool details"
                    })
                    .label(self.text.clone())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_collapsed(cx)))
                    .when(self.tool_result.is_some(), |button| {
                        let icon = if warning {
                            IconName::Info
                        } else {
                            IconName::Check
                        };
                        button.child(gpui::component::Icon::new(icon).small())
                    }),
            );

        if !collapsed {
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
            el = el.child(
                Button::new("tc-collapse")
                    .ghost()
                    .small()
                    .label("Collapse tool details")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_collapsed(cx))),
            );
        }
        el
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
