use super::*;
use crate::startup_tests::FakeLemonade;
use serde_json::{Value, json};
use std::time::Duration;
use u_forge_core::{EdgeTypeSchema, ObjectTypeSchema, SchemaDefinition};

fn response(delta: Value, finish: &str) -> String {
    let mut stream = String::new();
    for (delta, reason) in [(delta, Value::Null), (json!({}), json!(finish))] {
        let chunk = json!({"id":"chat", "object":"chat.completion.chunk", "created":0,
            "model":"Gemma-4-E4B-it-GGUF", "choices":[{"index":0, "delta":delta, "finish_reason":reason}]});
        stream.push_str(&format!("data: {chunk}\n\n"));
    }
    stream + "data: [DONE]\n\n"
}

fn start_gated(
    cx: &mut TestAppContext,
    panel: &Entity<ChatPanel>,
    server: &FakeLemonade,
    graph: &Arc<KnowledgeGraph>,
    prompt: &str,
) -> tokio::sync::oneshot::Sender<()> {
    let (resume, gate) = tokio::sync::oneshot::channel();
    panel.update(cx, |p, cx| {
        let queue = u_forge_core::queue::InferenceQueueBuilder::new().build();
        p.set_agent(
            GraphAgent::new_with_connection(
                server.connection(),
                graph.clone(),
                Arc::new(queue),
                None,
                "system",
            )
            .unwrap(),
        );
        p.available_models = vec![crate::chat_panel::tests::picker_test_model(
            "Gemma-4-E4B-it-GGUF",
        )];
        p.set_assistant_mode(AssistantMode::Tool);
        p.observer_gate = Some(gate);
        p.send_with_text(prompt.into(), cx);
    });
    resume
}

#[gpui::test]
fn search_tools_use_the_settings_saved_at_send_not_at_discovery(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    for name in ["Ferry landing", "Ferry tollhouse"] {
        ObjectBuilder::location(name.into())
            .add_to_graph(&graph)
            .unwrap();
    }
    graph.refresh_search(&CancellationToken::new()).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let server = FakeLemonade::configured();
    let turns = server.hold_turns();
    let mut config = AppConfig::default();
    config.chat.search_limit = 1;
    config.chat.assistant_mode = AssistantMode::Tool;
    panel.update(cx, |p, _| {
        p.set_request_config(Arc::new(config.clone()));
        p.begin_capability_initialization();
    });
    for count in [1, 2] {
        let resume = start_gated(cx, &panel, &server, &graph, "Where can we board the ferry?");
        if count == 1 {
            config.chat.search_limit = 2;
            panel.update(cx, |p, cx| {
                p.set_request_config(Arc::new(config.clone()));
                p.finish_capability_initialization(cx);
            });
        }
        let next = || turns.recv_timeout(Duration::from_secs(5)).unwrap();
        let call = json!({"index":0,"id":"search","type":"function",
            "function":{"name":"search_fts","arguments":json!({"query":"ferry"}).to_string()}});
        next()
            .reply
            .send(response(
                json!({"role":"assistant","tool_calls":[call]}),
                "tool_calls",
            ))
            .unwrap();
        let continuation = next();
        let messages = continuation.request["messages"].as_array().unwrap();
        let hits = messages.last().unwrap()["content"].as_str().unwrap();
        assert_eq!(hits.matches("[cite: ").count(), count, "{hits}");
        continuation
            .reply
            .send(response(
                json!({"role":"assistant","content":"At the landing."}),
                "stop",
            ))
            .unwrap();
        let (rt, run) = panel.read_with(cx, |p, _| {
            (p.tokio_rt.clone(), p.stream_completion.clone().unwrap())
        });
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(8), run).await })
            .unwrap()
            .unwrap();
        resume.send(()).unwrap();
        cx.run_until_parked();
    }
}

#[gpui::test]
fn delayed_multiline_search_keeps_the_supplied_incarnations(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    for name in ["search_fts", "search_hybrid"] {
        let dir = tempfile::tempdir().unwrap();
        let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
        let gate = echo("Gate");
        let a = graph.add_object(gate.clone()).unwrap();
        let b = graph.add_object(echo("Pier")).unwrap();
        graph.refresh_search(&CancellationToken::new()).unwrap();
        let panel = open(cx, dir.path(), &graph);
        let server = FakeLemonade::configured();
        let turns = server.hold_turns();
        let resume = start_gated(cx, &panel, &server, &graph, "Which Echo?");
        let next = || turns.recv_timeout(Duration::from_secs(5)).unwrap();
        let args = json!({"query":"Echo\n\nNorth"});
        let call = json!({"index":0,"id":"search","type":"function",
            "function":{"name":name,"arguments":args.to_string()}});
        next()
            .reply
            .send(response(
                json!({"role":"assistant","tool_calls":[call]}),
                "tool_calls",
            ))
            .unwrap();
        let continuation = next();
        let messages = continuation.request["messages"].as_array().unwrap();
        let hits = messages.last().unwrap()["content"].as_str().unwrap();
        assert!(
            hits.contains(&format!("[id: {a}] [cite: place:echo-north]")),
            "{hits}"
        );
        assert!(
            hits.contains(&format!("[id: {b}] [cite: place:echo-north-2]")),
            "{hits}"
        );
        let answer = format!(
            "Gate [id: {a}] [cite: place:echo-north]. Pier [id: {b}] [cite: place:echo-north-2]."
        );
        continuation
            .reply
            .send(response(
                json!({"role":"assistant","content":answer}),
                "stop",
            ))
            .unwrap();
        let (rt, run) = panel.read_with(cx, |p, _| {
            (p.tokio_rt.clone(), p.stream_completion.clone().unwrap())
        });
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(8), run).await })
            .unwrap()
            .unwrap();

        // The tool and answer have both finished, but neither has reached GPUI.
        graph.delete_object(a).unwrap();
        graph.add_object(gate).unwrap();
        resume.send(()).unwrap();
        cx.run_until_parked();
        panel.update(cx, |p, cx| {
            assert!(!p.streaming);
            let session = p.current_session_id.clone().unwrap();
            for reload in [false, true] {
                if reload {
                    p.new_session(cx);
                    p.load_session(&session, cx);
                }
                let last = p.messages.last().unwrap().read(cx);
                assert_eq!(last.copy_text(), answer);
                assert_eq!(p.citation_target(last, a), None, "{hits}");
                for row in [last, p.messages[1].read(cx)] {
                    assert!(row.reference_ids().contains(&a));
                    assert!(row.reference_ids().contains(&b));
                    assert_eq!(
                        row.citations.as_ref().unwrap().handles[&a],
                        "place:echo-north"
                    );
                    assert_eq!(p.citation_target(row, a), None);
                    assert_eq!(
                        p.citation_target(row, b),
                        Some((graph.world_id().unwrap(), "place:echo-north-2"))
                    );
                }
            }
        });
    }
}

#[gpui::test]
fn queued_receipts_keep_the_committed_endpoints(cx: &mut TestAppContext) {
    queued(cx, Delivery::Normal, true);
}

#[gpui::test]
fn stop_before_queued_receipts_does_not_name_or_link_replacements(cx: &mut TestAppContext) {
    queued(cx, Delivery::StopAfterJoin, true);
    queued(cx, Delivery::Interrupt, true);
}

#[gpui::test]
fn committed_targets_still_open_after_delivery_or_stop(cx: &mut TestAppContext) {
    queued(cx, Delivery::Normal, false);
    queued(cx, Delivery::StopAfterJoin, false);
    queued(cx, Delivery::Interrupt, false);
}

#[derive(PartialEq)]
enum Delivery {
    Normal,
    StopAfterJoin,
    Interrupt,
}

fn queued(cx: &mut TestAppContext, delivery: Delivery, replace: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mut schema =
        SchemaDefinition::new("imported_schemas".into(), "1.0.0".into(), "test".into());
    schema.add_object_type(
        "place".into(),
        ObjectTypeSchema::new("place".into(), "Place".into()),
    );
    schema.add_edge_type(
        "near".into(),
        EdgeTypeSchema::new("near".into(), "Near".into())
            .with_source_types(vec!["place".into()])
            .with_target_types(vec!["place".into()]),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let place = |name: &str| ObjectMetadata::new("place".into(), name.into());
    let pier = graph.add_object(place("Pier")).unwrap();
    let hill = graph.add_object(place("Hill")).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let server = FakeLemonade::configured();
    let turns = server.hold_turns();
    let resume = start_gated(
        cx,
        &panel,
        &server,
        &graph,
        "Rename the pier and connect the two places",
    );
    let (rt, run) = panel.read_with(cx, |p, _| {
        (p.tokio_rt.clone(), p.stream_completion.clone().unwrap())
    });
    let next = || {
        turns
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                use futures::FutureExt;
                panic!(
                    "No turn after {} requests; outcome {:?}",
                    server.request_count("/v1/chat/completions"),
                    run.clone().now_or_never()
                );
            })
    };
    let call = |index, name: &str, args: Value| {
        json!({"index":index,"id":format!("call-{index}"),"type":"function",
        "function":{"name":name,"arguments":args.to_string()}})
    };
    let node = call(
        0,
        "upsert_node",
        json!({"object_type":"place","name":"Dock","node_id":pier}),
    );
    let edge = call(
        1,
        "upsert_edge",
        json!({"source":pier,"target":hill,"edge_type":"near"}),
    );
    next()
        .reply
        .send(response(
            json!({"role":"assistant","tool_calls":[node,edge]}),
            "tool_calls",
        ))
        .unwrap();
    let continuation = next();
    assert_eq!(
        graph.get_object(pier).unwrap().unwrap().name,
        "Dock",
        "{}",
        continuation.request
    );
    assert_eq!(
        graph.get_relationships(pier).unwrap().len(),
        1,
        "{}",
        continuation.request
    );
    let answer = format!("Dock [id: {pier}], Hill [id: {hill}]");
    let finish = || {
        continuation
            .reply
            .send(response(
                json!({"role":"assistant","content":answer}),
                "stop",
            ))
            .unwrap()
    };
    let join = || {
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(8), run.clone()).await })
            .unwrap()
    };
    if delivery != Delivery::Interrupt {
        finish();
        join().unwrap();
    }
    if replace {
        graph.delete_object(pier).unwrap();
        let mut replacement = place("Replacement");
        replacement.id = pier;
        graph.add_object(replacement).unwrap();
    }
    if delivery != Delivery::Normal {
        panel.update(cx, |p, cx| p.stop_stream(cx));
    }
    if delivery == Delivery::Interrupt {
        finish();
        assert!(matches!(
            join(),
            Err(u_forge_core::lemonade::ChatRunError::Interrupted(_))
        ));
    }
    // The observer and shutdown share this lazy recovery future. Resolve it
    // after replacement, while delivery is still gated, on the real runtime.
    let report = panel.read_with(cx, |p, _| p.stream_report.clone().unwrap());
    rt.block_on(report);
    resume.send(()).unwrap();
    cx.run_until_parked();
    panel.update(cx, |p, cx| {
        assert!(!p.streaming);
        let session = p.current_session_id.clone().unwrap();
        for reload in [false, true] {
            if reload {
                p.new_session(cx);
                p.load_session(&session, cx);
            }
            let rows = p
                .messages
                .iter()
                .map(|row| row.read(cx))
                .collect::<Vec<_>>();
            let last = *rows.last().unwrap();
            if delivery != Delivery::Normal {
                assert_eq!(last.role, ChatMessageRole::Recovery);
                assert!(last.text().contains("1 item · 1 link"), "{}", last.text());
                assert!(last.copy_text().contains("Hill"));
                assert!(replace || last.copy_text().contains("Dock"));
                assert!(rows.iter().all(|row| row.role != ChatMessageRole::ToolCall));
            } else {
                assert_eq!(last.copy_text(), answer);
                let tools = rows
                    .iter()
                    .filter(|row| row.role == ChatMessageRole::ToolCall)
                    .map(|row| row.reference_ids())
                    .collect::<Vec<_>>();
                assert_eq!(tools, [&[pier][..], &[pier, hill][..]]);
            }
            assert!(last.reference_ids().contains(&pier));
            assert!(last.reference_ids().contains(&hill));
            for row in rows {
                if row.reference_ids().contains(&pier) {
                    assert_eq!(
                        p.citation_target(row, pier),
                        (!replace).then_some((graph.world_id().unwrap(), "place:pier")),
                        "{:?}: {}",
                        row.role,
                        row.copy_text()
                    );
                }
                if row.reference_ids().contains(&hill) {
                    assert_eq!(
                        p.citation_target(row, hill),
                        Some((graph.world_id().unwrap(), "place:hill")),
                        "{:?}",
                        row.role
                    );
                }
            }
            assert!(!last.copy_text().contains("Replacement"));
        }
    });
    let other = tempfile::tempdir().unwrap();
    let foreign = Arc::new(KnowledgeGraph::new(other.path()).unwrap());
    let mut twin = place("Hill");
    twin.id = hill;
    foreign.add_object(twin).unwrap();
    let reopened = open(cx, dir.path(), &foreign);
    reopened.read_with(cx, |p, cx| {
        let last = p.messages.last().unwrap().read(cx);
        assert!(last.reference_ids().contains(&hill));
        assert_eq!(p.citation_target(last, hill), None);
    });
}
