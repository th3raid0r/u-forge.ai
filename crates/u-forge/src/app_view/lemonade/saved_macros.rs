use super::*;
use gpui::TestAppContext;
use u_forge_core::{ChunkType, ObjectBuilder, ingest::embed_all_chunks};
use u_forge_documents::{CancelToken, Import, Library, Passage, Retrieval};

#[path = "../../../../u-forge-documents/tests/common/mod.rs"]
mod common;

fn isolated_profile() -> Option<std::path::PathBuf> {
    // Run with a private global library and the production beside-executable plugin lookup.
    let exe = std::env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    if exe.file_name().unwrap() != "macro-fixture" {
        let dir = tempfile::tempdir_in(root).unwrap();
        let child = dir.path().join("macro-fixture");
        std::fs::hard_link(&exe, &child).unwrap();
        let plugin = "librpi_codemode.so";
        let asset =
            std::env::var_os("UFORGE_TEST_PI_PLUGIN").expect("path to make pi-plugin asset");
        std::os::unix::fs::symlink(
            std::fs::canonicalize(asset).unwrap(),
            dir.path().join(plugin),
        )
        .unwrap();
        let status = std::process::Command::new(child)
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("XDG_DATA_HOME", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        return None;
    }
    Some(root.to_owned())
}

fn connected_search(
    config: &std::path::Path,
    server: &crate::startup_tests::FakeLemonade,
    ownership: LemonadeOwnership,
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<AppView>,
    Arc<common::Model>,
    u_forge_core::ObjectId,
) {
    cx.update(crate::UiTheme::init);
    std::fs::write(
        config,
        "[chat]\nrerank = false\nassistant_mode = 'tool'\npreferred_device = 'cpu'\n[embedding.standard]\nllamacpp_device = 'cpu'\n",
    )
    .unwrap();
    let view = server.desktop_with_ownership(config, ownership, cx);
    let (chat, search, graph, rt) = view.read_with(cx, |v, _| {
        (
            v.chat_panel.clone(),
            v.search_panel.clone(),
            v.state.graph.clone(),
            v.state.tokio_rt.clone(),
        )
    });
    let id = ObjectBuilder::location("Spillway".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(
            id,
            "A broken floodgate threatens the mill.".into(),
            ChunkType::UserNote,
        )
        .unwrap();
    let model = Arc::new(common::Model::default());
    let queue = rt.block_on(async { model.queue() });
    for target in [EmbeddingTarget::Standard, EmbeddingTarget::HighQuality] {
        rt.block_on(embed_all_chunks(&graph, &queue, target))
            .unwrap();
    }
    model.inputs.lock().unwrap().clear();
    view.update(cx, |v, cx| {
        v.set_library_queues(Some(queue.clone()), Some(queue.clone()), cx);
        search.update(cx, |p, _| {
            p.managed_demand = ownership == LemonadeOwnership::Embedded;
            p.set_queues(Some(queue.clone()), Some(queue.clone()));
        });
        chat.update(cx, |p, _| {
            p.set_agent(
                GraphAgent::new_with_connection(
                    server.connection(),
                    graph.clone(),
                    Arc::new(queue.clone()),
                    Some(Arc::new(queue)),
                    "system",
                )
                .unwrap(),
            );
        });
    });
    (view, model, id)
}

#[gpui::test]
#[ignore = "run make pi-plugin first; uses the desktop's native Code Mode plugin"]
fn connected_macro_after_failed_inventory_uses_the_same_routes_as_search(cx: &mut TestAppContext) {
    let Some(root) = isolated_profile() else {
        return;
    };
    let server = crate::startup_tests::FakeLemonade::configured();
    let (view, retired, id) = connected_search(
        &root.join("u-forge.toml"),
        &server,
        LemonadeOwnership::Embedded,
        cx,
    );
    let (chat, search) = view.read_with(cx, |v, _| (v.chat_panel.clone(), v.search_panel.clone()));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(chat.clone(), window, cx));
    let run = |cx: &mut gpui::VisualTestContext| {
        let result = ChatPanel::run_saved_fixture(
            &chat,
            cx,
            true,
            r#"
            const r = await graph.search({mode:"hybrid",query:"floodgate"});
            return [r.outcomes.standard_semantic.status, r.outcomes.high_quality_semantic.status,
                    r.outcomes.fts.status, r.hits[0].id];
        "#,
        );
        serde_json::from_str::<serde_json::Value>(&result).unwrap()
    };
    assert_eq!(
        run(cx),
        serde_json::json!(["applied", "applied", "applied", id])
    );
    assert_eq!(
        std::mem::take(&mut *retired.inputs.lock().unwrap()),
        ["floodgate", "floodgate"]
    );

    server.fail_models(true);
    search.update(cx, |p, cx| p.submit_test_query("floodgate", cx));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert_eq!(v.lemonade_init_state, LemonadeInitState::Degraded)
    });
    search.read_with(cx, |p, _| {
        assert!(p.test_used_words_without_standard_semantics());
        assert!(p.has_test_result(id));
    });
    let result = run(cx);
    assert!(retired.inputs.lock().unwrap().is_empty(), "{result}");
    assert_eq!(
        result,
        serde_json::json!(["unavailable", "unavailable", "applied", id])
    );
}

fn answer_with_search(
    turns: &std::sync::mpsc::Receiver<crate::startup_tests::HeldTurn>,
    query: &str,
) -> String {
    use crate::startup_tests::tool_response;
    use serde_json::json;

    let next = || {
        turns
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
    };
    let call = json!({"index":0,"id":"leads","type":"function",
            "function":{"name":"search_hybrid","arguments":json!({"query":query}).to_string()}});
    next()
        .reply
        .send(tool_response(
            json!({"role":"assistant","tool_calls":[call]}),
            "tool_calls",
        ))
        .unwrap();
    let continuation = next();
    let messages = continuation.request["messages"].as_array().unwrap();
    let text = messages.last().unwrap()["content"].as_str().unwrap();
    continuation
        .reply
        .send(tool_response(
            json!({"role":"assistant","content":"Ask the miller."}),
            "stop",
        ))
        .unwrap();
    text.to_owned()
}

#[gpui::test]
#[ignore = "run make pi-plugin first; uses the desktop's native Code Mode plugin"]
fn saved_best_match_changes_panel_tool_and_macro_ranking(cx: &mut TestAppContext) {
    use serde_json::{Value, json};
    use u_forge_core::HybridSearchConfig;
    let Some(root) = isolated_profile() else {
        return;
    };
    let config = root.join("u-forge.toml");
    let server = crate::startup_tests::FakeLemonade::configured();
    let turns = server.hold_turns();
    let (view, model, spillway) =
        connected_search(&config, &server, LemonadeOwnership::External, cx);
    let (chat, search, graph, rt) = view.read_with(cx, |v, _| {
        (
            v.chat_panel.clone(),
            v.search_panel.clone(),
            v.state.graph.clone(),
            v.state.tokio_rt.clone(),
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(chat.clone(), window, cx));
    // A newly posted order has Words but isn't in either vector index yet.
    // The model maps the question to the older floodgate lead instead.
    let order = ObjectBuilder::location("Mill office".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(
            order,
            "Do not release water until the miller returns.".into(),
            ChunkType::UserNote,
        )
        .unwrap();
    let query = "release water?";
    for (fts_limit, semantic_limit, limit, alpha, boost, expected) in [
        (15, 25, 2, 0.6, 3.5, vec![spillway, order]),
        (10, 30, 1, 0.1, 2.5, vec![order]),
    ] {
        let mut draft = AppConfig::load(&config).unwrap();
        draft.chat.fts_limit = fts_limit;
        draft.chat.semantic_limit = semantic_limit;
        draft.chat.search_limit = limit;
        draft.chat.alpha = alpha;
        draft.chat.hq_semantic_boost = boost;
        view.update(cx, |v, cx| {
            // Populate the application draft before using the normal Save path.
            v.select_preferences(false, cx);
            v.settings_view
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.discard(&draft, cx));
            v.apply_settings(false, cx);
        });
        let saved = HybridSearchConfig::from(&AppConfig::load(&config).unwrap().chat);
        assert_eq!(saved, HybridSearchConfig::from(&draft.chat));
        search.update(cx, |p, cx| p.submit_test_query(query, cx));
        cx.run_until_parked();
        let (request, ranked) = search.read_with(cx, |p, _| p.test_ranking());
        assert_eq!(request, saved.best_match(None, None, None));
        assert_eq!(ranked, expected);

        let run = chat.update(cx, |p, cx| {
            p.send_cpu_test_message("Who can release the water?", cx)
        });
        let text = answer_with_search(&turns, query);
        rt.block_on(run).unwrap();
        cx.run_until_parked();

        let reply = ChatPanel::run_saved_fixture(
            &chat,
            cx,
            true,
            r#"
            const r = await graph.search({mode:"hybrid", query:"release water?"});
            return {requested:r.requested,coverage:r.coverage,
                    hits:r.hits.map(h => [h.id,h.name,h.rrf_score])};
        "#,
        );
        let script: Value = serde_json::from_str(&reply).unwrap();
        let requested: Value =
            serde_json::from_str(&serde_json::to_string(&request.requested).unwrap()).unwrap();
        assert_eq!(script["requested"], requested);
        assert_eq!(script["coverage"]["fts"]["limit"], fts_limit);
        for lane in ["standard_semantic", "high_quality_semantic"] {
            assert_eq!(script["coverage"][lane]["limit"], semantic_limit);
        }
        assert_eq!(script["coverage"]["nodes"]["limit"], limit);
        assert_eq!(script["hits"].as_array().unwrap().len(), ranked.len());
        assert_eq!(text.matches("[cite: ").count(), ranked.len(), "{text}");
        for (i, id) in ranked.iter().enumerate() {
            let hit = &script["hits"][i];
            assert_eq!(hit[0], json!(id));
            let name = hit[1].as_str().unwrap();
            let score = hit[2].as_f64().unwrap();
            let prefix = format!("[{}] {name} (location) [id: {id}]", i + 1);
            assert!(
                text.lines().any(|line| line.starts_with(&prefix)
                    && line.contains(&format!("score: {score:.4}"))),
                "{text}"
            );
        }
        assert_eq!(
            std::mem::take(&mut *model.inputs.lock().unwrap()),
            [query; 6]
        );
        eprintln!("{request:?}: {ranked:?}\n{reply}\n{text}");
    }
}

#[gpui::test]
#[ignore = "run make pi-plugin first; uses the desktop's native Code Mode plugin"]
fn saved_pdf_standard_without_chat(cx: &mut TestAppContext) {
    let Some(root) = isolated_profile() else {
        return;
    };
    cx.update(crate::UiTheme::init);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let config = root.join("u-forge.toml");
    std::fs::write(&config, "").unwrap();
    let view = server.desktop(&config, cx);
    let (panel, rt) = view.read_with(cx, |v, _| (v.chat_panel.clone(), v.state.tokio_rt.clone()));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    let path = u_forge_core::UserPaths::discover().unwrap().data_dir;
    assert_eq!(path, root.join("u-forge"));
    let mut library = Library::open_in(&path).unwrap();
    let source = library.stage("Salt", b"Salt").unwrap();
    let cancel = CancelToken::new();
    library
        .publish(
            &Import {
                conversion: None,
                format: u_forge_documents::Format::PDF,
                source: source.clone(),
                pages_done: 1,
                pages_selected: 1,
                issues: vec![],
                passages: vec![Passage {
                    source: source.clone(),
                    item_ref: "#/texts/0".into(),
                    location: None,
                    regions: vec![],
                    headings: vec![],
                    text: "Open the floodgate".into(),
                    table: None,
                }],
            },
            &cancel,
        )
        .unwrap();
    let first = Arc::new(common::Model::default());
    let next = Arc::new(common::Model::default());
    let queue = rt.block_on(async { first.queue() });
    let high = Arc::new(common::Model {
        version: 1,
        ..Default::default()
    });
    let hq = rt.block_on(async { high.queue() });
    rt.block_on(Retrieval::from(library).index_for_meaning(
        &source,
        &queue,
        Some(&hq),
        &u_forge_core::queue::CancellationToken::new(),
    ))
    .unwrap();
    first.inputs.lock().unwrap().clear();
    high.inputs.lock().unwrap().clear();
    let activate = |queue, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |v, cx| {
            let catalog = LemonadeServerCatalog::default();
            let config = &v.state.app_config;
            let chat = prepare_lemonade_chat(server.connection(), &catalog, config);
            assert!(chat.provider.is_none());
            let plan = RetrievalPlan::for_indexing(&catalog, config, &v.state.graph).unwrap();
            v.apply_lemonade_activation(
                LemonadeActivation {
                    routes: Routes::new(&chat, &plan),
                    queue,
                    hq_queue: Some(hq.clone()),
                    chat,
                    retrieval_status: None,
                },
                cx,
            );
        });
    };
    let run = |cx: &mut gpui::VisualTestContext| {
        let result = ChatPanel::run_saved_fixture(
            &panel,
            cx,
            false,
            r#"
                const [book] = await documents.list();
                const r = await documents.hybrid({
                    document_id: book.source.document_id, query: "floodgate"
                });
                return [r.outcomes.standard_semantic.status, r.outcomes.high_quality_semantic.status, r.outcomes.fts.status,
                        r.hits[0].passage.text];
            "#,
        );
        eprintln!("saved PDF: {result}");
        serde_json::from_str::<serde_json::Value>(&result).unwrap()
    };
    activate(queue, cx);
    let applied = run(cx);
    assert_eq!(
        applied,
        serde_json::json!(["applied", "applied", "applied", "Open the floodgate"])
    );
    view.update(cx, |v, cx| v.fail_demand("retired", cx));
    assert_eq!(
        run(cx),
        serde_json::json!([
            "unavailable",
            "unavailable",
            "applied",
            "Open the floodgate"
        ])
    );
    activate(rt.block_on(async { next.queue() }), cx);
    assert_eq!(run(cx), applied);
    assert_eq!(*high.inputs.lock().unwrap(), ["floodgate", "floodgate"]);
    for model in [first, next] {
        assert_eq!(*model.inputs.lock().unwrap(), ["floodgate"]);
    }
    // The desktop discovers the fixture's inventory at startup. No model
    // request should leave the application for any of the three runs.
    for path in ["/v1/chat/completions", "/v1/responses", "/v1/embeddings"] {
        assert_eq!(server.request_count(path), 0, "{path}");
    }
}
