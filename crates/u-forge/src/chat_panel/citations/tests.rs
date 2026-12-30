mod chat_mode;
mod delivery;
mod queued;
mod retry;

use super::*;
use crate::chat_history::StoredRole;
use gpui::TestAppContext;
use u_forge_core::{ObjectBuilder, ObjectMetadata};

fn echo(cue: &str) -> ObjectMetadata {
    ObjectBuilder::custom("place".into(), "Echo [North]".into())
        .with_description(cue.into())
        .build()
}

fn open(cx: &mut TestAppContext, path: &Path, graph: &Arc<KnowledgeGraph>) -> Entity<ChatPanel> {
    let snapshot = u_forge_graph_view::build_snapshot(graph).unwrap();
    let selection = cx.new(|_| SelectionModel::new(Arc::new(parking_lot::RwLock::new(snapshot))));
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
    cx.new(|cx| {
        ChatPanel::for_workspace(
            "Offline".into(),
            path,
            rt,
            false,
            Some((graph.clone(), selection)),
            cx,
        )
    })
}

#[gpui::test]
fn saved_answer_and_collapsed_tool_keep_exact_incarnations(cx: &mut TestAppContext) {
    saved_echoes(cx, false);
}

#[gpui::test]
fn symbolic_echoes_survive_rename_but_not_recreation_or_world_replacement(cx: &mut TestAppContext) {
    saved_echoes(cx, true);
}

fn saved_echoes(cx: &mut TestAppContext, symbolic: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let graph = Arc::new(KnowledgeGraph::new(path).unwrap());
    let world = graph.world_id().unwrap();
    let port = echo("Tidal port");
    let ridge = echo("Mountain pass");
    let a = graph.add_object(port.clone()).unwrap();
    let b = graph.add_object(ridge.clone()).unwrap();
    let answer = if symbolic {
        "Port [cite: place:echo-north], ridge [cite: place:echo-north-2]".to_owned()
    } else {
        format!("Port [id: {a}], ridge [id: {b}]")
    };
    let result = format!(
        "FTS search results for \"Echo\" (2 nodes):\n\n[1] Echo [North] (place) [id: {a}]\n\n[2] Echo [North] (place) [id: {b}]"
    );
    let panel = open(cx, path, &graph);
    let session = panel.update(cx, |p, cx| {
        p.push_text_message(ChatMessageRole::User, "Which Echo?".into(), cx);
        p.run_reducer.begin();
        p.apply_run_event(
            ChatRunEvent::ToolCallStart {
                internal_id: "read".into(),
                name: "search_fts".into(),
                args_display: "{}".into(),
            },
            cx,
        );
        p.apply_run_event(
            ChatRunEvent::ToolResult {
                internal_id: "read".into(),
                content: result.clone(),
            },
            cx,
        );
        p.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success {
                full_text: Some(answer.clone()),
            }),
            cx,
        );
        assert_eq!(p.session_list[0].world_id, Some(world));
        p.current_session_id.clone().unwrap()
    });
    drop(panel);
    cx.run_until_parked();
    let mut renamed = port.clone();
    renamed.name = "Harbor".into();
    graph.update_object(renamed).unwrap();
    drop(graph);

    let graph = Arc::new(KnowledgeGraph::new(path).unwrap());
    let check =
        |cx: &mut TestAppContext, graph: &Arc<KnowledgeGraph>, first: bool, second: bool| {
            let panel = open(cx, path, graph);
            panel.update(cx, |p, cx| {
                for reload in [false, true] {
                    if reload {
                        p.new_session(cx);
                        p.load_session(&session, cx);
                    }
                    assert_eq!(p.session_list[0].world_id, Some(world));
                    let reply = p.messages[2].read(cx);
                    assert_eq!(reply.copy_text(), answer);
                    assert_eq!(reply.visible_references(), [a, b]);
                    let tool = p.messages[1].read(cx);
                    assert!(tool.visible_references().is_empty());
                    assert!(tool.copy_text().ends_with(&result));
                    for row in [tool, p.messages[2].read(cx)] {
                        assert_eq!(
                            p.citation_target(row, a),
                            first.then_some((world, "place:echo-north"))
                        );
                        assert_eq!(
                            p.citation_target(row, b),
                            second.then_some((world, "place:echo-north-2"))
                        );
                    }
                }
            });
            drop(panel);
            cx.run_until_parked();
        };
    check(cx, &graph, true, true);
    // A button can outlive the snapshot that produced it. Activation must
    // recheck graph identity even before the refresh notification arrives.
    let stale = open(cx, path, &graph);
    stale.update(cx, |p, cx| {
        let row = p.messages[2].read(cx);
        let (origin, handle) = p.citation_target(row, a).unwrap();
        let handle = handle.to_owned();
        graph.delete_object(a).unwrap();
        graph.add_object(port.clone()).unwrap();
        p.open_reference(origin, &handle, a, cx);
        let selection = &p.workspace.as_ref().unwrap().1;
        assert_eq!(selection.read(cx).selected_node_id, None);
        p.open_reference(world, "place:echo-north-2", b, cx);
        assert_eq!(selection.read(cx).selected_node_id, Some(b));
    });
    drop(stale);
    cx.run_until_parked();
    check(cx, &graph, false, true);
    graph.clear_all().unwrap();
    graph.add_object(ridge.clone()).unwrap();
    check(cx, &graph, false, false);
    drop(graph);

    // Identical UUIDs AND spellings in another world, then a new world at
    // the old path, with the original chat database still in place.
    let other = tempfile::tempdir().unwrap();
    let replacement = Arc::new(KnowledgeGraph::new(other.path()).unwrap());
    replacement.add_object(port.clone()).unwrap();
    replacement.add_object(ridge.clone()).unwrap();
    assert_ne!(replacement.world_id().unwrap(), world);
    check(cx, &replacement, false, false);
    drop(replacement);
    std::fs::rename(path.join("knowledge.db"), path.join("original.db")).unwrap();
    let replacement = Arc::new(KnowledgeGraph::new(path).unwrap());
    assert_ne!(replacement.world_id().unwrap(), world);
    replacement.add_object(port).unwrap();
    replacement.add_object(ridge).unwrap();
    assert_eq!(
        replacement
            .resolve_citation_handle(replacement.world_id().unwrap(), "place:echo-north-2")
            .unwrap(),
        Some(b)
    );
    check(cx, &replacement, false, false);

    // A new turn may still run in this workspace. Its answer cannot
    // retroactively inherit either the former session or replacement world.
    let panel = open(cx, path, &replacement);
    panel.update(cx, |p, cx| {
        p.begin_capability_initialization();
        p.send_turn(
            "Again".into(),
            Ok(Some(replacement.begin_mutation_run(None, false).unwrap())),
            None,
            Default::default(),
            cx,
        );
        p.apply_run_event(
            ChatRunEvent::Terminal(ChatRunTerminal::Success {
                full_text: Some(answer.clone()),
            }),
            cx,
        );
        assert_eq!(p.session_list[0].world_id, Some(world));
        let row = p.messages.last().unwrap().read(cx);
        assert_eq!(row.copy_text(), answer);
        assert_eq!(p.citation_target(row, b), None);
        p.new_session(cx);
        p.load_session(&session, cx);
        assert_eq!(
            p.citation_target(p.messages.last().unwrap().read(cx), b),
            None
        );
    });
}

#[gpui::test]
fn locked_legacy_pin_stays_readable_without_a_link(cx: &mut TestAppContext) {
    legacy_pin(cx, true);
}

#[gpui::test]
fn losing_legacy_pin_uses_the_durable_winner(cx: &mut TestAppContext) {
    legacy_pin(cx, false);
}

fn legacy_pin(cx: &mut TestAppContext, locked: bool) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let id = graph.add_object(echo("Pier")).unwrap();
    let world = graph.world_id().unwrap();
    let panel = open(cx, dir.path(), &graph);
    let store = ChatHistoryStore::open(dir.path()).unwrap();
    let session = store.create_session("Legacy", None).unwrap();
    let answer = format!("Pier [id: {id}]");
    store
        .save_session(
            &session,
            "Legacy",
            &[
                StoredChatMessage {
                    chat: None,
                    role: StoredRole::User,
                    mutation_run: Some(graph.begin_mutation_run(None, false).unwrap()),
                    citations: None,
                    text: "Ask".into(),
                    tool_call: None,
                },
                StoredChatMessage {
                    chat: None,
                    role: StoredRole::Assistant,
                    mutation_run: None,
                    citations: None,
                    text: answer.clone(),
                    tool_call: None,
                },
            ],
        )
        .unwrap();

    let db = rusqlite::Connection::open(dir.path().join("chat_history.db")).unwrap();
    if locked {
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
    } else {
        // Deterministically let a different binding win between the read and
        // conditional write. The trigger reports zero changes to our UPDATE.
        let winner = serde_json::json!({"world":world, "handles":{id.to_string():"place:retired"}});
        db.execute_batch(&format!(
            "CREATE TRIGGER competing_pin BEFORE UPDATE OF citations ON chat_messages
            WHEN OLD.citations IS NULL BEGIN
            UPDATE chat_messages SET citations='{winner}' WHERE id=OLD.id;
            SELECT RAISE(IGNORE); END;"
        ))
        .unwrap();
    }
    panel.update(cx, |panel, cx| {
        panel.session_list = store.list_sessions().unwrap();
        panel.load_session(&session, cx);
        let row = panel.messages[1].read(cx);
        assert_eq!(row.copy_text(), answer);
        assert_eq!(panel.citation_target(row, id), None);
        if locked {
            assert!(
                store.load_messages(&session).unwrap()[1]
                    .citations
                    .is_none()
            );
        } else {
            assert_eq!(
                row.citations.as_ref().unwrap().handles[&id],
                "place:retired"
            );
            assert_eq!(
                row.citations,
                store.load_messages(&session).unwrap()[1].citations
            );
        }
    });
    drop(db);
    if locked {
        // B wins after the lock clears. A still holds the pre-pin transcript.
        let winner = open(cx, dir.path(), &graph);
        winner.read_with(cx, |p, cx| {
            assert_eq!(
                p.citation_target(p.messages[1].read(cx), id),
                Some((world, "place:echo-north"))
            );
        });
        panel.update(cx, |p, cx| p.new_session(cx));
        let saved = store.load_messages(&session).unwrap();
        assert_eq!(
            saved[1].citations.as_ref().unwrap().handles[&id],
            "place:echo-north"
        );
        graph.delete_object(id).unwrap();
        let mut replacement = echo("Replacement");
        replacement.id = id;
        graph.add_object(replacement).unwrap();
        let reopened = open(cx, dir.path(), &graph);
        reopened.read_with(cx, |p, cx| {
            assert_eq!(p.current_session_id.as_ref(), Some(&session));
            let row = p.messages[1].read(cx);
            assert_eq!(row.copy_text(), answer);
            assert_eq!(p.citation_target(row, id), None);
        });
    }
}

#[gpui::test]
fn legacy_only_attributes_the_bound_turn_and_pins_before_reuse(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let foreign = Arc::new(KnowledgeGraph::new(other.path()).unwrap());
    let node = echo("Old pier");
    let id = graph.add_object(node.clone()).unwrap();
    foreign.add_object(node.clone()).unwrap();
    let answer = format!("Echo [id: {id}]");
    let store = ChatHistoryStore::open(dir.path()).unwrap();
    let session = store.create_session("Legacy", None).unwrap();
    let mut transcript = Vec::new();
    for (role, mutation_run) in [
        (
            StoredRole::User,
            Some(graph.begin_mutation_run(None, false).unwrap()),
        ),
        (StoredRole::User, None),
        (
            StoredRole::Macro,
            Some(foreign.begin_mutation_run(None, true).unwrap()),
        ),
    ] {
        transcript.push(StoredChatMessage {
            chat: None,
            role,
            mutation_run,
            citations: None,
            text: "Ask".into(),
            tool_call: None,
        });
        transcript.push(StoredChatMessage {
            chat: None,
            role: StoredRole::Assistant,
            mutation_run: None,
            citations: None,
            text: answer.clone(),
            tool_call: None,
        });
    }
    store.save_session(&session, "Legacy", &transcript).unwrap();
    let check = |cx: &mut TestAppContext, active, expected| {
        let panel = open(cx, dir.path(), active);
        panel.read_with(cx, |p, cx| {
            assert_eq!(p.session_list[0].world_id, None);
            for index in [1, 3, 5] {
                let row = p.messages[index].read(cx);
                assert_eq!(row.copy_text(), answer);
                assert_eq!(
                    p.citation_target(row, id).is_some(),
                    Some(index) == expected
                );
            }
        });
    };
    check(cx, &graph, Some(1));
    check(cx, &foreign, Some(5));
    graph.delete_object(id).unwrap();
    graph.add_object(node).unwrap();
    check(cx, &graph, None);
    let mut stored = store.load_messages(&session).unwrap();
    assert!(stored[3].citations.is_none());
    for row in &mut stored {
        row.citations = None;
    }
    assert_eq!(stored, transcript);
}
