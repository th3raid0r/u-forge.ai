use super::*;
use gpui::{TestAppContext, VisualTestContext, base::text::TextViewState, size};

const ENCOUNTER: &str = "# Café 🧙\n\n**Owl** and *wolf*\n\n- `tracks`\n- fog\n\n> Listen\n\n| Roll | Encounter | Clue | Weather | Destination |\n|---|---|---|---|---|\n| 1 | White stag | Prints | Storm | Frostwatch |\n\n```unknown-realm\n    λ = 42\n```\n";

fn offline_panel(
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, Entity<ChatPanel>, &mut VisualTestContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let panel = cx.new(|cx| ChatPanel::new("Offline".into(), dir.path(), runtime, false, cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    (dir, panel, cx)
}

fn answer(panel: &Entity<ChatPanel>, cx: &mut VisualTestContext) -> Entity<TextViewState> {
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        panel.messages[1]
            .read(cx)
            .document()
            .expect("visible completed row")
    })
}

// Check what Kit actually painted, not just the selection returned to Copy.
// Use interior caret positions to avoid rounding at glyph edges.
fn highlighted(doc: &Entity<TextViewState>, offset: usize, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        let point = doc
            .read(cx)
            .bounds_for_source_offset(offset, Default::default())
            .unwrap()
            .center()
            .scale(window.scale_factor());
        let color = gpui::base::Theme::global(cx).tokens.colors.selection;
        window.painted_quads().iter().any(|quad| {
            quad.background.as_solid() == Some(color)
                && quad.bounds.contains(&point)
                && quad.content_mask.bounds.contains(&point)
        })
    })
}

#[gpui::test]
fn streaming_select_all_stops_at_the_original_end(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    panel.update(cx, |panel, cx| {
        panel.push_text_message(ChatMessageRole::User, "other".into(), cx);
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta("**Café 🧙**".into()), cx);
    });
    let doc = answer(&panel, cx);
    doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    let check = |cx: &mut VisualTestContext| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("Café 🧙")
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".into()));
    };
    check(cx);
    cx.run_until_parked();
    assert!(highlighted(&doc, "**Ca".len(), cx));
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(ChatRunEvent::TextDelta(" continued".into()), cx);
    });
    cx.run_until_parked();
    assert_eq!(answer(&panel, cx), doc);
    doc.read_with(cx, |doc, _| {
        assert_eq!(doc.rendered_text().as_str(), "Café 🧙 continued\n");
    });
    cx.simulate_keystrokes("ctrl-c");
    check(cx);
    copy_button(cx, 1);
    check(cx);
    assert!(highlighted(&doc, "**Ca".len(), cx));
    assert!(!highlighted(&doc, "**Café 🧙** con".len(), cx));
    let pos = doc.read_with(cx, |doc, _| doc.bounds().center());
    cx.simulate_mouse_down(pos, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(pos, gpui::MouseButton::Right, Default::default());
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(ChatRunEvent::TextDelta(" again".into()), cx);
    });
    cx.run_until_parked();
    crate::ui::click_control(cx, "Copy");
    check(cx);
    cx.simulate_click(pos, Default::default());
    copy_button(cx, 1);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("**Café 🧙** continued again")
    );
}

#[gpui::test]
fn streaming_drag_anchors_the_second_occurrence_through_reflow(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let prefix = "**echo 🧙 echo";
    panel.update(cx, |panel, cx| {
        panel.push_text_message(ChatMessageRole::Assistant, "other".into(), cx);
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta(prefix.into()), cx);
        cx.notify();
    });
    let doc = answer(&panel, cx);
    doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.run_until_parked();
    let (start, end) = doc.read_with(cx, |doc, _| {
        let start = doc
            .bounds_for_source_offset(prefix.rfind("echo").unwrap(), Default::default())
            .unwrap()
            .center();
        (start, gpui::point(doc.bounds().right() - px(2.), start.y))
    });
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_move(end, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    let check = |cx: &mut VisualTestContext| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".into()));
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("echo")
        );
    };
    check(cx);
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(ChatRunEvent::TextDelta("** and echo again".into()), cx);
        panel.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success { full_text: None }),
            cx,
        );
    });
    cx.simulate_resize(size(px(325.), px(720.)));
    cx.run_until_parked();
    check(cx);
    assert_eq!(answer(&panel, cx), doc);
    assert!(!highlighted(&doc, "**ec".len(), cx));
    assert!(highlighted(&doc, "**echo 🧙 ec".len(), cx));
    assert!(!highlighted(&doc, "**echo 🧙 echo** and ec".len(), cx));
    copy_button(cx, 1);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("echo")
    );
    copy_button(cx, 0);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("other")
    );
}

#[gpui::test]
fn streamed_encounter_matches_one_shot_history(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    panel.update(cx, |panel, cx| {
        panel.push_text_message(ChatMessageRole::User, "**literal**".into(), cx);
        panel.start_pending_assistant(cx);
        panel.run_reducer.begin();
        cx.notify();
    });
    cx.run_until_parked();
    let mut source = ENCOUNTER.to_owned();
    source.push_str("\n[visit](https://example.invalid/)\n");
    let mut start = 0;
    let mut retained = None;
    for end in [
        "**Ow",
        "- `tra",
        "|---|---",
        "White st",
        "```unk",
        "λ =",
        "[visit](https:",
    ]
    .map(|part| source.find(part).unwrap() + part.len())
    .into_iter()
    .chain([source.len()])
    {
        panel.update(cx, |panel, cx| {
            panel.apply_run_event(ChatRunEvent::TextDelta(source[start..end].into()), cx);
        });
        let doc = answer(&panel, cx);
        assert_eq!(&doc, retained.get_or_insert_with(|| doc.clone()));
        doc.read_with(cx, |doc, _| {
            assert_eq!(doc.rendered_text().source(), &source[..end])
        });
        panel.read_with(cx, |panel, cx| {
            let row = panel.messages[1].read(cx);
            assert_eq!(row.copy_text_for_context(cx), &source[..end]);
            assert_eq!(row.to_stored().text, &source[..end]);
        });
        start = end;
    }
    let doc = retained.unwrap();
    let rendered = doc.read_with(cx, |doc, _| doc.rendered_text().as_str().to_owned());
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success {
                full_text: Some(source.clone()),
            }),
            cx,
        );
        assert_eq!(panel.messages[1].read(cx).document(), Some(doc));
        let id = panel.current_session_id.clone().unwrap();
        panel.new_session(cx);
        panel.load_session(&id, cx);
        assert_eq!(panel.turn_history(cx)[1].content, source);
    });
    answer(&panel, cx).read_with(cx, |doc, _| {
        assert_eq!(doc.rendered_text().as_str(), rendered);
        assert_eq!(doc.rendered_text().source(), source);
    });
}

#[gpui::test]
fn outstanding_append_cannot_repopulate_deleted_or_retried_rows(cx: &mut TestAppContext) {
    let (dir, panel, cx) = offline_panel(cx);
    let graph = KnowledgeGraph::new(dir.path()).unwrap();
    for retry in [false, true] {
        panel.update(cx, |panel, cx| {
            panel.new_session(cx);
            let user = panel.push_text_message(ChatMessageRole::User, "ask".into(), cx);
            user.update(cx, |user, _| {
                user.mutation_run = Some(graph.begin_mutation_run(None, true).unwrap())
            });
            panel.run_reducer.begin();
            panel.apply_run_event(ChatRunEvent::TextDelta("# Old".into()), cx);
            cx.notify();
        });
        let old = answer(&panel, cx);
        let (id, saved) = panel.update(cx, |panel, cx| {
            panel.apply_run_event(ChatRunEvent::TextDelta("\n\n**pending**".repeat(500)), cx);
            assert_eq!(old.read(cx).rendered_text().source(), "# Old");
            panel.stop_stream(cx);
            if retry {
                panel.chat_provider = Some(LemonadeChatProvider::new(
                    "http://127.0.0.1:1/v1",
                    "offline",
                ));
                panel.begin_capability_initialization();
                panel.retry_message(panel.messages[1].entity_id(), cx);
                assert!(panel.queued_send.is_some());
                panel.stop_stream(cx);
                assert_eq!(panel.messages[1].read(cx).text(), "[Cancelled]");
            } else {
                panel.delete_message_at(1, cx);
                assert_eq!(panel.messages.len(), 1);
            }
            let id = panel.current_session_id.clone().unwrap();
            panel.new_session(cx);
            let saved = ChatHistoryStore::open(dir.path())
                .unwrap()
                .load_messages(&id)
                .unwrap();
            (id, saved)
        });
        cx.run_until_parked();
        // Keep the detached document alive so the late result actually lands.
        assert!(old.read_with(cx, |doc, _| doc.rendered_text().source().len() > 4096));
        panel.update(cx, |panel, cx| {
            assert!(panel.messages.is_empty());
            panel.load_session(&id, cx);
            assert_eq!(panel.messages.len(), if retry { 2 } else { 1 });
            assert_eq!(
                panel
                    .messages
                    .iter()
                    .map(|row| row.read(cx).to_stored())
                    .collect::<Vec<_>>(),
                saved
            );
        });
    }
}

#[gpui::test]
fn encounter_round_trips_and_reflows_offline(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    cx.simulate_resize(size(px(800.), px(1400.)));
    panel.update(cx, |panel, cx| {
        panel.push_text_message(ChatMessageRole::User, "**literal**".into(), cx);
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta(ENCOUNTER.into()), cx);
        assert!(panel.messages[1].read(cx).answer_source().is_none());
        panel.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success { full_text: None }),
            cx,
        );
        assert!(panel.messages[1].read(cx).document().is_none());
    });
    let first = answer(&panel, cx);
    let rendered = first.read_with(cx, |doc, _| doc.rendered_text().as_str().to_owned());
    assert!(
        rendered.contains("Café 🧙") && rendered.contains("    λ = 42"),
        "{rendered:?}"
    );
    assert!(!rendered.contains("**") && !rendered.contains("```") && !rendered.contains("# "));
    panel.update(cx, |panel, cx| {
        let id = panel.current_session_id.clone().unwrap();
        panel.new_session(cx);
        panel.load_session(&id, cx);
        assert!(panel.messages[0].read(cx).answer_source().is_none());
        let row = panel.messages[1].read(cx);
        assert!(row.document().is_none());
        assert_eq!(row.copy_text_for_context(cx), ENCOUNTER);
        assert_eq!(panel.turn_history(cx)[1].content, ENCOUNTER);
    });
    let restored = answer(&panel, cx);
    assert_ne!(restored, first);
    restored.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    for (width, font, scale) in [(320., 16., 1.), (800., 20., 1.5)] {
        cx.simulate_scale_factor_change(scale);
        cx.simulate_resize(size(px(width), px(1400.)));
        cx.update(|window, cx| {
            UiTheme::set_sizes(cx, 16., font);
            window.refresh();
        });
        assert_eq!(answer(&panel, cx), restored);
        let roll = restored.read_with(cx, |doc, _| {
            assert_eq!(doc.rendered_text().as_str(), rendered);
            assert!(doc.bounds().size.width <= px(width));
            let at = |s| {
                doc.bounds_for_source_offset(ENCOUNTER.find(s).unwrap(), Default::default())
                    .unwrap()
            };
            let title = at("Café");
            let body = at("Owl");
            assert!(title.size.height > body.size.height, "{title:?} {body:?}");
            assert!(at("Roll").top() < at("White").top());
            assert!(at("White").top() < at("λ").top());
            at("Roll").center()
        });
        if width == 320. {
            cx.simulate_event(gpui::ScrollEvent {
                position: roll,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(-800.), px(0.))),
                ..Default::default()
            });
            cx.run_until_parked();
            restored.read_with(cx, |doc, _| {
                let at = |s| {
                    doc.bounds_for_source_offset(ENCOUNTER.find(s).unwrap(), Default::default())
                        .unwrap()
                        .center()
                };
                assert!(at("Roll").x < roll.x);
                assert!(doc.bounds().contains(&at("Frostwatch")));
            });
        }
    }
}

#[gpui::test]
fn script_links_reopen_asterion_and_reuse_the_exact_draft(cx: &mut TestAppContext) {
    use crate::{panel_contracts::PanelId, startup_tests::FakeLemonade, ui::click_control};
    use serde_json::json;
    use u_forge_core::ObjectId;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("test.toml");
    let graph = KnowledgeGraph::new(config.with_extension("db")).unwrap();
    let starter = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../defaults/example_data/asterion"
    );
    futures::executor::block_on(u_forge_core::setup_and_index(
        &graph,
        &format!("{starter}/ontology"),
        &format!("{starter}/manifest.json"),
    ))
    .unwrap();
    let mut duplicate = graph.find_by_name("actor", "Rhea Olos").unwrap().remove(0);
    let rhea = duplicate.id;
    duplicate.id = ObjectId::new_v4();
    let other = graph.add_object(duplicate).unwrap();
    let recycler = graph.find_by_name("place", "The Recycler Core").unwrap()[0].id;
    drop(graph);

    cx.update(UiTheme::init);
    let server = FakeLemonade::fresh();
    let app = server.desktop(&config, cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(app.clone(), window, cx));
    cx.simulate_resize(size(px(1600.), px(1200.)));
    let (panel, editor) = app.update(cx, |app, cx| {
        app.dock_state.activate_panel(PanelId::Assistant);
        app.dock_state.toggle_zoom(PanelId::Assistant);
        app.sync_dock_presentational_state(cx);
        cx.notify();
        (app.chat_panel.clone(), app.node_editor.clone())
    });
    let missing = ObjectId::new_v4();
    let result = json!({
        "value": json!({"sourceIds":{"Rhea Olos":rhea,"The Recycler Core":recycler,"Gone":missing},"key":"fix-recycler"}).to_string(),
        "committed":[], "refused":[]
    }).to_string();
    let answer = format!(
        "Rhea Olos (0000…) works at the Recycler Core.\n\nScript sources:\n- The Recycler Core: `{recycler}`\n- Gone: `{missing}`\n- Rhea Olos: `{rhea}`"
    );
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(
            ChatMessageRole::User,
            format!("Find Rhea Olos. Not {other}"),
            cx,
        );
        p.run_reducer.begin();
        p.apply_run_event(
            ChatRunEvent::ToolCallStart {
                internal_id: "call".into(),
                name: "run_js".into(),
                args_display: "{}".into(),
            },
            cx,
        );
        p.apply_run_event(
            ChatRunEvent::ToolResult {
                internal_id: "call".into(),
                content: result.clone(),
            },
            cx,
        );
        p.apply_run_event(ChatRunEvent::TextDelta(answer.clone()), cx);
        p.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success { full_text: None }),
            cx,
        );
        p.current_session_id.clone().unwrap()
    });
    cx.run_until_parked();
    let follow = |cx: &mut VisualTestContext, name: &str, id: ObjectId, expanded: bool| {
        let label = format!("Open {name} · {id} in Details");
        let point = cx.update(|window, _| {
            let row = if expanded { 1usize } else { 2 };
            let row =
                gpui::base::test_support::find(window, &[], &("msg-row", row).into()).unwrap();
            let link = |id| {
                gpui::base::test_support::find(
                    window,
                    row.path(),
                    &format!("chat-reference-{id}").into(),
                )
            };
            assert!(link(other).is_none() && link(missing).is_none());
            let target = link(id).expect("entity link in the requested message");
            assert_eq!(target.role(), Some(gpui::Role::Link));
            assert_eq!(target.label(), Some(label.as_str()));
            assert!(target.visible());
            target.bounds().center()
        });
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            assert_eq!(app.dock_state.zoomed_panel(), None);
            assert!(app.dock_state.is_panel_active(PanelId::Details));
            let editor = app.node_editor.read(cx);
            assert_eq!(editor.tabs[editor.active_tab.unwrap()].node_id, id);
        });
    };
    follow(cx, "Rhea Olos", rhea, false);
    let field = editor.read_with(cx, |p, _| p.tabs[0].field_entities["name"].clone());
    cx.update(|window, cx| field.focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Unsaved Rhea Olos");
    for reopened in [false, true] {
        if reopened {
            panel.update(cx, |p, cx| {
                p.new_session(cx);
                p.load_session(&session, cx);
            });
            cx.run_until_parked();
        }
        panel.read_with(cx, |p, cx| {
            let row = p.messages[2].read(cx);
            assert_eq!(row.to_stored().text, answer);
            assert_eq!(
                row.document().unwrap().read(cx).rendered_text().source(),
                "Rhea Olos (0000…) works at the Recycler Core."
            );
        });
        follow(cx, "The Recycler Core", recycler, false);
        follow(cx, "Rhea Olos", rhea, false);
        click_control(cx, "run_js");
        follow(cx, "The Recycler Core", recycler, true);
        follow(cx, "Rhea Olos", rhea, true);
        click_control(cx, "Collapse tool details");
        panel.read_with(cx, |p, cx| {
            assert!(
                p.messages[1]
                    .read(cx)
                    .to_stored()
                    .tool_call
                    .unwrap()
                    .collapsed
            );
        });
        editor.read_with(cx, |editor, cx| {
            assert_eq!(editor.tabs.len(), 2);
            assert!(editor.tabs[0].dirty);
            assert_eq!(editor.tabs[0].field_entities["name"], field);
            assert_eq!(field.read(cx).value(cx), "Unsaved Rhea Olos");
        });
        panel.read_with(cx, |p, cx| {
            assert_eq!(p.current_session_id.as_ref(), Some(&session));
            assert_eq!(
                p.messages[1].read(cx).copy_text(),
                format!("run_js\nArgs:\n{{}}\nResult:\n{result}")
            );
        });
        copy_button(cx, 2);
        assert_eq!(
            cx.read_from_clipboard().unwrap().text(),
            Some(answer.clone())
        );
    }

    // Deletion invalidates even the cached dock. Keep the original citation.
    app.read_with(cx, |app, _| {
        app.state.graph.delete_object(recycler).unwrap()
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    cx.update(|window, _| {
        let link = |id| {
            gpui::base::test_support::find(window, &[], &format!("chat-reference-{id}").into())
        };
        assert!(link(recycler).is_none() && link(rhea).is_some());
    });
    copy_button(cx, 2);
    assert_eq!(cx.read_from_clipboard().unwrap().text(), Some(answer));
}

fn copy_button(cx: &mut VisualTestContext, index: usize) {
    let pos = cx.update(|window, _| {
        gpui::base::test_support::find(window, &[], &("copy", index).into())
            .expect("row copy")
            .bounds()
            .center()
    });
    cx.simulate_click(pos, Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn copy_is_row_local_and_uses_the_rendered_selection(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let other = "**other**";
    let source = "# Café 🧙\n\n```odd\n    λ = 42\n```\n";
    for text in [other, source] {
        panel.update(cx, |panel, cx| {
            panel.run_reducer.begin();
            panel.apply_run_event(
                ChatRunEvent::Terminal(ChatRunTerminal::Success {
                    full_text: Some(text.into()),
                }),
                cx,
            );
        });
    }
    let doc = answer(&panel, cx);
    let pos = cx.update(|window, cx| {
        doc.read(cx).focus_handle().clone().focus(window, cx);
        doc.read(cx).bounds().center()
    });
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    let selection = doc.read_with(cx, |doc, _| doc.selected_text());
    assert!(
        selection.contains("Café 🧙")
            && selection.contains("    λ = 42")
            && !selection.contains("# "),
        "{selection:?}"
    );
    let check = |cx: &mut VisualTestContext, expected: &str| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(expected)
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".into()));
    };
    check(cx, &selection);
    cx.simulate_mouse_down(pos, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(pos, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    crate::ui::click_control(cx, "Copy");
    check(cx, &selection);
    doc.update(cx, |doc, cx| doc.select_all(cx));
    copy_button(cx, 1);
    check(cx, &selection);
    doc.update(cx, |doc, cx| doc.select_all(cx));
    copy_button(cx, 0);
    check(cx, other);
    doc.update(cx, |doc, cx| doc.clear_selection(cx));
    copy_button(cx, 1);
    check(cx, source);

    // A real drag inside the fence must not lose leading code spaces.
    doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.run_until_parked();
    let (start, end) = doc.read_with(cx, |doc, _| {
        let at = |s| {
            doc.bounds_for_source_offset(source.find(s).unwrap(), Default::default())
                .unwrap()
                .center()
        };
        (at("    λ"), at(" = 42"))
    });
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_move(end, gpui::MouseButton::Left, Default::default());
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-c");
    check(cx, "    λ");
    copy_button(cx, 1);
    check(cx, "    λ");
}

// Match the workspace's always-mounted, cached right dock. Only the outer
// clip changes on hide; changing the width of the inner view causes reflow.
struct Dock {
    panel: Entity<ChatPanel>,
    open: bool,
    width: f32,
}

impl Render for Dock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .h_full()
            .overflow_hidden()
            .w(px(if self.open { self.width } else { 0. }))
            .when(!self.open, |outer| outer.invisible())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(px(self.width))
                    .overflow_hidden()
                    .child(
                        gpui::AnyView::from(self.panel.clone())
                            .cached(gpui::StyleRefinement::default().size_full()),
                    ),
            )
    }
}

fn reveal_row(
    list: &Entity<MessageScrollerState>,
    item_ix: usize,
    offset_in_item: Pixels,
    cx: &mut VisualTestContext,
) {
    let offset = gpui::ListOffset {
        item_ix,
        offset_in_item,
    };
    assert!(list.update(cx, |state, cx| state.scroll_to_offset(offset, cx)));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn transcript_scrollbar_reaches_unseen_history(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let list = panel.update(cx, |panel, cx| {
        for i in 0..300 {
            panel.push_text_message(ChatMessageRole::User, format!("Message {i}"), cx);
        }
        panel.reset_transcript(cx);
        cx.notify();
        panel.transcript.clone()
    });
    cx.run_until_parked();
    cx.simulate_resize(size(px(900.), px(700.)));
    cx.run_until_parked();
    assert!(list.read_with(cx, |state, _| state.is_following_tail()));
    let last = row_bounds(cx, 299).unwrap();
    let thumb = gpui::point(
        last.right() + gpui::component::scroll::Scrollbar::width() / 2.,
        last.bottom() - px(6.),
    );
    let top = gpui::point(thumb.x, px(0.));
    let left = MouseButton::Left;
    let mods = gpui::Modifiers::none();
    cx.simulate_mouse_move(thumb, None, mods);
    cx.run_until_parked();
    cx.simulate_mouse_down(thumb, left, mods);
    cx.simulate_mouse_move(top, Some(left), mods);
    cx.simulate_mouse_up(top, left, mods);
    cx.run_until_parked();
    assert_eq!(list.read_with(cx, |s, _| s.logical_scroll_top().item_ix), 0);
    assert!(row_bounds(cx, 0).is_some());
    cx.simulate_resize(size(px(600.), px(700.)));
    cx.run_until_parked();
    assert_eq!(list.read_with(cx, |s, _| s.logical_scroll_top().item_ix), 0);
}

#[gpui::test]
fn thinking_controls_follow_the_viewport_and_double_click_folds_in_place(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let (thinking, list) = panel.update(cx, |panel, cx| {
        let row = panel.push_text_message(
            ChatMessageRole::Thinking,
            "one\ntwo\nthree\nfour\nfive".into(),
            cx,
        );
        for i in 0..30 {
            panel.push_text_message(ChatMessageRole::User, format!("Message {i}"), cx);
        }
        cx.notify();
        (row, panel.transcript.clone())
    });
    cx.run_until_parked();
    reveal_row(&list, 0, px(0.), cx);
    let controls = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter(|el| el.label() == Some("Collapse thinking"))
                .map(|el| el.bounds())
                .collect::<Vec<_>>()
        })
    };
    // Apply the body height measured on prepaint, then the edge controls.
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    crate::ui::click_control(cx, "Thinking");
    settle(cx);
    let short = row_bounds(cx, 0).unwrap();
    let buttons = controls(cx);
    assert_eq!(buttons.len(), 1);
    assert!(buttons[0].top() > short.center().y);
    thinking.update(cx, |row, cx| {
        row.append_text(&"\nmore reasoning".repeat(100), cx)
    });
    cx.run_until_parked();
    settle(cx);
    let buttons = controls(cx);
    assert_eq!(buttons.len(), 2);
    let row = row_bounds(cx, 0).unwrap();
    assert!(buttons.iter().any(|b| b.bottom() < row.center().y));
    assert!(buttons.iter().any(|b| b.top() > row.center().y));

    // Same message, but now the whole block fits and only needs a footer.
    cx.simulate_resize(size(px(760.), row.size.height + px(300.)));
    settle(cx);
    assert_eq!(controls(cx).len(), 1);
    cx.simulate_resize(size(px(760.), px(800.)));
    settle(cx);
    assert_eq!(controls(cx).len(), 2);
    let row = row_bounds(cx, 0).unwrap();
    reveal_row(&list, 0, row.size.height / 2., cx);
    let position = gpui::point(row.center().x, row.top() + px(100.));
    cx.simulate_click(position, Default::default());
    cx.run_until_parked();
    assert_eq!(controls(cx).len(), 2);
    assert_eq!(
        row_bounds(cx, 0).unwrap().size,
        row.size,
        "focus must not rewrap the block"
    );
    let second_click = |cx: &mut VisualTestContext, position| {
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers: gpui::Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            modifiers: gpui::Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
        });
        cx.run_until_parked();
    };
    second_click(cx, position);
    assert!(controls(cx).is_empty());
    let folded = row_bounds(cx, 0).unwrap();
    assert!(folded.bottom() > row.top() && folded.size.height < px(100.));

    // A double-click on the folded header should expand only once.
    cx.simulate_click(folded.center(), Default::default());
    cx.run_until_parked();
    second_click(cx, folded.center());
    settle(cx);
    assert_eq!(controls(cx).len(), 2);

    reveal_row(&list, 0, row.size.height - px(150.), cx);
    let bottom = controls(cx)
        .into_iter()
        .find(|b| b.top() > row.top())
        .unwrap();
    cx.simulate_click(bottom.center(), Default::default());
    cx.run_until_parked();
    assert!(controls(cx).is_empty());
    assert!(row_bounds(cx, 0).unwrap().bottom() > row.top());
}

#[gpui::test]
fn pending_replacement_preserves_reader_and_bottom(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let list = panel.update(cx, |panel, cx| {
        for i in 0..60 {
            panel.push_text_message(ChatMessageRole::User, format!("Message {i}"), cx);
        }
        panel.transcript.clone()
    });
    for pinned in [true, false] {
        for event in [
            ChatRunEvent::ReasoningDelta("thinking".into()),
            ChatRunEvent::ToolCallStart {
                internal_id: "1".into(),
                name: "search".into(),
                args_display: "{}".into(),
            },
        ] {
            panel.update(cx, |panel, cx| {
                panel.streaming = true;
                panel.run_reducer.begin();
                panel.start_pending_assistant(cx);
                cx.notify();
            });
            cx.run_until_parked();
            if !pinned {
                reveal_row(&list, 3, px(5.), cx);
            }
            let before = row_bounds(cx, 3);
            panel.update(cx, |panel, cx| {
                panel.apply_run_event(event, cx);
            });
            cx.run_until_parked();
            if pinned {
                list.read_with(cx, |state, _| {
                    assert!(state.is_following_tail());
                    assert_eq!(state.logical_scroll_top().item_ix, state.item_count());
                });
            } else {
                assert_eq!(
                    list.read_with(cx, |state, _| state.logical_scroll_top().item_ix),
                    3
                );
                assert_eq!(row_bounds(cx, 3).unwrap().origin, before.unwrap().origin);
            }
            panel.update(cx, |panel, cx| {
                panel.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::Success { full_text: None }),
                    cx,
                );
            });
        }
    }
}

#[gpui::test]
fn selecting_history_releases_offscreen_streamed_selection(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let list = panel.update(cx, |panel, cx| {
        for i in 0..60 {
            let row =
                panel.push_text_message(ChatMessageRole::Assistant, format!("Message {i}"), cx);
            row.update(cx, |row, cx| row.finish_answer(row.text().len(), cx));
        }
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta("**First**".into()), cx);
        panel.transcript.clone()
    });
    cx.run_until_parked();
    let doc = panel.read_with(cx, |panel, cx| {
        panel.messages[60].read(cx).document().unwrap()
    });
    doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.run_until_parked();
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(ChatRunEvent::TextDelta(" more".into()), cx);
    });
    cx.run_until_parked();
    assert!(highlighted(&doc, 4, cx));
    let reveal = |ix, cx: &mut VisualTestContext| reveal_row(&list, ix, px(0.), cx);
    reveal(0, cx);
    assert!(row_bounds(cx, 60).is_none());
    let other = panel.read_with(cx, |panel, cx| {
        panel.messages[1].read(cx).document().unwrap()
    });
    other.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.run_until_parked();
    cx.simulate_click(
        other.read_with(cx, |doc, _| doc.bounds().center()),
        Default::default(),
    );
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap().trim(),
        "Message 1"
    );
    reveal(60, cx);
    assert!(!highlighted(&doc, 4, cx));
    copy_button(cx, 60);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("**First** more")
    );
}

#[gpui::test]
fn delayed_reference_matches_history(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    let prefix = "See [map][id]\n\nNext paragraph.\n\n";
    let definition = "[id]: https://example.invalid/map";
    let source = format!("{prefix}{definition}");
    panel.update(cx, |panel, cx| {
        let history = panel.push_text_message(ChatMessageRole::Assistant, source.clone(), cx);
        history.update(cx, |row, cx| row.finish_answer(source.len(), cx));
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta(prefix.into()), cx);
    });
    let doc = answer(&panel, cx);
    doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(ChatRunEvent::TextDelta(definition.into()), cx);
    });
    cx.run_until_parked();
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success {
                full_text: Some(source),
            }),
            cx,
        );
    });
    assert_eq!(answer(&panel, cx), doc);
    panel.read_with(cx, |panel, cx| {
        let history = panel.messages[0].read(cx).document().unwrap();
        assert_eq!(
            doc.read(cx).rendered_text().as_str(),
            history.read(cx).rendered_text().as_str()
        );
    });
    assert!(highlighted(&doc, 2, cx));
    copy_button(cx, 1);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap().trim_end(),
        "See map\nNext paragraph."
    );
}

#[gpui::test]
fn resolving_link_does_not_select_new_bracket(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    panel.update(cx, |panel, cx| {
        panel.push_text_message(ChatMessageRole::User, "other".into(), cx);
        panel.run_reducer.begin();
        panel.apply_run_event(ChatRunEvent::TextDelta("See [".into()), cx);
    });
    let doc = answer(&panel, cx);
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    panel.update(cx, |panel, cx| {
        panel.apply_run_event(
            ChatRunEvent::TextDelta("[1]](https://example.invalid)".into()),
            cx,
        );
    });
    cx.run_until_parked();
    copy_button(cx, 1);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("See ")
    );
}

#[gpui::test]
fn streaming_respects_the_cached_list_anchor(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let panel = cx.new(|cx| {
        let mut panel = ChatPanel::new("Offline".into(), dir.path(), runtime, false, cx);
        for i in 0..50 {
            let row =
                panel.push_text_message(ChatMessageRole::Assistant, format!("**Message {i}**"), cx);
            row.update(cx, |row, cx| row.finish_answer(row.text().len(), cx));
        }
        panel.run_reducer.begin();
        panel.start_pending_assistant(cx);
        panel
    });
    let dock = cx.new(|_| Dock {
        panel: panel.clone(),
        open: true,
        width: 540.,
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(dock.clone(), window, cx));
    cx.run_until_parked();
    let (list, row) = panel.read_with(cx, |panel, cx| {
        assert!(panel.messages[0].read(cx).document().is_none());
        (
            panel.transcript.clone(),
            panel.pending_assistant.clone().unwrap(),
        )
    });
    let delta = |text: &str, cx: &mut VisualTestContext| {
        panel.update(cx, |panel, cx| {
            panel.apply_run_event(ChatRunEvent::TextDelta(text.into()), cx);
        });
        cx.run_until_parked();
    };
    delta("# Stream\n\n", cx);
    let doc = row.read_with(cx, |row, _| row.document().unwrap());
    let old = doc.read_with(cx, |doc, _| doc.bounds());
    delta(
        &"A long **story** with more text and detail.\n\n".repeat(30),
        cx,
    );
    list.read_with(cx, |state, _| {
        assert!(state.is_following_tail());
        assert_eq!(state.logical_scroll_top().item_ix, state.item_count());
    });
    let new = doc.read_with(cx, |doc, _| doc.bounds());
    assert!(new.size.height > old.size.height);
    assert!(
        (new.bottom() - old.bottom()).abs() < px(1.),
        "{old:?} -> {new:?}"
    );

    let reveal = |ix, cx: &mut VisualTestContext| {
        reveal_row(&list, ix, px(0.), cx);
        row_bounds(cx, ix).unwrap()
    };
    let before = reveal(2, cx);
    delta("## More\n\nMore tokens", cx);
    assert_eq!(row_bounds(cx, 2), Some(before));
    assert_eq!(
        list.read_with(cx, |state, _| state.logical_scroll_top().item_ix),
        2
    );
    panel.read_with(cx, |panel, cx| {
        assert!(panel.messages[25].read(cx).document().is_none())
    });
    let mount = |open, width, cx: &mut VisualTestContext| {
        dock.update(cx, |dock, cx| {
            dock.open = open;
            dock.width = width;
            cx.notify();
        });
        cx.run_until_parked();
    };
    mount(false, 540., cx);
    delta(" while hidden", cx);
    mount(true, 540., cx);
    assert_eq!(row_bounds(cx, 2), Some(before));
    let wide = reveal(50, cx);
    reveal(2, cx);
    assert_eq!(reveal(50, cx), wide);
    cx.update(|_, cx| UiTheme::set_sizes(cx, 16., 20.));
    mount(true, 320., cx);
    let narrow = reveal(50, cx);
    assert!(narrow.size.height > wide.size.height);
    reveal(2, cx);
    assert_eq!(reveal(50, cx), narrow);
    row.read_with(cx, |row, cx| {
        assert_eq!(row.document(), Some(doc.clone()));
        assert_eq!(doc.read(cx).rendered_text().source(), row.text());
    });
}

#[gpui::test]
fn interrupted_fence_never_contains_the_diagnostic(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = offline_panel(cx);
    for terminal in [
        ChatRunTerminal::Cancelled,
        ChatRunTerminal::ProviderFailure("**offline**".into()),
    ] {
        panel.update(cx, |panel, cx| {
            panel.run_reducer.begin();
            let prefix = "```text\n  incomplete";
            panel.apply_run_event(ChatRunEvent::TextDelta(prefix.into()), cx);
            panel.apply_run_event(ChatRunEvent::Terminal(terminal), cx);
            let row = panel.messages.last().unwrap().read(cx);
            assert_eq!(row.answer_source(), Some(prefix));
            let stored = row.to_stored();
            assert!(stored.text.len() > prefix.len());
            let reopened = cx.new(|cx| ChatMessageView::from_stored(stored, None, cx));
            assert_eq!(reopened.read(cx).answer_source(), Some(prefix));
        });
    }
}
