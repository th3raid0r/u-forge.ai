use super::*;

#[gpui::test]
fn retry_retains_legacy_recovery_pins_through_queued_stop(cx: &mut TestAppContext) {
    legacy_recovery(cx, Scenario::Retry);
}

#[gpui::test]
fn chat_retry_retains_pinned_saves_before_dispatch_without_a_write_binding(
    cx: &mut TestAppContext,
) {
    legacy_recovery(cx, Scenario::ChatRetry);
}

#[gpui::test]
fn retry_while_pinning_is_locked_keeps_the_transcript(cx: &mut TestAppContext) {
    legacy_recovery(cx, Scenario::Locked);
}

#[gpui::test]
fn new_chat_clears_only_the_failed_pin_notice(cx: &mut TestAppContext) {
    legacy_recovery(cx, Scenario::NewChat);
}

#[gpui::test]
fn stale_save_after_winners_new_chat_cannot_erase_legacy_pins(cx: &mut TestAppContext) {
    legacy_recovery(cx, Scenario::ReplacedRows);
}

#[derive(PartialEq)]
enum Scenario {
    Retry,
    ChatRetry,
    Locked,
    NewChat,
    ReplacedRows,
}

fn legacy_recovery(cx: &mut TestAppContext, scenario: Scenario) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let world = binding.world_id();
    let pier = graph.add_object(echo("Pier")).unwrap();
    let hill = graph.add_object(echo("Hill")).unwrap();
    let panel = open(cx, dir.path(), &graph);
    let store = ChatHistoryStore::open(dir.path()).unwrap();
    let session = store.create_session("Legacy", None).unwrap();
    // Pre-upgrade host reports had IDs but no receipts or citation sidecar.
    let report = serde_json::json!({
        "earlier": false,
        "summary": "Saved this attempt: 2 items · 0 links.\nLink addition refused: Missing endpoint.",
        "details": "Item save: Pier\nItem save: Hill\nScript call 4 · Link update: not confirmed.",
        "ids": [pier, hill]
    });
    let messages = [
        StoredChatMessage {
            chat: None,
            role: StoredRole::User,
            mutation_run: Some(binding.clone()),
            citations: None,
            text: "Save both places".into(),
            tool_call: None,
        },
        StoredChatMessage {
            chat: None,
            role: StoredRole::Recovery,
            mutation_run: None,
            citations: None,
            text: report.to_string(),
            tool_call: None,
        },
    ];
    store.save_session(&session, "Legacy", &messages).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("chat_history.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    panel.update(cx, |p, cx| {
        p.session_list = store.list_sessions().unwrap();
        p.load_session(&session, cx);
        let row = p.messages[1].read(cx);
        assert!(row.pending_pin.is_some());
        assert_eq!(p.citation_target(row, pier), None);
        p.set_agent(
            GraphAgent::new(
                "http://127.0.0.1:1/v1",
                graph.clone(),
                Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
                None,
                "system",
            )
            .unwrap(),
        );
        p.begin_capability_initialization();
        assert!(p.can_retry());
    });
    if matches!(scenario, Scenario::Locked | Scenario::NewChat) {
        panel.update(cx, |p, cx| {
            let before = p.messages.clone();
            p.retry_message(before[0].entity_id(), cx);
            assert_eq!(p.messages, before);
            assert!(p.queued_send.is_none() && !p.has_active_run());
            assert!(p.stream_cancellation.is_none());
            assert_eq!(store.load_messages(&session).unwrap(), messages);
            assert!(matches!(
                p.composer_notice,
                Some(ComposerNotice::ReopenChat(_))
            ));
        });
        drop(db);
        panel.update(cx, |p, cx| {
            if scenario == Scenario::NewChat {
                p.new_session(cx);
                assert!(p.current_session_id.is_none());
            } else {
                p.load_session(&session, cx);
                assert_eq!(p.citation_target(p.messages[1].read(cx), pier), Some((world, "place:echo-north")));
            }
            assert!(p.composer_notice.is_none(), "retry notice outlived recovery");
            p.set_connect_failed("Disconnected");
            p.load_session(&session, cx);
            assert!(matches!(&p.composer_notice, Some(ComposerNotice::Error(msg)) if msg == "Disconnected"));
            p.new_session(cx);
            assert!(matches!(&p.composer_notice, Some(ComposerNotice::Error(msg)) if msg == "Disconnected"));
        });
        return;
    }
    drop(db);
    let winner = open(cx, dir.path(), &graph);
    winner.update(cx, |p, cx| {
        assert_eq!(
            p.citation_target(p.messages[1].read(cx), pier),
            Some((world, "place:echo-north"))
        );
        if scenario == Scenario::ReplacedRows {
            p.push_text_message(
                ChatMessageRole::Assistant,
                "Winner's continuation".into(),
                cx,
            );
            p.new_session(cx);
        }
    });
    let pinned = store.load_rows(&session).unwrap();
    assert!(pinned[1].1.citations.is_some());
    if scenario == Scenario::ReplacedRows {
        panel.update(cx, |p, cx| p.new_session(cx));
        let reopened = open(cx, dir.path(), &graph);
        reopened.read_with(cx, |p, cx| {
            assert_eq!(
                p.citation_target(p.messages[1].read(cx), pier),
                Some((world, "place:echo-north"))
            );
            assert_eq!(p.messages[2].read(cx).text(), "Winner's continuation");
        });
        assert_eq!(store.load_rows(&session).unwrap(), pinned);
        return;
    }
    let pre_dispatch = panel.update(cx, |p, cx| {
        if scenario == Scenario::ChatRetry {
            p.set_assistant_mode(AssistantMode::Chat);
        }
        p.retry_message(p.messages[1].entity_id(), cx);
        let queued = p.queued_send.as_ref().unwrap();
        if scenario == Scenario::ChatRetry {
            assert_eq!(queued.assistant_mode, AssistantMode::Chat);
        }
        let expected = (scenario != Scenario::ChatRetry).then_some(&binding);
        assert_eq!(queued.binding.as_ref(), expected);
        let saved = store.load_messages(&session).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].mutation_run.as_ref(), expected);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&saved[1].text).unwrap()["earlier"],
            true
        );
        assert!(p.has_active_run());
        saved
    });
    if scenario != Scenario::ChatRetry {
        panel.update(cx, |p, cx| p.stop_stream(cx));
    }
    graph.delete_object(pier).unwrap();
    let mut replacement = echo("Replacement");
    replacement.id = pier;
    graph.add_object(replacement).unwrap();
    let reopened = open(cx, dir.path(), &graph);
    reopened.read_with(cx, |p, cx| {
        if scenario == Scenario::ChatRetry {
            let prompt = p.messages[0].read(cx);
            assert_eq!(prompt.chat.as_ref().unwrap().world, world);
            assert!(prompt.mutation_run.is_none());
        }
        let row = p.messages[1].read(cx);
        assert!(row.copy_text().contains("Earlier attempt"));
        assert!(row.copy_text().contains("Item save: Pier"));
        assert!(!row.copy_text().contains("refused"));
        assert!(!row.copy_text().contains("not confirmed"));
        assert_eq!(
            p.citation_target(row, hill),
            Some((world, "place:echo-north-2"))
        );
        assert_eq!(p.citation_target(row, pier), None);
        assert_eq!(row.citations, pinned[1].1.citations);
    });
    assert_eq!(pre_dispatch[1].citations, pinned[1].1.citations);
    if scenario == Scenario::ChatRetry {
        panel.update(cx, |p, cx| p.stop_stream(cx));
    }
    panel.read_with(cx, |p, _| assert!(!p.has_active_run()));
}
