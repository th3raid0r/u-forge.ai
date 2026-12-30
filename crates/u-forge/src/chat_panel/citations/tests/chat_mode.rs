use super::*;
use crate::startup_tests::{FakeLemonade, tool_response};
use serde_json::json;
use std::time::Duration;
use u_forge_core::{ChunkType, queue::InferenceQueueBuilder};

const WAIT: Duration = Duration::from_secs(12);

fn connect(p: &mut ChatPanel, graph: &Arc<KnowledgeGraph>, server: &FakeLemonade, tools: bool) {
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    p.set_agent(
        GraphAgent::new_with_connection(
            server.connection(),
            graph.clone(),
            queue.clone(),
            None,
            "system",
        )
        .unwrap(),
    );
    p.library_standard = Some(queue);
    let mut model = crate::chat_panel::tests::picker_test_model("Gemma-4-E4B-it-GGUF");
    model.tool_capable = tools;
    p.available_models = vec![model];
    let mut config = AppConfig::default();
    config.chat.assistant_mode = AssistantMode::Chat;
    config.chat.alpha = 0.;
    config.chat.search_limit = 1;
    p.set_request_config(Arc::new(config));
}

fn finish(
    panel: &Entity<ChatPanel>,
    cx: &mut TestAppContext,
    resume: tokio::sync::oneshot::Sender<()>,
) -> u_forge_core::lemonade::ChatRunOutcome {
    let (rt, run) = panel.read_with(cx, |p, _| {
        (p.tokio_rt.clone(), p.stream_completion.clone().unwrap())
    });
    let outcome = rt
        .block_on(async { tokio::time::timeout(WAIT, run).await })
        .unwrap();
    resume.send(()).unwrap();
    cx.run_until_parked();
    panel.read_with(cx, |p, _| assert!(!p.streaming));
    outcome
}

#[gpui::test]
fn queued_chat_and_reopened_retry_ignore_tool_routing_and_refresh_evidence(
    cx: &mut TestAppContext,
) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let register = ObjectBuilder::location("Ferry register".into())
        .add_to_graph(&graph)
        .unwrap();
    let note = "Grey Gull: Berth Six until the crew are paid.";
    graph
        .add_text_chunk(register, note.into(), ChunkType::UserNote)
        .unwrap();
    let other = ObjectBuilder::location("Shipyard".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(
            other,
            "Grey Gull: spare rudder ordered.".into(),
            ChunkType::UserNote,
        )
        .unwrap();
    let server = FakeLemonade::configured();
    let turns = server.hold_turns();
    for (index, tools) in [true, false, true].into_iter().enumerate() {
        let panel = open(cx, dir.path(), &graph);
        let (resume, gate) = tokio::sync::oneshot::channel();
        panel.update(cx, |p, cx| {
            connect(p, &graph, &server, tools);
            p.observer_gate = Some(gate);
            p.begin_capability_initialization();
            if index == 0 {
                p.push_text_message(ChatMessageRole::User, "When do we sail?".into(), cx);
                p.push_text_message(ChatMessageRole::Assistant, "At dawn.".into(), cx);
                p.input_field
                    .update(cx, |input, cx| input.set_content("Grey Gull?", cx));
                p.do_send(cx);
            } else {
                let prompt = p.messages[2].read(cx);
                assert!(prompt.mutation_run.is_none());
                let old = prompt.chat.as_ref().unwrap().context.as_ref().unwrap();
                assert_eq!(old.excerpts.len(), 1);
                if index == 1 {
                    let original = old.excerpts[0].id;
                    graph.delete_chunks_for_node(register).unwrap();
                    graph.delete_chunks_for_node(other).unwrap();
                    graph
                        .add_text_chunk(
                            original,
                            "Grey Gull: the new dockmaster has the purse.".into(),
                            ChunkType::UserNote,
                        )
                        .unwrap();
                }
                p.set_assistant_mode(if tools {
                    AssistantMode::Hybrid
                } else {
                    AssistantMode::Code
                });
                p.retry_message(p.messages.last().unwrap().entity_id(), cx);
            }
            let queued = p.queued_send.as_ref().unwrap();
            assert_eq!(queued.assistant_mode, AssistantMode::Chat);
            assert!(queued.binding.is_none());
            let mut config = AppConfig::default();
            config.chat.assistant_mode = AssistantMode::Code;
            config.chat.search_limit = 5;
            p.set_request_config(Arc::new(config));
            p.finish_capability_initialization(cx);
            assert!(p.stream_report.is_none());
        });
        let turn = turns.recv_timeout(WAIT).unwrap();
        let wire = turn.request;
        assert!(wire.get("tools").is_none() && wire.get("tool_choice").is_none());
        let messages = wire["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1]["content"], "When do we sail?");
        assert_eq!(messages[2]["content"], "At dawn.");
        assert_eq!(messages[3]["content"], "Grey Gull?");
        let system = messages[0]["content"].as_str().unwrap();
        assert_eq!(system.matches("](cite:location:").count(), 1, "{system}");
        assert_eq!(system.contains("new dockmaster"), index > 0);
        turn.reply
            .send(tool_response(
                json!({"role":"assistant","content":"Ask the harbor master."}),
                "stop",
            ))
            .unwrap();
        finish(&panel, cx, resume).unwrap();
        panel.read_with(cx, |p, cx| {
            assert_eq!(p.messages.len(), 4);
            let prompt = p.messages[2].read(cx);
            let context = prompt.chat.as_ref().unwrap().context.as_ref().unwrap();
            assert_eq!(context.world, graph.world_id().unwrap());
            assert_eq!(context.excerpts.len(), 1);
            assert!(system.contains(&context.excerpts[0].text));
        });
    }
    let foreign_dir = tempfile::tempdir().unwrap();
    let foreign = Arc::new(KnowledgeGraph::new(foreign_dir.path()).unwrap());
    let panel = open(cx, dir.path(), &foreign);
    panel.update(cx, |p, cx| {
        connect(p, &foreign, &server, true);
        p.set_assistant_mode(AssistantMode::Tool);
        let before = p.messages.clone();
        p.retry_message(p.messages[2].entity_id(), cx);
        assert_eq!(before, p.messages);
        assert!(!p.has_active_run());
    });
    assert_eq!(server.request_count("/v1/chat/completions"), 3);
}

#[gpui::test]
fn failed_lookup_offers_read_only_retry_without_sent_context(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let server = FakeLemonade::configured();
    let panel = open(cx, dir.path(), &graph);
    for retry in [false, true] {
        let (resume, gate) = tokio::sync::oneshot::channel();
        panel.update(cx, |p, cx| {
            p.observer_gate = Some(gate);
            if !retry {
                connect(p, &graph, &server, true);
                p.send_with_text("???".into(), cx);
            } else {
                p.set_assistant_mode(AssistantMode::Tool);
                p.retry_message(p.messages[1].entity_id(), cx);
            }
        });
        assert!(matches!(
            finish(&panel, cx, resume),
            Err(u_forge_core::lemonade::ChatRunError::Agent(_))
        ));
        panel.read_with(cx, |p, cx| {
            assert!(p.messages[1].read(cx).text().contains("Retry"));
            let prompt = p.messages[0].read(cx);
            assert!(prompt.mutation_run.is_none());
            assert!(prompt.chat.as_ref().unwrap().context.is_none());
        });
        assert!(!server.saw_any_request());
    }
}

#[gpui::test]
fn stop_keeps_sent_context_but_discards_queued_answer(cx: &mut TestAppContext) {
    before_first_event(cx, true);
}

#[gpui::test]
fn empty_response_keeps_sent_context(cx: &mut TestAppContext) {
    before_first_event(cx, false);
}

fn before_first_event(cx: &mut TestAppContext, stop: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = ObjectBuilder::location("South pier".into())
        .add_to_graph(&graph)
        .unwrap();
    let note = "The ferryman keeps watch at the pier until dawn.";
    graph
        .add_text_chunk(pier, note.into(), ChunkType::UserNote)
        .unwrap();
    let server = FakeLemonade::configured();
    let panel = open(cx, dir.path(), &graph);
    let turns = server.hold_turns();
    let (resume, gate) = tokio::sync::oneshot::channel();
    panel.update(cx, |p, cx| {
        connect(p, &graph, &server, true);
        p.observer_gate = Some(gate);
        p.send_with_text("Ferryman?".into(), cx);
    });
    let turn = turns.recv_timeout(WAIT).unwrap();
    let system = turn.request["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains(note), "{system}");
    if stop {
        panel.update(cx, |p, cx| p.stop_stream(cx));
        turn.reply
            .send(tool_response(
                json!({"role":"assistant","content":"At the pier."}),
                "stop",
            ))
            .unwrap();
        assert!(matches!(
            finish(&panel, cx, resume),
            Err(u_forge_core::lemonade::ChatRunError::Interrupted(_))
        ));
    } else {
        turn.reply.send(String::new()).unwrap();
        assert!(matches!(
            finish(&panel, cx, resume),
            Err(u_forge_core::lemonade::ChatRunError::Provider(_))
        ));
    }
    let reopened = open(cx, dir.path(), &graph);
    for view in [&panel, &reopened] {
        view.read_with(cx, |p, cx| {
            assert_eq!(p.messages.len(), 2);
            if stop {
                assert_eq!(p.messages[1].read(cx).text(), "[Cancelled]");
            }
            let prompt = p.messages[0].read(cx);
            let context = prompt.chat.as_ref().unwrap().context.as_ref().unwrap();
            assert_eq!(context.world, graph.world_id().unwrap());
            assert_eq!(context.excerpts.len(), 1);
            assert_eq!(context.excerpts[0].id, pier);
            assert_eq!(context.excerpts[0].text, note);
        });
    }
}
