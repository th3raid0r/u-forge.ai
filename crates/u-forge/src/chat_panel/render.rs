//! Existing `ChatPanel` element-tree construction, isolated from stream
//! execution and persistence state transitions.

use super::*;
use crate::chat_message::{InlineLink, InlineLinks};
use crate::ui::components::{dock_list_row, power_help, power_icon, row_with_action};
use gpui::assets::IconName as Glyph;
use gpui::base::ElementExt as _;
use gpui::base::TestSupportExt as _;
use gpui::component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    list::ListItem,
};

impl ChatPanel {
    fn open_clipboard_menu(
        &mut self,
        position: Point<Pixels>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.input_field.clone();
        let focus = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        self.context_menu = Some(Popup::open(
            position,
            focus,
            window,
            cx,
            |panel| &mut panel.context_menu,
            |menu| {
                menu.accessibility_label("Assistant")
                    .item(
                        PopupMenuItem::new("Copy")
                            .disabled(text.is_empty())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            }),
                    )
                    .item(PopupMenuItem::new("Paste").on_click(move |_, window, cx| {
                        if let Some(text) = cx.read_from_clipboard().and_then(|clip| clip.text()) {
                            input.update(cx, |field, cx| field.insert_at_cursor(&text, window, cx));
                        }
                    }))
            },
        ));
    }

    /// Build the virtualized history dropdown without allocating off-screen rows.
    fn build_history_list(&self, cx: &mut Context<Self>) -> impl IntoElement + Styled + use<> {
        let history_list_entity = cx.entity().clone();
        list(
            self.history_list_state.clone(),
            move |ix, _window, cx: &mut App| {
                let panel = history_list_entity.read(cx);
                let Some(session) = panel.session_list.get(ix).cloned() else {
                    return div().into_any_element();
                };
                let is_current = panel.current_session_id.as_deref() == Some(&session.id);
                let entity_load = history_list_entity.clone();
                let entity_del = history_list_entity.clone();
                let sid_load = session.id.clone();
                let sid_del = session.id;
                let title = session.title;
                let delete_locked = panel.streaming && is_current;

                ListItem::new(format!("hist-{sid_load}"))
                    .accessibility_label(title.clone())
                    .selected(is_current)
                    .aria_selected(is_current)
                    .px_2()
                    .child(row_with_action(
                        Button::new("load")
                            .ghost()
                            .small()
                            .h(px(24.0))
                            .accessibility_label(format!("Load conversation: {title}"))
                            .disabled(panel.controls_locked())
                            .child(div().w_full().truncate().child(title))
                            .on_click(move |_, _, cx| {
                                entity_load.update(cx, |this, cx| this.load_session(&sid_load, cx));
                            }),
                        Button::new("delete")
                            .ghost()
                            .xsmall()
                            .icon(Glyph::Trash)
                            .tooltip("Delete conversation")
                            .disabled(delete_locked)
                            .on_click(move |_, _, cx| {
                                entity_del.update(cx, |this, cx| this.delete_session(&sid_del, cx));
                            }),
                    ))
                    .map(dock_list_row)
            },
        )
    }

    pub(super) fn open_reference(
        &self,
        world: uuid::Uuid,
        handle: &str,
        id: u_forge_core::ObjectId,
        cx: &mut Context<Self>,
    ) {
        let Some((graph, selection)) = &self.workspace else {
            return;
        };
        if graph.resolve_citation_handle(world, handle).ok().flatten() != Some(id) {
            return;
        }
        if !selection
            .read(cx)
            .snapshot
            .read()
            .id_to_idx
            .contains_key(&id)
        {
            return;
        }
        // Selection opens Details; first make sure the dock won't be obscured.
        if self.zoomed {
            cx.emit(ToggleAssistantZoomRequested);
        }
        selection.update(cx, |s, cx| s.select_by_id(Some(id), cx));
    }

    fn reference_links(
        &self,
        row_index: usize,
        panel: &Entity<Self>,
        inline: &mut InlineLinks,
        cx: &App,
    ) -> Option<gpui::Div> {
        let message = self.messages[row_index].read(cx);
        let ids = message.visible_references();
        if ids.is_empty() {
            return None;
        }
        let (_, selection) = self.workspace.as_ref()?;
        let snapshot = selection.read(cx).snapshot.read();
        let links = ids
            .iter()
            .enumerate()
            .filter_map(|(index, &id)| {
                let target = self.citation_target(message, id);
                let node = snapshot
                    .id_to_idx
                    .get(&id)
                    .and_then(|&index| snapshot.nodes.get(index));
                let (Some((world, handle)), Some(node)) = (target, node) else {
                    // Ordinary UUIDs and tool evidence are still in the original
                    // text. Script source lists are normally replaced by links.
                    return message
                        .hidden_source(id)
                        .map(|source| div().child(source).into_any_element());
                };
                let name = if message.role == ChatMessageRole::Recovery {
                    format!("#{} {}", index + 1, node.name)
                } else {
                    node.name.clone()
                };
                let label = format!("Open {} · {id} in Details", node.name);
                let panel = panel.downgrade();
                let open = {
                    let handle = handle.to_owned();
                    move |cx: &mut App| {
                        let _ = panel
                            .update(cx, |panel, cx| panel.open_reference(world, &handle, id, cx));
                    }
                };
                let matches_target = |url: &str| {
                    url.strip_prefix("cite:") == Some(handle)
                        || url
                            .strip_prefix("id:")
                            .and_then(|s| u_forge_core::ObjectId::parse_str(s).ok())
                            == Some(id)
                };
                let mut linked = false;
                for url in message.inline_destinations() {
                    if matches_target(url) {
                        inline.insert(
                            url.clone(),
                            InlineLink {
                                label: label.clone(),
                                open: Arc::new(open.clone()),
                            },
                        );
                        linked = true;
                    }
                }
                if linked {
                    return None;
                }
                // Reasoning can split a link from a later marker or script
                // list. Check pins, not mounted views or a previous turn.
                if message.role == ChatMessageRole::Assistant
                    && self.messages[..row_index]
                        .iter()
                        .rev()
                        .map(|row| row.read(cx))
                        .take_while(|row| {
                            matches!(
                                row.role,
                                ChatMessageRole::Assistant | ChatMessageRole::Thinking
                            )
                        })
                        .any(|row| {
                            row.inline_destinations()
                                .iter()
                                .any(|url| matches_target(url))
                                && self.citation_target(row, id) == target
                        })
                {
                    return None;
                }
                Some(
                    Button::new(format!("chat-reference-{id}"))
                        .link()
                        .small()
                        .max_w_full()
                        .label(name)
                        .accessibility_label(label.clone())
                        .tooltip(label)
                        .on_click(move |_, _, cx| open(cx))
                        .into_any_element(),
                )
            })
            .collect::<Vec<_>>();
        (!links.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .px_2()
                .bg(rgb(0x1e1e2e))
                .children(links)
        })
    }

    fn context_used(&self, ix: usize, panel: &Entity<Self>, cx: &App) -> Option<gpui::Div> {
        let message = &self.messages[ix];
        let row = message.read(cx);
        let context = row.chat.as_ref()?.context.as_ref()?;
        let world = context.world;
        let expanded = row.context_open;
        let mut summary = context.coverage.clone();
        if context.omitted > 0 {
            summary.push_str(&format!(
                "; {} excerpt{} omitted for context",
                context.omitted,
                if context.omitted == 1 { "" } else { "s" }
            ));
        }
        let owner = panel.downgrade();
        let target = message.clone();
        let mut section = div()
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .px_2()
            .gap_1()
            .text_sm()
            .text_color(rgb(0xbac2de))
            .child(
                Button::new(("context-used", ix))
                    .ghost()
                    .small()
                    .label(format!("Context used ({})", context.excerpts.len()))
                    .icon(if expanded {
                        Glyph::ChevronDown
                    } else {
                        Glyph::ChevronRight
                    })
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |panel, cx| {
                            target.update(cx, |row, _| row.context_open = !row.context_open);
                            // Don't follow the tail past the first source when a
                            // long context opens on the most recent turn.
                            if !expanded
                                || panel.transcript.read(cx).logical_scroll_top().item_ix == ix
                            {
                                panel
                                    .transcript
                                    .update(cx, |state, cx| state.scroll_to_item(ix, cx));
                            }
                            cx.notify();
                        });
                    }),
            )
            .child(div().w_full().child(summary));
        if expanded {
            section = section.child(div().w_full().child(format!("Universe: {world}")));
            for item in &context.excerpts {
                let id = item.id;
                let handle = item.handle.clone();
                let label = format!("{} · {} · {}", item.name, item.object_type, item.signal);
                let owner = panel.downgrade();
                let available = self.current_citation(world, id, &handle);
                section = section.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .py_1()
                        .child(div().w_full().child(label))
                        .child(
                            Button::new(format!("context-{}", item.chunk))
                                .link()
                                .small()
                                .max_w_full()
                                .label(if available {
                                    "Open in Details"
                                } else {
                                    "Record unavailable"
                                })
                                .accessibility_label(format!(
                                    "Open {} · {id} in Details",
                                    item.name
                                ))
                                .tooltip(format!("{} · {id} · chunk {}", item.handle, item.chunk))
                                .disabled(!available)
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |panel, cx| {
                                        panel.open_reference(world, &handle, id, cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_color(rgb(0xcdd6f4))
                                .child(item.text.clone()),
                        ),
                );
            }
        }
        Some(section)
    }

    /// Build message rows at the parent render site so actions need no per-message subscriptions.
    fn build_message_list(&self, cx: &mut Context<Self>) -> impl IntoElement + Styled + use<> {
        let list_entity = cx.entity().clone();
        let render_row = move |ix: usize, _window: &mut Window, cx: &mut App| {
            let _span = tracing::trace_span!("chat_panel::list_item", ix).entered();
            let panel = list_entity.read(cx);
            let Some(msg) = panel.messages.get(ix).cloned() else {
                return div().into_any_element();
            };
            let is_last = ix + 1 == panel.messages.len();
            let is_streaming = panel.streaming;
            let role = msg.read(cx).role;
            let can_retry = matches!(role, ChatMessageRole::User | ChatMessageRole::Assistant)
                && (panel.can_retry()
                    || (panel.can_retry_mode(AssistantMode::Chat)
                        && panel
                            .response_range(ix, cx)
                            .start
                            .checked_sub(1)
                            .is_some_and(|user| panel.messages[user].read(cx).chat.is_some())));
            let show_delete = !is_streaming
                && match role {
                    ChatMessageRole::User | ChatMessageRole::Macro => is_last,
                    ChatMessageRole::Assistant | ChatMessageRole::Recovery => true,
                    ChatMessageRole::Thinking | ChatMessageRole::ToolCall => {
                        is_last || panel.messages[ix + 1].read(cx).role.starts_turn()
                    }
                };

            let owner = list_entity.clone();
            let current = msg.downgrade();
            let begin_selection = move |cx: &mut App| {
                owner.update(cx, |panel, cx| {
                    if let Some(previous) = panel.selection_row.replace(current.clone())
                        && previous != current
                    {
                        let _ = previous.update(cx, |row, cx| row.clear_anchor(cx));
                    }
                });
            };
            let mut inline = InlineLinks::new();
            let references = panel.reference_links(ix, &list_entity, &mut inline, cx);
            let on_mouse = begin_selection.clone();
            let mut row = div()
                .id(("msg-row", ix))
                .capture_any_mouse_down(move |event, _, cx| {
                    if event.button == MouseButton::Left {
                        on_mouse(cx);
                    }
                })
                .capture_action(move |_: &gpui::base::input::SelectAll, _, cx| begin_selection(cx))
                .flex()
                .flex_col()
                .w_full()
                .child(if let Some(expanded) = msg.read(cx).section_expanded() {
                    let section = msg.clone();
                    let transcript = panel.transcript.clone();
                    div()
                        .id("message-section")
                        .child(msg.clone())
                        .on_click(move |event, _, cx| {
                            let folded = section.update(cx, |row, cx| {
                                row.section_click(expanded, event.click_count(), cx)
                            });
                            // Drop the offset into a tall row before it shrinks.
                            // Otherwise the list can skip far past the folded row.
                            if folded && transcript.read(cx).logical_scroll_top().item_ix == ix {
                                transcript.update(cx, |state, cx| state.scroll_to_item(ix, cx));
                            }
                        })
                        .into_any_element()
                } else {
                    msg.clone().into_any_element()
                })
                .children(references)
                .children(panel.context_used(ix, &list_entity, cx));
            if !msg.read(cx).inline_destinations().is_empty() {
                msg.update(cx, |message, _| message.set_inline_links(inline));
            }

            // Right-click anywhere on the row to open the context menu.
            // Resolve copy text at click time (not render time) so an active
            // drag-selection in the body is captured — selection changes in
            // the body's TextFieldView only notify that entity, not the panel,
            // so a render-time snapshot would be stale.
            let ctx_entity = list_entity.clone();
            let msg_for_ctx = msg.clone();
            row = row.on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx: &mut App| {
                    cx.stop_propagation();
                    let text = msg_for_ctx.read(cx).copy_text_for_context(cx);
                    ctx_entity.update(cx, |panel, cx| {
                        panel.open_clipboard_menu(event.position, text, window, cx)
                    });
                },
            );

            let script = msg.read(cx).successful_script();
            if script.is_some()
                || can_retry
                || show_delete
                || matches!(role, ChatMessageRole::Assistant | ChatMessageRole::Recovery)
            {
                let del_entity = list_entity.clone();
                let retry_entity = list_entity.clone();

                let msg_entity_id = msg.entity_id();
                let msg_for_copy = msg.clone();

                let bubble_bg = match role {
                    ChatMessageRole::User | ChatMessageRole::Macro => rgb(0x313244),
                    ChatMessageRole::Thinking => rgb(0x181825),
                    ChatMessageRole::Assistant
                    | ChatMessageRole::Recovery
                    | ChatMessageRole::ToolCall => rgb(0x1e1e2e),
                };

                let mut action_bar = div()
                    .id(("action-bar", ix))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_1()
                    .px_2()
                    .py(px(2.0))
                    .bg(bubble_bg);

                if let Some(script) = script {
                    let panel = list_entity.downgrade();
                    action_bar = action_bar.child(
                        Button::new(("save-macro", ix))
                            .ghost()
                            .xsmall()
                            .label("Save macro")
                            .on_click(move |_, _, cx| {
                                let _ = panel.update(cx, |this, cx| {
                                    this.edit_macro(None, script.clone(), cx)
                                });
                            }),
                    );
                }
                if can_retry {
                    action_bar = action_bar.child(
                        Button::new(("retry", ix))
                            .ghost()
                            .xsmall()
                            .icon(Glyph::RefreshCw)
                            .tooltip("Try this response again")
                            .on_click(move |_, _, cx| {
                                retry_entity.update(cx, |this, cx| {
                                    this.retry_message(msg_entity_id, cx);
                                });
                            }),
                    );
                }

                // The window otherwise clears Base selection on mouse-down,
                // before Button's click can read the selected text.
                action_bar = action_bar.child(
                    div()
                        .relative()
                        .keep_text_selection(("keep-copy", ix))
                        .child(
                            Button::new(("copy", ix))
                                .ghost()
                                .xsmall()
                                .icon(Glyph::Copy)
                                .tooltip(if role == ChatMessageRole::Recovery {
                                    "Copy report with full item IDs"
                                } else {
                                    "Copy message"
                                })
                                .on_click(move |_, _, cx| {
                                    let text = msg_for_copy.read(cx).copy_text_for_context(cx);
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }),
                        ),
                );

                if show_delete {
                    action_bar = action_bar.child(
                        Button::new(("del", ix))
                            .ghost()
                            .xsmall()
                            .icon(Glyph::Trash)
                            .tooltip(if role.starts_turn() {
                                "Delete message"
                            } else {
                                "Delete response"
                            })
                            .on_click(move |_, _, cx| {
                                del_entity.update(cx, |this, cx| {
                                    if this
                                        .messages
                                        .get(ix)
                                        .is_some_and(|m| m.entity_id() == msg_entity_id)
                                    {
                                        this.delete_message_at(ix, cx);
                                    }
                                });
                            }),
                    );
                }

                row = row.child(action_bar);
            }
            // A new gesture outside this row releases its streamed highlight.
            // Keep the Copy button inside this boundary until its click runs.
            if role == ChatMessageRole::Assistant {
                row = row.on_mouse_down_out(move |event, _, cx| {
                    if event.button == MouseButton::Left {
                        msg.update(cx, |row, cx| row.clear_anchor(cx));
                    }
                });
            }
            row.test_support().into_any_element()
        };
        MessageScroller::new("assistant-transcript", self.transcript.clone(), render_row)
            .jump_button(false)
            // Keep actions and selectable text clear of the overlay scrollbar.
            .with_list_style(gpui::StyleRefinement::default().p_0())
            .with_row_style(
                gpui::StyleRefinement::default()
                    .p_0()
                    .pr(gpui::component::scroll::Scrollbar::width()),
            )
    }
}

const COMPOSER_SHORTCUTS: &str = if cfg!(target_os = "macos") {
    "⌘+Enter sends · Shift+Enter adds a line"
} else {
    "Ctrl+Enter sends · Shift+Enter adds a line"
};

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_start = Instant::now();
        let theme = *UiTheme::get(cx);
        let panel_focused = self.focus.contains_focused(window, cx);
        let enter_to_submit = self.enter_to_submit;
        let streaming = self.streaming;
        let connecting = self.connecting || self.profile_pending;
        let profile_reloading = self.profile_reload_state.is_reloading();
        let controls_locked = self.controls_locked();
        let profile_reload_error = self.profile_reload_state.error().map(ToString::to_string);

        let reasoning_capable = self
            .available_models
            .get(self.selected_model_idx)
            .is_some_and(|model| model.reasoning_capable);
        let reasoning_enabled = self.reasoning_enabled && reasoning_capable;
        let has_provider = self.has_provider();
        let can_pick_model = has_provider && !self.cpu_only;
        let cpu_only = self.cpu_only;
        let model_label = self.selected_model_label();
        let history_dropdown_open = self.history_dropdown_open;
        let history_label = self.session_title();

        // Virtualized history rows and message rows retain their existing
        // list-state and entity-cache boundaries in local builders.
        let history_list_el = self.build_history_list(cx);

        // Build the virtualized message list. Only visible items (+ overdraw
        // buffer) are rendered, so long chat histories don't slow down layout.
        // Each item is its own `Entity<ChatMessageView>` — streaming token
        // deltas only invalidate the target entity, not this panel.
        let list_el = self.build_message_list(cx);

        let history = Button::new("history-selector-btn")
            .small()
            .min_w_0()
            .flex_shrink_1()
            .accessibility_label(format!("Conversation history: {history_label}"))
            .label(history_label)
            .aria_expanded(history_dropdown_open)
            .disabled(controls_locked)
            .on_click(cx.listener(|this, _, _, cx| {
                this.history_dropdown_open = !this.history_dropdown_open;
                cx.notify();
            }));
        let profile = self.model_owner.as_ref().and_then(|owner| {
            let app = owner.upgrade()?;
            if cpu_only {
                return None;
            }
            let mode = app.read(cx).state.app_config.chat.mode();
            let help = self
                .available_models
                .get(self.selected_model_idx)
                .filter(|model| model.recipe != "cloud")
                .and_then(|model| model.effective_limits.as_ref())
                .filter(|limits| !limits.diagnostics.is_empty())
                .map_or_else(
                    || power_help(mode).to_owned(),
                    |limits| limits.diagnostics.join("\n"),
                );
            Some(
                Button::new("chat-power-profile")
                    .small()
                    .ghost()
                    .icon(power_icon(mode))
                    .accessibility_label(format!("{} · Open Backend Settings", mode.label()))
                    .tooltip(format!("{help}\nOpen Backend Settings"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::OpenLemonadeSetup), cx);
                    }),
            )
        });
        let model = Button::new("model-selector-btn")
            .small()
            .min_w_0()
            .flex_shrink_1()
            .track_focus(&self.model_focus)
            .accessibility_label(format!("Model: {model_label}"))
            .label(model_label)
            .tooltip(if cpu_only {
                "CPU profile fixed for this launch"
            } else {
                "Choose or manage chat models"
            })
            .disabled(cpu_only)
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                this.history_dropdown_open = false;
                cx.notify();
                let Some(owner) = this.model_owner.clone() else {
                    window.dispatch_action(Box::new(crate::actions::OpenLemonadeSetup), cx);
                    return;
                };
                let position = event.position();
                let focus = this.model_focus.clone();
                window.defer(cx, move |window, cx| {
                    owner
                        .update(cx, |view, cx| {
                            view.open_model_menu(position, focus, window, cx)
                        })
                        .ok();
                });
            }));
        let thinking = Checkbox::new("reasoning-toggle")
            .label("Use thinking")
            .checked(!cpu_only && reasoning_enabled)
            .disabled(cpu_only || controls_locked || !reasoning_capable)
            .tooltip(if cpu_only {
                "Thinking is unavailable in native CPU chat"
            } else if !reasoning_capable {
                "Thinking follows this model's default"
            } else if reasoning_enabled {
                "Disable thinking"
            } else {
                "Enable thinking"
            })
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.reasoning_enabled = *checked;
                this.profile_reload_state = ProfileReloadState::Ready;
                cx.notify();
            }));
        let new_chat = Button::new("new-chat-btn")
            .small()
            .icon(Glyph::Plus)
            .tooltip("Start a new conversation")
            .disabled(controls_locked)
            .on_click(cx.listener(|this, _, _, cx| this.new_session(cx)));
        let options = Button::new("assistant-options-btn")
            .ghost()
            .small()
            .icon(Glyph::Ellipsis)
            .tooltip("More Assistant actions")
            .track_focus(&self.options_focus)
            .aria_expanded(self.toolbar_menu.is_some())
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.history_dropdown_open = false;
                    let owner = cx.weak_entity();
                    let label = if profile_reloading {
                        "Reloading model…"
                    } else if cpu_only {
                        "CPU profile fixed for this launch"
                    } else {
                        "Reload selected model"
                    };
                    this.toolbar_menu = Some(Popup::open(
                        event.position(),
                        this.options_focus.clone(),
                        window,
                        cx,
                        |panel| &mut panel.toolbar_menu,
                        |menu| {
                            menu.accessibility_label("Assistant actions").item(
                                PopupMenuItem::new(label)
                                    .disabled(controls_locked || !can_pick_model)
                                    .on_click(move |_, _, cx| {
                                        owner
                                            .update(cx, |panel, cx| {
                                                panel.reload_selected_profile(cx)
                                            })
                                            .ok();
                                    }),
                            )
                        },
                    ));
                }),
            );
        let zoom = Button::new("assistant-zoom-btn")
            .ghost()
            .small()
            .icon(if self.zoomed {
                Glyph::Minimize
            } else {
                Glyph::Maximize
            })
            .tooltip(if self.zoomed {
                "Restore Assistant panel"
            } else {
                "Maximize Assistant panel"
            })
            .on_click(cx.listener(|_this, _, _, cx| {
                cx.emit(ToggleAssistantZoomRequested);
            }));

        let enter_toggle = Checkbox::new("enter-toggle")
            .label("Enter to submit")
            .checked(enter_to_submit)
            .tooltip(COMPOSER_SHORTCUTS)
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.enter_to_submit = *checked;
                this.input_field
                    .update(cx, |field, cx| field.set_submit_on_enter(*checked, cx));
                cx.notify();
            }));
        let button = Button::new("send-btn");
        let send_button = if streaming {
            button
                .danger()
                .label("Stop")
                .tooltip("Stop response")
                .on_click(cx.listener(|this, _, _, cx| this.stop_stream(cx)))
        } else if profile_reloading {
            button.label("Loading…").disabled(true)
        } else if connecting {
            button.label("Connecting…").disabled(true)
        } else if !has_provider && cpu_only {
            button
                .label("Unavailable")
                .tooltip("Restart to requalify native CPU chat")
                .disabled(true)
        } else if !has_provider && !self.managed_demand {
            button
                .label("Connect")
                .tooltip("Connect the Assistant")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectRequested)))
        } else {
            button
                .primary()
                .icon(Glyph::Send)
                .accessibility_label("Send")
                .tooltip(COMPOSER_SHORTCUTS)
                .on_click(cx.listener(|this, _, _, cx| this.do_send(cx)))
        };
        let root = div()
            .id("chat-panel")
            .key_context("AssistantPanel")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .min_h_0()
            .bg(rgb(0x181825))
            // A one-pixel width change on focus can rewrap a long block
            // by hundreds of pixels between clicks.
            .border_1()
            .border_color(rgb(0x313244))
            .when(panel_focused, |panel| panel.border_color(rgba(0xb4befeff)));
        if let Some(page) = &self.macro_page {
            return root.child(self.macro_view(page, cx));
        }
        let root = root
            // ── Header: chat history selector ────────────────────────────────
            .child(
                div()
                    .id("chat-header")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .border_b_1()
                    .border_color(rgb(0x313244))
                    .child(
                        div()
                            .id("history-selector-row")
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .h(theme.metrics.panel_header_height)
                            .px_3()
                            .gap(px(theme.metrics.space_2))
                            .child(history)
                            .child(new_chat)
                            .child(Button::new("macros-btn").small().label("Macros").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.history_dropdown_open = false;
                                    this.macro_page = Some(macros::Page::Library);
                                    cx.notify();
                                }),
                            ))
                            .child(div().flex_1())
                            .child(options)
                            .child(zoom),
                    )
                    .when(history_dropdown_open, |header| {
                        header.child(
                            div()
                                .id("history-dropdown")
                                .role(gpui::Role::List)
                                .flex()
                                .flex_col()
                                .flex_none()
                                .w_full()
                                .bg(rgb(0x313244))
                                .border_1()
                                .border_color(rgb(0x45475a))
                                .rounded(px(3.0))
                                .mt_1()
                                .h(px(200.0))
                                .overflow_hidden()
                                .child({
                                    let mut el = history_list_el;
                                    el.style().flex_grow = Some(1.0);
                                    el.style().flex_shrink = Some(1.0);
                                    el.style().flex_basis = Some(relative(0.).into());
                                    el
                                }),
                        )
                    }),
            )
            // ── Message area (virtualized list) ──────────────────────────────
            .child({
                let width = window
                    .use_keyed_state("transcript-width", cx, |_, _| std::cell::Cell::new(px(0.)));
                let transcript = self.transcript.clone();
                let mut msg_area = div()
                    // GPUI discards even the unmeasured height hints on width
                    // changes. Reapply them after layout without losing the reader.
                    .on_children_prepainted(move |bounds, _, cx| {
                        let next = bounds[0].size.width;
                        let old = width.read(cx).replace(next);
                        if old != next && old > px(0.) && next > px(0.) {
                            transcript.update(cx, |state, cx| {
                                let anchor = state.logical_scroll_top();
                                state.reset(state.item_count(), cx);
                                state.scroll_to_offset(anchor, cx);
                            });
                        }
                    })
                    .id("chat-messages")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            if this.history_dropdown_open {
                                this.history_dropdown_open = false;
                                cx.notify();
                            }
                        }),
                    )
                    .child({
                        let mut el = list_el;
                        el.style().flex_grow = Some(1.0);
                        el.style().flex_shrink = Some(1.0);
                        el.style().flex_basis = Some(relative(0.).into());
                        el
                    });
                if streaming {
                    msg_area = msg_area.child(
                        div()
                            .id("streaming-indicator")
                            .flex_none()
                            .px_2()
                            .py_1()
                            .text_sm()
                            .text_color(rgba(0xf9e2afff))
                            .child("Generating…"),
                    );
                }
                msg_area.style().flex_grow = Some(1.0);
                msg_area.style().flex_shrink = Some(1.0);
                msg_area.style().flex_basis = Some(relative(0.).into());
                msg_area.test_support()
            })
            // ── Input area ───────────────────────────────────────────────────
            .child(
                div()
                    .id("chat-input-area")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .border_t_1()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            if this.history_dropdown_open {
                                this.history_dropdown_open = false;
                                cx.notify();
                            }
                        }),
                    )
                    // Right-click anywhere in the input area opens the context
                    // menu. Copy text = current selection in the input field (or
                    // empty, leaving only Paste useful). Message rows install
                    // their own Right handler that captures per-row text.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let text = this.input_field.read(cx).selected_text(cx);
                            this.open_clipboard_menu(event.position, text, window, cx);
                        }),
                    )
                    .border_color(rgb(0x313244))
                    .px_2()
                    .py_1()
                    .gap(px(4.0))
                    .child(
                        div()
                            .debug_selector(|| "enter-toggle".into())
                            .child(enter_toggle),
                    )
                    .child(
                        div()
                            .id("input-row")
                            .flex()
                            .flex_row()
                            .items_end()
                            .gap(px(4.0))
                            .child({
                                let mut field_container = div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(self.input_field.clone());
                                field_container.style().flex_grow = Some(1.0);
                                field_container.style().flex_shrink = Some(1.0);
                                field_container.style().flex_basis = Some(relative(0.).into());
                                field_container
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .debug_selector(|| "send-btn".into())
                                    .child(send_button),
                            ),
                    )
                    .when_some(self.composer_notice.as_ref(), |el, notice| {
                        el.child(match notice {
                            ComposerNotice::Profile(text) => div()
                                .id("profile-note")
                                .text_sm()
                                .text_color(theme.colors.text_muted)
                                .child(text.clone()),
                            ComposerNotice::Error(err) | ComposerNotice::ReopenChat(err) => div()
                                .id("connect-error")
                                .text_base()
                                .text_color(theme.colors.danger)
                                .child(err.clone()),
                        })
                    })
                    .when(profile_reloading, |el| {
                        el.child(
                            div()
                                .id("profile-reloading")
                                .text_sm()
                                .text_color(rgba(0xf9e2afff))
                                .child("Loading the selected Assistant model…"),
                        )
                    })
                    .when_some(profile_reload_error, |el, err| {
                        el.child(
                            div()
                                .id("profile-reload-error")
                                .debug_selector(|| "profile-reload-error".into())
                                .text_sm()
                                .text_color(rgba(0xf38ba8ff))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .id("model-selector-row")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .w_full()
                            .children(profile)
                            .child(model)
                            .child(thinking),
                    ),
            );
        let root = root.when_some(
            self.context_menu.as_ref().or(self.toolbar_menu.as_ref()),
            |root, menu| root.child(menu.layer(window)),
        );

        self.last_render_us = render_start.elapsed().as_micros() as u64;
        root
    }
}
