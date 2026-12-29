use super::*;
use gpui::TestAppContext;
use u_forge_core::{EdgeType, ObjectMetadata};

fn saved(
    operation: Op,
    node: ObjectId,
    edges: Vec<EdgeKey>,
    replayed: Option<bool>,
) -> WriteAttempt {
    WriteAttempt {
        script_call: None,
        operation,
        status: WriteStatus::Saved {
            operation_id: uuid::Uuid::new_v4().to_string(),
            node,
            edges,
            replayed,
        },
    }
}

fn panel(cx: &mut TestAppContext, path: &Path) -> Entity<ChatPanel> {
    cx.update(UiTheme::init);
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
    cx.new(|cx| ChatPanel::new("system".into(), path, rt, false, cx))
}

#[gpui::test]
fn stopped_after_publication_keeps_host_evidence_without_tool_result(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(dir.path()).unwrap();
    let panel = panel(cx, dir.path());
    panel.update(cx, |panel, cx| {
        panel.run_reducer.begin();
        panel.streaming = true;
        let user = panel.push_text_message(ChatMessageRole::User, "Build the station".into(), cx);
        let binding = graph.begin_mutation_run(None, true).unwrap();
        user.update(cx, |user, _| user.mutation_run = Some(binding.clone()));
        panel.apply_run_event(
            ChatRunEvent::ToolCallStart {
                internal_id: "program".into(),
                name: "run_js".into(),
                args_display: "{}".into(),
            },
            cx,
        );
        let request = binding.request(0, "upsert_node", ()).unwrap();
        let edit = graph.begin_create(ObjectMetadata::new("faction".into(), "Night shift".into()));
        let receipt = graph
            .commit_mutation(&request, &edit, &CancellationToken::new())
            .unwrap();
        let id = receipt.node;
        let mut attempt = saved(Op::UpsertNode, id, vec![], Some(false));
        if let WriteStatus::Saved { operation_id, .. } = &mut attempt.status {
            *operation_id = receipt.operation_id.to_string();
        }
        let report = summarize(vec![attempt], Some(&graph));
        let generation = panel.run_reducer.generation;
        let stopped = || ChatRunEvent::joined(ChatRunTerminal::Cancelled, Some(report.clone()));
        panel.apply_generation_event(generation - 1, stopped(), cx);
        assert!(panel.streaming);
        panel.apply_generation_event(generation, stopped(), cx);
        panel.apply_generation_event(generation, stopped(), cx);
        assert!(!panel.streaming);
        assert_eq!(panel.messages.len(), 4);
        assert_eq!(panel.messages[2].read(cx).text(), "[Cancelled]");
        let row = panel.messages[3].read(cx);
        assert!(row.text().contains("1 item · 0 links"));
        assert_eq!(row.visible_references(), &[id]);
        assert!(row.copy_text().contains("Night shift"));
        let session = panel.current_session_id.clone().unwrap();
        panel.new_session(cx);
        panel.apply_generation_event(generation, stopped(), cx);
        assert!(panel.messages.is_empty());
        panel.load_session(&session, cx);
        assert_eq!(panel.messages[3].read(cx).visible_references(), &[id]);

        // Replacing the answer on retry must not discard its committed evidence.
        panel.set_agent(
            GraphAgent::new(
                "http://127.0.0.1:1/v1",
                Arc::new(graph),
                Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
                None,
                "system",
            )
            .unwrap(),
        );
        panel.begin_capability_initialization();
        panel.retry_message(panel.messages[2].entity_id(), cx);
        let saved = ChatHistoryStore::open(dir.path())
            .unwrap()
            .load_messages(&session)
            .unwrap();
        assert_eq!(saved.len(), 2, "persist earlier changes before redispatch");
        assert_eq!(saved[0].mutation_run.as_ref(), Some(&binding));
        assert!(panel.queued_send.as_ref().unwrap().history.is_empty());
        panel.apply_run_event(
            ChatRunEvent::joined(ChatRunTerminal::Cancelled, Some(summarize(vec![], None))),
            cx,
        );
        panel.new_session(cx);
        panel.load_session(&session, cx);
        let earlier = panel.messages[1].read(cx);
        assert_eq!(earlier.visible_references(), &[id]);
        assert!(earlier.copy_text().contains("Earlier attempt"));
        assert!(earlier.copy_text().contains("Night shift"));
        assert!(
            panel
                .messages
                .last()
                .unwrap()
                .read(cx)
                .text()
                .contains("this attempt")
        );

        // Retry again: only the actual save belongs to the earlier attempt.
        panel.retry_message(panel.messages[0].entity_id(), cx);
        let saved = ChatHistoryStore::open(dir.path())
            .unwrap()
            .load_messages(&session)
            .unwrap();
        assert_eq!(saved.len(), 2, "do not carry forward a no-writes status");
        assert_eq!(saved[0].mutation_run.as_ref(), Some(&binding));
        assert_eq!(panel.messages[1].read(cx).visible_references(), &[id]);
        panel.stop_stream(cx);
    });
}

#[gpui::test]
fn delete_response_keeps_adjacent_turns_and_the_prompt(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    panel.update(cx, |panel, cx| {
        use ChatMessageRole::*;
        let first = panel.push_text_message(User, "Who owns the ferry?".into(), cx);
        let owner = panel.push_text_message(Assistant, "Captain Mara.".into(), cx);
        let prompt = panel.push_text_message(User, "Why is it moored?".into(), cx);
        panel.run_reducer.begin();
        panel.streaming = true;
        panel.apply_run_event(ChatRunEvent::ReasoningDelta("Check the ledger.".into()), cx);
        panel.apply_run_event(ChatRunEvent::TextDelta("Let me look.".into()), cx);
        panel.apply_run_event(
            ChatRunEvent::ToolCallStart {
                internal_id: "ledger".into(),
                name: "search".into(),
                args_display: r#"{"query":"ferry wages"}"#.into(),
            },
            cx,
        );
        panel.apply_run_event(
            ChatRunEvent::ToolResult {
                internal_id: "ledger".into(),
                content: "Three months unpaid.".into(),
            },
            cx,
        );
        panel.apply_run_event(ChatRunEvent::TextDelta("The crew is on strike.".into()), cx);
        panel.delete_message_at(6, cx);
        assert_eq!(panel.messages.len(), 7, "cannot delete while streaming");
        panel.apply_run_event(
            ChatRunEvent::joined(ChatRunTerminal::Cancelled, Some(summarize(vec![], None))),
            cx,
        );
        let next = panel.push_text_message(Macro, "Check tide tables".into(), cx);
        let tide = panel.push_text_message(Assistant, "High tide at dawn.".into(), cx);
        panel.delete_message_at(6, cx);
        assert_eq!(panel.messages, [first, owner, prompt, next, tide]);
        let session = panel.current_session_id.as_ref().unwrap();
        let stored = ChatHistoryStore::open(dir.path())
            .unwrap()
            .load_messages(session)
            .unwrap();
        assert_eq!(
            stored,
            panel
                .messages
                .iter()
                .map(|m| m.read(cx).to_stored())
                .collect::<Vec<_>>()
        );
    });
}

#[gpui::test]
fn retry_replaces_status_only_failure_and_later_turns(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    panel.update(cx, |panel, cx| {
        panel.chat_provider = Some(LemonadeChatProvider::new(
            "http://127.0.0.1:1/v1",
            "offline",
        ));
        panel.begin_capability_initialization();
        let prompt = "When does the ferry leave?";
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        panel.send_turn(
            prompt.into(),
            Ok(Some(binding)),
            None,
            Default::default(),
            cx,
        );
        let refusal = summarize(
            vec![WriteAttempt {
                script_call: None,
                operation: Op::UpsertNode,
                status: WriteStatus::Refused("Check the timetable."),
            }],
            None,
        );
        panel.apply_run_event(
            ChatRunEvent::joined(ChatRunTerminal::Success { full_text: None }, Some(refusal)),
            cx,
        );
        assert_eq!(panel.messages.len(), 2);
        assert_eq!(panel.messages[1].read(cx).role, ChatMessageRole::Recovery);
        panel.send_with_text("Who could row us across?".into(), cx);
        panel.stop_stream(cx);
        for attempt in ["Fog", "Flood"] {
            panel.retry_message(panel.messages[0].entity_id(), cx);
            assert_eq!(panel.queued_send.as_ref().unwrap().text, prompt);
            assert_eq!(panel.messages.len(), 2, "only prompt and pending response");
            panel.apply_run_event(
                ChatRunEvent::joined(
                    ChatRunTerminal::AgentFailure(attempt.into()),
                    Some(summarize(vec![], None)),
                ),
                cx,
            );
            let session = panel.current_session_id.clone().unwrap();
            panel.new_session(cx);
            panel.load_session(&session, cx);
            assert_eq!(panel.messages.len(), 3);
            assert!(panel.messages[1].read(cx).text().contains(attempt));
            assert!(
                panel.messages[2]
                    .read(cx)
                    .text()
                    .contains("No writes attempted")
            );
        }
        panel.delete_message_at(2, cx);
        assert_eq!(panel.messages.len(), 1);
        assert_eq!(panel.messages[0].read(cx).text(), prompt);
    });
}

#[gpui::test]
fn retry_keeps_saved_edits_once_and_only_the_current_refusal(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    let graph = KnowledgeGraph::new(dir.path()).unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let [crew, pier, mill] = std::array::from_fn(|_| ObjectId::new_v4());
    let berth = |to| EdgeKey::plain(crew, to, EdgeType::new("moored_at"));
    let edits = [
        saved(Op::Patch, crew, vec![], Some(false)),
        saved(Op::Move, crew, vec![berth(pier), berth(mill)], Some(false)),
    ];
    let result = |replay, reason| {
        let mut writes = edits.to_vec();
        for write in &mut writes {
            if let WriteStatus::Saved { replayed, .. } = &mut write.status {
                *replayed = Some(replay);
            }
        }
        writes.push(WriteAttempt {
            operation: Op::Link,
            script_call: Some(3),
            status: WriteStatus::Refused(reason),
        });
        writes.push(WriteAttempt {
            operation: Op::UpdateLink,
            script_call: Some(4),
            status: WriteStatus::Unconfirmed,
        });
        ChatRunEvent::joined(
            ChatRunTerminal::Success { full_text: None },
            Some(summarize(writes, None)),
        )
    };
    panel.update(cx, |panel, cx| {
        panel.chat_provider = Some(LemonadeChatProvider::new(
            "http://127.0.0.1:1/v1",
            "offline",
        ));
        panel.begin_capability_initialization();
        panel.send_turn(
            "Move the ferry to the mill and link the new crew.".into(),
            Ok(Some(binding.clone())),
            None,
            Default::default(),
            cx,
        );
        panel.apply_run_event(result(false, "Missing crew."), cx);
        let session = panel.current_session_id.clone().unwrap();
        let original = panel.messages[1].read(cx).receipts().to_vec();
        for reason in ["Missing captain.", "Missing mate."] {
            panel.retry_message(panel.messages[0].entity_id(), cx);
            let queued = panel.queued_send.as_ref().unwrap();
            assert_eq!(queued.binding.as_ref(), Some(&binding));
            panel.apply_run_event(result(true, reason), cx);
            panel.new_session(cx);
            panel.load_session(&session, cx);
            assert_eq!(panel.messages.len(), 3, "prompt, saves, current report");
            let earlier = panel.messages[1].read(cx);
            assert_eq!(earlier.visible_references(), &[crew, pier, mill]);
            assert_eq!(earlier.receipts().len(), 2);
            for (receipt, saved) in earlier.receipts().iter().zip(&original) {
                assert_eq!(receipt.operation, saved.operation);
                assert_eq!(receipt.replayed, Some(false));
            }
            let text = earlier.copy_text();
            assert!(text.contains("Property edit") && text.contains("Link move"));
            assert!(!text.contains("refused"), "{text}");
            assert!(!text.contains("not confirmed"), "{text}");
            let current = panel.messages[2].read(cx).copy_text();
            assert!(current.contains(reason) && current.contains("Replayed 2"));
            assert!(current.contains("not confirmed"));
        }
    });
}

#[test]
fn retry_keeps_new_saves_alongside_replayed_operations() {
    let id = ObjectId::new_v4();
    let replay = saved(Op::Patch, id, vec![], Some(true));
    let mut reported = HashSet::new();
    // A replay can be the first evidence we saw after an interrupted delivery.
    let first = summarize(vec![replay.clone()], None).row;
    assert!(first.saved_changes(&mut reported).is_some());
    let next = summarize(vec![replay, saved(Op::Visibility, id, vec![], None)], None).row;
    let earlier = next.saved_changes(&mut reported).unwrap();
    assert_eq!(earlier.receipts.len(), 1);
    assert_eq!(earlier.receipts[0].operation, next.receipts[1].operation);
    assert!(earlier.details.contains("Visibility change"));
    assert!(!earlier.details.contains("Property edit"));
    assert!(next.saved_changes(&mut reported).is_none());
}

#[gpui::test]
fn frustration_keeps_partial_answer_edits_and_refusal_after_reopen(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    let id = ObjectId::new_v4();
    let writes = vec![
        saved(Op::UpsertNode, id, vec![], Some(false)),
        WriteAttempt {
            operation: Op::UpsertEdge,
            script_call: Some(2),
            status: WriteStatus::Refused("Check both endpoints."),
        },
    ];
    panel.update(cx, |panel, cx| {
        panel.run_reducer.begin();
        panel.streaming = true;
        panel.apply_run_event(ChatRunEvent::TextDelta("Partial brief".into()), cx);
        panel.apply_run_event(
            ChatRunEvent::joined(
                ChatRunTerminal::RepeatStop {
                    reason: "No new graph evidence.".into(),
                    model_calls: 4,
                },
                Some(summarize(writes, None)),
            ),
            cx,
        );
        let session = panel.current_session_id.clone().unwrap();
        panel.new_session(cx);
        panel.load_session(&session, cx);
        let answer = panel.messages[0].read(cx);
        assert_eq!(answer.answer_source(), Some("Partial brief"));
        assert!(answer.text().contains("No new graph evidence."));
        assert!(answer.text().contains("4 model call(s)"));
        let row = panel.messages[1].read(cx);
        assert!(row.text().contains("Check both endpoints."));
        assert_eq!(row.visible_references(), &[id]);
    });
}

#[gpui::test]
fn limit_preserves_partial_answer_counts_distinct_items_and_explains_refusals(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    let (a, b) = (ObjectId::new_v4(), ObjectId::new_v4());
    let link = EdgeKey::plain(a, b, EdgeType::new("protects"));
    let mut writes = vec![saved(Op::UpsertNode, a, vec![], Some(false)); 4];
    writes.push(saved(Op::UpsertEdge, a, vec![link.clone()], Some(false)));
    writes.push(saved(Op::UpdateLink, a, vec![link], Some(false)));
    writes.push(WriteAttempt {
        operation: Op::Patch,
        script_call: Some(3),
        status: WriteStatus::Refused("Read the current version."),
    });
    panel.update(cx, |panel, cx| {
        panel.run_reducer.begin();
        panel.streaming = true;
        panel.apply_run_event(ChatRunEvent::TextDelta("Partial brief".into()), cx);
        panel.apply_run_event(
            ChatRunEvent::joined(
                ChatRunTerminal::TurnLimit { max_turns: 24 },
                Some(summarize(writes, None)),
            ),
            cx,
        );
        let session = panel.current_session_id.clone().unwrap();
        panel.new_session(cx);
        panel.load_session(&session, cx);
        let answer = panel.messages[0].read(cx);
        assert_eq!(answer.answer_source(), Some("Partial brief"));
        assert!(
            answer
                .text()
                .contains("File → Settings… → Assistant → Tool turns")
        );
        let row = panel.messages[1].read(cx);
        assert!(row.text().contains("1 item · 1 link."));
        assert!(
            row.text()
                .contains("Script call 3 · Property edit refused: Read the current version.")
        );
        assert_eq!(row.visible_references(), &[a, b]);
        assert!(!row.text().contains(&a.to_string()));
        assert!(row.copy_text().contains(&b.to_string()));
        assert!(row.copy_text().contains("protects"));
    });
}

#[gpui::test]
fn no_writes_differs_from_direct_chat_refusals_and_uncertainty(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let panel = panel(cx, dir.path());
    panel.update(cx, |panel, cx| {
        for (report, expected) in [
            (None, "[Cancelled]"),
            (Some(vec![]), "No writes attempted"),
            (
                Some(vec![WriteAttempt {
                    script_call: None,
                    operation: Op::UpsertEdge,
                    status: WriteStatus::Refused("Check the source."),
                }]),
                "No changes saved.",
            ),
            (
                Some(vec![WriteAttempt {
                    script_call: None,
                    operation: Op::UpsertEdge,
                    status: WriteStatus::Unconfirmed,
                }]),
                "not confirmed",
            ),
        ] {
            panel.run_reducer.begin();
            panel.streaming = true;
            panel.apply_run_event(
                ChatRunEvent::ToolCallStart {
                    internal_id: "script".into(),
                    name: "run_js".into(),
                    args_display: "{}".into(),
                },
                cx,
            );
            panel.apply_run_event(
                ChatRunEvent::ToolResult {
                    internal_id: "script".into(),
                    content: r#"{"value":"I saved ten items"}"#.into(),
                },
                cx,
            );
            panel.apply_run_event(
                ChatRunEvent::joined(
                    ChatRunTerminal::Cancelled,
                    report.map(|writes| summarize(writes, None)),
                ),
                cx,
            );
            let text = panel.messages.last().unwrap().read(cx).text();
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains("ten items"));
            if expected == "not confirmed" {
                assert!(!text.contains("No changes saved"));
            }
        }
    });
}

#[test]
fn a_finished_answer_does_not_hide_a_refusal_but_supersession_drops_it() {
    let report = summarize(
        vec![WriteAttempt {
            script_call: Some(1),
            operation: Op::UpsertNode,
            status: WriteStatus::Refused("Check the required fields."),
        }],
        None,
    );
    assert!(matches!(
        ChatRunEvent::joined(
            ChatRunTerminal::Success {
                full_text: Some("Done".into())
            },
            Some(report.clone())
        ),
        ChatRunEvent::ReportedTerminal(_, _)
    ));
    assert!(matches!(
        ChatRunEvent::joined(ChatRunTerminal::Superseded, Some(report)),
        ChatRunEvent::Terminal(ChatRunTerminal::Superseded)
    ));
}

#[test]
fn move_and_removal_keep_both_keys_and_replays_are_not_new_items() {
    let [a, b, c] = std::array::from_fn(|_| ObjectId::new_v4());
    let link = |to| EdgeKey::plain(a, to, EdgeType::new("knows"));
    let report = summarize(
        vec![
            saved(Op::Move, a, vec![link(b), link(c)], Some(false)),
            saved(Op::Unlink, a, vec![link(c)], Some(false)),
            saved(Op::Visibility, a, vec![], Some(true)),
            saved(Op::Replace, b, vec![], None),
        ],
        None,
    );
    assert_eq!(report.row.ids, [a, b, c]);
    assert!(report.row.summary.contains("1 link move · 1 link removal"));
    assert!(report.row.summary.contains("Replayed 1"));
    assert!(report.row.summary.contains("Confirmed 1"));
    assert!(!report.row.summary.contains("1 item"));
}
