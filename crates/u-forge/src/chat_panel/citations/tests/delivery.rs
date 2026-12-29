use super::*;
use serde_json::json;
use u_forge_agent::{WriteAttempt, WriteOperation, WriteStatus};

fn tool(p: &mut ChatPanel, cx: &mut Context<ChatPanel>, name: &str, content: String) {
    let internal_id = p.messages.len().to_string();
    p.apply_run_event(
        ChatRunEvent::ToolCallStart {
            internal_id: internal_id.clone(),
            name: name.into(),
            args_display: "{}".into(),
        },
        cx,
    );
    p.apply_run_event(
        ChatRunEvent::ToolResult {
            internal_id,
            content,
        },
        cx,
    );
}

fn script(p: &mut ChatPanel, cx: &mut Context<ChatPanel>, value: serde_json::Value) {
    tool(
        p,
        cx,
        "run_js",
        json!({"value":value.to_string(), "committed":[], "refused":[]}).to_string(),
    );
}

fn finish(p: &mut ChatPanel, cx: &mut Context<ChatPanel>, answer: &str, streamed: bool) {
    if streamed {
        let end = answer.find("\n\nScript sources:").unwrap_or(answer.len());
        p.apply_run_event(ChatRunEvent::TextDelta(answer[..end].into()), cx);
        if end < answer.len() {
            p.apply_run_event(ChatRunEvent::TextDelta(answer[end..].into()), cx);
        }
    }
    p.apply_run_event(
        ChatRunEvent::Terminal(ChatRunTerminal::Success {
            full_text: Some(answer.into()),
        }),
        cx,
    );
}

#[gpui::test]
fn script_and_search_answers_follow_the_delivered_evidence(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    for (scripted, streamed) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = tempfile::tempdir().unwrap();
        let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
        let pier = echo("Pier");
        let a = graph.add_object(pier.clone()).unwrap();
        let b = graph.add_object(echo("Ridge")).unwrap();
        let panel = open(cx, dir.path(), &graph);
        panel.update(cx, |p, cx| {
            p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
            p.run_reducer.begin();
            let answer = if scripted {
                script(p, cx, json!({"sourceIds":{"Pier":a,"Ridge":b}}));
                format!("Both.\n\nScript sources:\n- Pier: `{a}`\n- Ridge: `{b}`")
            } else {
                let hits = format!(
                    "FTS search results for \"Echo\" (2 nodes):\n\n\
                     [1] Echo (place) [id: {a}]\n\n[2] Echo (place) [id: {b}]"
                );
                tool(p, cx, "search_fts", hits);
                format!("Pier [id: {a}] and Ridge [id: {b}]")
            };
            graph.delete_object(a).unwrap();
            graph.add_object(pier).unwrap();
            if scripted {
                // An unrelated read does not replace the explicit source map.
                script(p, cx, json!({"id":a,"name":"Replacement"}));
            }
            finish(p, cx, &answer, streamed);
            let session = p.current_session_id.clone().unwrap();
            for reload in [false, true] {
                if reload {
                    p.new_session(cx);
                    p.load_session(&session, cx);
                }
                for row in [&p.messages[1], p.messages.last().unwrap()] {
                    let row = row.read(cx);
                    assert_eq!(p.citation_target(row, a), None);
                    assert!(p.citation_target(row, b).is_some());
                }
                assert_eq!(p.messages.last().unwrap().read(cx).copy_text(), answer);
            }
            // An independent turn may cite the replacement.
            p.push_text_message(ChatMessageRole::User, "Now?".into(), cx);
            p.run_reducer.begin();
            finish(p, cx, &format!("Current [id: {a}]"), false);
            assert!(
                p.citation_target(p.messages.last().unwrap().read(cx), a)
                    .is_some()
            );
        });
    }
}

#[gpui::test]
fn ordinary_echo_links_open_distinct_details_with_independent_tool_fallback(
    cx: &mut TestAppContext,
) {
    use crate::{panel_contracts::PanelId, startup_tests::FakeLemonade, ui::click_control};
    use gpui::{VisualTestContext, size};
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("test.toml");
    std::fs::write(&config, "[chat]\nassistant_mode = \"tool\"\n").unwrap();
    let graph = KnowledgeGraph::new(config.with_extension("db")).unwrap();
    let a = graph.add_object(echo("Iron gate")).unwrap();
    let b = graph.add_object(echo("Salt pier")).unwrap();
    drop(graph);
    cx.update(UiTheme::init);
    let server = FakeLemonade::fresh();
    let app = server.desktop(&config, cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(app.clone(), window, cx));
    cx.simulate_resize(size(px(1600.), px(1200.)));
    let panel = app.update(cx, |app, cx| {
        app.dock_state.activate_panel(PanelId::Assistant);
        app.sync_dock_presentational_state(cx);
        cx.notify();
        app.chat_panel.clone()
    });
    let answer = "Gate [cite: place:echo-north], pier [cite: place:echo-north-2]. Missing [cite: place:gone].";
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which Echo?".into(), cx);
        p.run_reducer.begin();
        tool(p, cx, "search_fts", format!(
            "FTS search results for \"Echo\" (2 nodes):\n\n[1] Echo [North] (place) [id: {a}] [cite: place:echo-north]\n\n[2] Echo [North] (place) [id: {b}] [cite: place:echo-north-2]"
        ));
        finish(p, cx, answer, true);
        p.current_session_id.clone().unwrap()
    });
    cx.run_until_parked();
    let click = |cx: &mut VisualTestContext, index: usize, id: ObjectId| {
        let point = cx.update(|window, _| {
            let row =
                gpui::base::test_support::find(window, &[], &("msg-row", index).into()).unwrap();
            let link = gpui::base::test_support::find(
                window,
                row.path(),
                &format!("chat-reference-{id}").into(),
            )
            .unwrap();
            assert!(link.visible());
            link.bounds().center()
        });
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            assert!(app.dock_state.is_panel_active(PanelId::Details));
            let editor = app.node_editor.read(cx);
            assert_eq!(editor.tabs[editor.active_tab.unwrap()].node_id, id);
        });
    };
    click(cx, 2, a);
    click(cx, 2, b);
    panel.update(cx, |p, cx| {
        p.new_session(cx);
        p.load_session(&session, cx);
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        let row = p.messages[2].read(cx);
        assert_eq!(row.visible_references(), [a, b]);
        assert_eq!(
            row.document().unwrap().read(cx).rendered_text().source(),
            answer
        );
    });
    click(cx, 2, a);
    click_control(cx, "search_fts");
    click(cx, 1, b);
}

#[gpui::test]
fn inline_citations_open_distinct_records_without_repeating_sources(cx: &mut TestAppContext) {
    check_inline_citations(cx, false);
}

#[gpui::test]
fn hybrid_inline_uuids_open_script_and_ordinary_targets(cx: &mut TestAppContext) {
    check_inline_citations(cx, true);
}

fn check_inline_citations(cx: &mut TestAppContext, ordinary_write: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let a = graph.add_object(echo("Iron gate")).unwrap();
    let pier = echo("Salt pier");
    let run = graph.begin_mutation_run(None, true).unwrap();
    let created = graph
        .commit_mutation(
            &run.request(0, "upsert_node", ()).unwrap(),
            &graph.begin_create(pier.clone()),
            &CancellationToken::new(),
        )
        .unwrap();
    let b = created.node;
    let ferry = graph
        .add_object(ObjectMetadata::new("place".into(), "Ferry".into()))
        .unwrap();
    let panel = open(cx, dir.path(), &graph);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    let destination = if ordinary_write {
        format!("id:{b}")
    } else {
        "cite:place:echo-north-2".into()
    };
    let prose = format!(
        "Leave the [pier]({destination}) before the [gate](id:{a}) closes. \
         `[boat](id:{ferry})`"
    );
    let sources = json!({"sourceIds":{"Gate":a,"Ferry":ferry}});
    let answer = format!(
        "{prose}{}",
        u_forge_agent::script_sources(&sources.to_string())
            .unwrap()
            .suffix
    );
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "How do we escape?".into(), cx);
        p.run_reducer.begin();
        script(p, cx, sources);
        if ordinary_write {
            let op = created.operation_id;
            tool(
                p,
                cx,
                "upsert_node",
                format!("Committed {op}. Created node \"Echo [North]\" (place). node_id: {b}. Fields: /name /object_type"),
            );
        }
        finish(p, cx, &answer, true);
        p.current_session_id.clone().unwrap()
    });
    for reopen in [false, true] {
        if reopen {
            panel.update(cx, |p, cx| {
                p.new_session(cx);
                p.load_session(&session, cx);
            });
        }
        cx.run_until_parked();
        let doc = panel.read_with(cx, |p, cx| {
            let row = p.messages.last().unwrap().read(cx);
            assert_eq!(row.copy_text(), answer);
            assert_eq!(p.citation_target(row, b).unwrap().1, "place:echo-north-2");
            row.document().unwrap()
        });
        cx.update(|window, _| {
            let button = |id| {
                gpui::base::test_support::find(window, &[], &format!("chat-reference-{id}").into())
            };
            assert!(button(a).is_none() && button(b).is_none());
            assert!(button(ferry).unwrap().visible(), "code is not a link");
        });
        doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, label: &str, expected| {
            let point = doc.read_with(cx, |doc, _| {
                assert_eq!(doc.rendered_text().source(), prose);
                doc.bounds_for_source_offset(prose.find(label).unwrap() + 2, Default::default())
                    .unwrap()
                    .center()
            });
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            panel.read_with(cx, |p, cx| {
                let selection = p.workspace.as_ref().unwrap().1.read(cx);
                assert_eq!(selection.selected_node_id, Some(expected));
            });
        };
        click(cx, "pier", b);
        click(cx, "gate", a);
        if reopen {
            // The painted link must not open a replacement that reused the UUID.
            graph.delete_object(b).unwrap();
            graph.add_object(pier.clone()).unwrap();
            click(cx, "pier", a);
        }
    }
}

#[gpui::test]
fn script_fallback_skips_links_before_reasoning_only_in_this_answer(cx: &mut TestAppContext) {
    check_split_fallback(cx, true);
}

#[gpui::test]
fn ordinary_fallback_skips_links_before_reasoning_only_in_this_answer(cx: &mut TestAppContext) {
    check_split_fallback(cx, false);
}

fn check_split_fallback(cx: &mut TestAppContext, scripted: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let gate = graph.add_object(echo("Iron gate")).unwrap();
    let pier = graph.add_object(echo("Salt pier")).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "When do we leave?".into(), cx);
        p.run_reducer.begin();
        let (first, last) = if scripted {
            script(p, cx, json!({"sourceIds":{"Gate":gate,"Pier":pier}}));
            (
                format!("The [Gate](id:{gate})"),
                format!(" closes at dusk.\n\nScript sources:\n- Gate: `{gate}`\n- Pier: `{pier}`"),
            )
        } else {
            tool(p, cx, "search_fts", format!(
                "FTS search results for \"Echo\" (2 nodes):\n\n\
                 [1] Echo (place) [id: {gate}] [cite: place:echo-north]\n\n\
                 [2] Echo (place) [id: {pier}] [cite: place:echo-north-2]"
            ));
            (
                "The [Gate](cite:place:echo-north).".into(),
                "It closes at dusk [cite: place:echo-north]. Try the pier [cite: place:echo-north-2].".into(),
            )
        };
        p.apply_run_event(ChatRunEvent::TextDelta(first.clone()), cx);
        p.apply_run_event(ChatRunEvent::ReasoningDelta("Check the hour.".into()), cx);
        p.apply_run_event(ChatRunEvent::TextDelta(last.clone()), cx);
        finish(p, cx, &format!("{first}{last}"), false);

        p.push_text_message(ChatMessageRole::User, "Which exit?".into(), cx);
        p.run_reducer.begin();
        let next = if scripted {
            format!("The iron gate.\n\nScript sources:\n- Gate: `{gate}`")
        } else {
            "The iron gate [cite: place:echo-north].".into()
        };
        finish(p, cx, &next, false);
        p.current_session_id.clone().unwrap()
    });
    for reopen in [false, true] {
        if reopen {
            panel.update(cx, |p, cx| {
                p.new_session(cx);
                p.load_session(&session, cx);
            });
        }
        cx.run_until_parked();
        cx.update(|window, _| {
            let fallback = |ix: usize, id| {
                let row =
                    gpui::base::test_support::find(window, &[], &("msg-row", ix).into()).unwrap();
                gpui::base::test_support::find(
                    window,
                    row.path(),
                    &format!("chat-reference-{id}").into(),
                )
                .is_some()
            };
            assert!(
                !fallback(4, gate),
                "Gate already links in the first fragment"
            );
            assert!(fallback(4, pier), "Pier was not linked");
            assert!(fallback(6, gate), "independent turn");
        });
    }
}

#[gpui::test]
fn delayed_ordinary_results_do_not_rebind_reused_uuids(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = echo("Pier");
    let id = graph.add_object(pier.clone()).unwrap();
    let panel = open(cx, dir.path(), &graph);
    graph.delete_object(id).unwrap();
    graph.add_object(pier).unwrap();
    let hits = format!(
        "FTS (keyword-only fallback: chat holds the serving slot; semantic and rerank not run) search results for \"Echo\" (1 nodes):\n\n\
         [1] Echo [North] (place) [id: {id}] [cite: place:echo-north] — score: 0.0167 [FTS]"
    );
    let page = json!({"records":[{"kind":"identity","subject":{
        "id":id,"name":"Echo [North]","object_type":"place","handle":"place:echo-north"
    }}]})
    .to_string();
    for (name, result) in [("search_hybrid", hits), ("viewpoint", page)] {
        panel.update(cx, |p, cx| {
            p.new_session(cx);
            p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
            p.run_reducer.begin();
            tool(p, cx, name, result);
            finish(
                p,
                cx,
                &format!("Pier [id: {id}] [cite: place:echo-north]"),
                true,
            );
            for row in &p.messages[1..] {
                let row = row.read(cx);
                assert_eq!(row.reference_ids(), [id]);
                assert_eq!(
                    row.citations.as_ref().unwrap().handles[&id],
                    "place:echo-north"
                );
                assert_eq!(p.citation_target(row, id), None);
            }
        });
    }
}

#[gpui::test]
fn hybrid_prose_and_script_sources_remain_independent_after_reopen(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let world = graph.world_id().unwrap();
    let gate = echo("Gate");
    let a = graph.add_object(gate.clone()).unwrap();
    let b = graph.add_object(echo("Pier")).unwrap();
    let c = graph.add_object(echo("Not cited")).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let label = "Gate [cite: place:echo-north-3]\n\nScript sources:\n- North";
    let answer = format!(
        "Pier [cite: place:echo-north-2]. Ignore [id: {c}].\n\nScript sources:\n- {label}: `{a}`"
    );
    panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
        p.run_reducer.begin();
        script(p, cx, json!({"sourceIds":{(label):a}}));
        tool(p, cx, "search_fts", format!(
            "FTS search results for \"Pier\" (1 nodes):\n\n[1] Echo [North] (place) [id: {b}] [cite: place:echo-north-2]"
        ));
        finish(p, cx, &answer, true);
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.visible_references(), [b, a]);
        assert_eq!(p.citation_target(row, a), Some((world, "place:echo-north")));
        assert_eq!(p.citation_target(row, b), Some((world, "place:echo-north-2")));
    });
    drop(panel);
    cx.run_until_parked();
    graph.delete_object(a).unwrap();
    graph.add_object(gate).unwrap();
    let panel = open(cx, dir.path(), &graph);
    panel.read_with(cx, |p, cx| {
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.visible_references(), [b, a]);
        assert_eq!(row.copy_text(), answer);
        assert!(row.hidden_source(a).unwrap().contains("unavailable"));
        assert_eq!(p.citation_target(row, a), None);
        assert_eq!(
            p.citation_target(row, b),
            Some((world, "place:echo-north-2"))
        );
    });
}

#[gpui::test]
fn only_the_supplied_script_suffix_leaves_the_rendered_answer(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let world = graph.world_id().unwrap();
    let place = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("place".into(), name.into()))
            .unwrap()
    };
    let gate = place("Gate");
    let pier = place("Pier");
    place("Other");
    let panel = open(cx, dir.path(), &graph);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    let prose = "Both.\n\nScript sources:\n- Pier [cite: place:pier]";
    let check_prose = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        panel.read_with(cx, |p, cx| {
            let doc = p.messages.last().unwrap().read(cx).document().unwrap();
            assert_eq!(doc.read(cx).rendered_text().source(), prose);
        });
    };
    for (label, streamed, depth) in [
        ("Gate", true, 0),
        ("Gate", true, 130),
        (
            "Gate [cite: place:other]\n\nScript sources:\n- North",
            false,
            0,
        ),
    ] {
        let mut value = json!({"sourceIds":{(label):gate}});
        if depth > 0 {
            // The producer skips unrelated fields even beyond Value's recursion limit.
            value["facts"] = (0..depth).fold(json!(0), |v, _| serde_json::Value::Array(vec![v]));
        }
        let suffix = u_forge_agent::script_sources(&value.to_string())
            .unwrap()
            .suffix;
        let answer = format!("{prose}{suffix}");
        panel.update(cx, |p, cx| {
            p.new_session(cx);
            p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
            p.run_reducer.begin();
            script(p, cx, value);
            tool(p, cx, "search_fts", format!(
                "FTS search results for \"salt\" (1 nodes):\n\n[1] Pier (place) [id: {pier}] [cite: place:pier]"
            ));
            if streamed {
                p.apply_run_event(ChatRunEvent::TextDelta(prose.into()), cx);
            }
        });
        if streamed {
            check_prose(cx);
            panel.update(cx, |p, cx| {
                p.apply_run_event(ChatRunEvent::TextDelta(suffix), cx)
            });
            check_prose(cx);
        }
        let session = panel.update(cx, |p, cx| {
            finish(p, cx, &answer, false);
            p.current_session_id.clone().unwrap()
        });
        for reopen in [false, true] {
            if reopen {
                panel.update(cx, |p, cx| {
                    p.new_session(cx);
                    p.load_session(&session, cx);
                });
            }
            check_prose(cx);
            panel.read_with(cx, |p, cx| {
                let row = p.messages.last().unwrap().read(cx);
                assert_eq!(row.copy_text(), answer);
                let script = p.messages[1].read(cx);
                assert_eq!(script.reference_ids(), [gate]);
                assert_eq!(p.citation_target(script, gate), Some((world, "place:gate")));
                assert_eq!(row.visible_references(), [pier, gate]);
                assert_eq!(p.citation_target(row, pier), Some((world, "place:pier")));
                assert_eq!(p.citation_target(row, gate), Some((world, "place:gate")));
            });
        }
    }
}

#[gpui::test]
fn hybrid_prose_cannot_retarget_a_script_source_before_delivery(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let gate = echo("Gate");
    let id = graph.add_object(gate.clone()).unwrap();
    let panel = open(cx, dir.path(), &graph);
    panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
        p.run_reducer.begin();
        script(p, cx, json!({"sourceIds":{"Gate":id}}));
        graph.delete_object(id).unwrap();
        graph.add_object(gate).unwrap();
        let answer = format!("New [cite: place:echo-north-2].\n\nScript sources:\n- Gate: `{id}`");
        finish(p, cx, &answer, true);
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.visible_references(), [id]);
        assert_eq!(row.copy_text(), answer);
        assert_eq!(p.citation_target(row, id), None);
    });
}

#[gpui::test]
fn mixed_citations_keep_exact_order_and_never_retry_a_miss(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let a = graph.add_object(echo("Pier")).unwrap();
    let b = graph.add_object(echo("Ridge")).unwrap();
    let panel = open(cx, dir.path(), &graph);
    panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which?".into(), cx);
        p.run_reducer.begin();
        let answer = format!(
            "Echo [North] place:echo-north [cite: PLACE:echo-north] [cite: place:echo-north ] \
             [cite: place:echo-north-3] [cite: place:echo-north-2] [id: {a}] [id: {b}]"
        );
        finish(p, cx, &answer, true);
        let session = p.current_session_id.clone().unwrap();
        graph.add_object(echo("Third")).unwrap();
        p.new_session(cx);
        p.load_session(&session, cx);
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.visible_references(), [b, a]);
        assert_eq!(row.copy_text(), answer);
    });
}

#[gpui::test]
fn split_inline_uuid_uses_the_replacement_script_pin(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let world = graph.world_id().unwrap();
    let pier = echo("Pier");
    let id = graph.add_object(pier.clone()).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which pier is open?".into(), cx);
        p.run_reducer.begin();
        script(p, cx, json!({"sourceIds":{"Old":id}}));
        graph.delete_object(id).unwrap();
        graph.add_object(pier.clone()).unwrap();
        script(p, cx, json!({"sourceIds":{"New":id}}));
        let first = format!("[New](id:{id})");
        let last = format!(" is open.\n\nScript sources:\n- New: `{id}`");
        p.apply_run_event(ChatRunEvent::TextDelta(first.clone()), cx);
        p.apply_run_event(ChatRunEvent::ReasoningDelta("Check the tide.".into()), cx);
        p.apply_run_event(ChatRunEvent::TextDelta(last.clone()), cx);
        finish(p, cx, &format!("{first}{last}"), false);
        p.current_session_id.clone().unwrap()
    });
    for reopen in [false, true] {
        if reopen {
            panel.update(cx, |p, cx| {
                p.new_session(cx);
                p.load_session(&session, cx);
            });
        }
        cx.run_until_parked();
        let doc = panel.read_with(cx, |p, cx| {
            let source = p.citation_target(p.messages.last().unwrap().read(cx), id);
            assert_eq!(source, Some((world, "place:echo-north-2")));
            let first = p.messages[3].read(cx);
            assert_eq!(p.citation_target(first, id), source);
            first.document().unwrap()
        });
        doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
        cx.run_until_parked();
        let point = doc.read_with(cx, |doc, _| {
            doc.bounds_for_source_offset(2, Default::default())
                .unwrap()
                .center()
        });
        let selection = panel.read_with(cx, |p, _| p.workspace.as_ref().unwrap().1.clone());
        selection.update(cx, |s, cx| s.select_by_id(None, cx));
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        selection.read_with(cx, |s, _| assert_eq!(s.selected_node_id, Some(id)));
    }
}

#[gpui::test]
fn explicit_script_replacement_and_clear_do_not_inherit_old_claims(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = echo("Pier");
    let id = graph.add_object(pier.clone()).unwrap();
    let panel = open(cx, dir.path(), &graph);
    panel.update(cx, |p, cx| {
        p.run_reducer.begin();
        script(p, cx, json!({"sourceIds":{"Old":id}}));
        graph.delete_object(id).unwrap();
        graph.add_object(pier).unwrap();
        script(p, cx, json!({"sourceIds":{"New":id}}));
        finish(
            p,
            cx,
            &format!("New.\n\nScript sources:\n- New: `{id}`"),
            true,
        );
        assert!(
            p.citation_target(p.messages.last().unwrap().read(cx), id)
                .is_some()
        );
        p.run_reducer.begin();
        script(p, cx, json!({"sourceIds":{"New":id}}));
        script(p, cx, json!({"sourceIds":{}}));
        // A copied list is no longer grounded in the cleared map.
        let stale = format!("Old.\n\nScript sources:\n- New: `{id}`");
        finish(p, cx, &stale, false);
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.copy_text(), stale);
        assert_eq!(p.citation_target(row, id), None);
    });
}

#[gpui::test]
fn unproven_script_replay_cannot_retarget_or_hide_a_fresh_read(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let id = graph.add_object(echo("Replacement")).unwrap();
    let run = graph.begin_mutation_run(None, true).unwrap();
    let request = run.request(0, "upsert_node", ()).unwrap();
    let created = graph
        .commit_mutation(
            &request,
            &graph.begin_create(echo("New item")),
            &CancellationToken::new(),
        )
        .unwrap();
    let other = created.node;
    let panel = open(cx, dir.path(), &graph);
    panel.update(cx, |p, cx| {
        p.run_reducer.begin();
        let envelope = json!({"committed":[
            {"operation_id":Uuid::new_v4(), "node_id":id, "replayed":true, "edges":[]},
            {"operation_id":created.operation_id, "node_id":other, "replayed":false, "edges":[]}
        ]});
        tool(p, cx, "run_js", envelope.to_string());
        script(p, cx, json!({"id":id, "name":"Replacement"}));
        finish(p, cx, &format!("Ambiguous [id: {id}]"), false);
        let receipt = p.messages[0].read(cx);
        assert_eq!(p.citation_target(receipt, id), None);
        assert!(p.citation_target(receipt, other).is_some());
        assert!(p.citation_target(p.messages[1].read(cx), id).is_some());
        assert_eq!(p.citation_target(p.messages[2].read(cx), id), None);
    });
}

#[gpui::test]
fn bound_retry_does_not_reassign_upsert_or_recovery_after_reuse(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let panel = open(cx, dir.path(), &graph);
    let node = echo("Old pier");
    let id = node.id;
    let run = graph.begin_mutation_run(None, true).unwrap();
    let request = run
        .request(
            0,
            "upsert_node",
            json!({"object_type":"place","name":node.name}),
        )
        .unwrap();
    let edit = graph.begin_create(node.clone());
    let deliver = || {
        graph
            .commit_mutation(&request, &edit, &CancellationToken::new())
            .unwrap()
    };
    let committed = deliver();
    assert!(committed.publication.is_some());
    let op = committed.operation_id;
    panel.update(cx, |p, cx| {
        let queue = u_forge_core::queue::InferenceQueueBuilder::new().build();
        let agent = GraphAgent::new(
            "http://127.0.0.1:1/v1",
            graph.clone(),
            Arc::new(queue),
            None,
            "system",
        )
        .unwrap();
        p.set_agent(agent);
        p.begin_capability_initialization();
        p.send_turn(
            "Create Pier".into(),
            Ok(Some(run.clone())),
            None,
            Default::default(),
            cx,
        );
        let created = format!(
            "Committed {op}. Created node \"Echo [North]\" (place). \
             node_id: {id}. Fields: /name /object_type"
        );
        tool(p, cx, "upsert_node", created);
        finish(p, cx, "Saved", false);
        let session = p.current_session_id.clone().unwrap();
        for replaced in [false, true] {
            p.new_session(cx);
            p.load_session(&session, cx);
            if replaced {
                graph.delete_object(id).unwrap();
                let mut replacement = node.clone();
                replacement.name = "Different pier".into();
                graph.add_object(replacement).unwrap();
                p.refresh_citations(cx);
            }
            let before = graph.get_object(id).unwrap().unwrap();
            p.retry_message(p.messages[0].entity_id(), cx);
            assert_eq!(p.queued_send.as_ref().unwrap().binding.as_ref(), Some(&run));
            let receipt = deliver();
            assert_eq!(receipt.operation_id, op);
            assert!(receipt.publication.is_none());
            assert_eq!(graph.get_object(id).unwrap().unwrap(), before);
            let replay =
                format!("Committed {op} (replay). node_id: {id}. Fields: /name /object_type");
            tool(p, cx, "upsert_node", replay);
            p.apply_run_event(ChatRunEvent::TextDelta(format!("Saved [id: {id}]")), cx);
            let write = WriteAttempt {
                script_call: None,
                operation: WriteOperation::UpsertNode,
                status: WriteStatus::Saved {
                    operation_id: op.to_string(),
                    node: id,
                    edges: vec![],
                    replayed: Some(true),
                },
            };
            let report = recovery::summarize(vec![write], Some(&graph));
            assert!(!report.row.details.contains("Different pier"));
            p.apply_run_event(
                ChatRunEvent::joined(ChatRunTerminal::Cancelled, Some(report)),
                cx,
            );
            for reload in [false, true] {
                if reload {
                    p.new_session(cx);
                    p.load_session(&session, cx);
                }
                let mut links = Vec::new();
                for row in &p.messages {
                    let row = row.read(cx);
                    if row.reference_ids().contains(&id) {
                        links.push((row.role, p.citation_target(row, id).is_some()));
                    }
                }
                assert!(
                    links
                        .iter()
                        .any(|(role, _)| *role == ChatMessageRole::Assistant)
                );
                assert!(
                    links
                        .iter()
                        .any(|(role, _)| *role == ChatMessageRole::ToolCall)
                );
                assert!(
                    links
                        .iter()
                        .any(|(role, _)| *role == ChatMessageRole::Recovery)
                );
                assert!(
                    links.iter().all(|(_, available)| *available != replaced),
                    "{links:?}"
                );
            }
        }
    });
}
