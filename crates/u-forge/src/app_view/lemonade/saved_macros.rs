use super::*;
use gpui::TestAppContext;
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

#[gpui::test]
#[ignore = "run make pi-plugin first; uses the desktop's native Code Mode plugin"]
fn connected_macro_after_failed_inventory_uses_the_same_routes_as_search(cx: &mut TestAppContext) {
    use u_forge_core::{ChunkType, ObjectBuilder, ingest::embed_all_chunks};
    let Some(root) = isolated_profile() else {
        return;
    };
    cx.update(crate::UiTheme::init);
    let server = crate::startup_tests::FakeLemonade::configured();
    let config = root.join("u-forge.toml");
    std::fs::write(
        &config,
        "[chat]\nrerank = false\n[embedding.standard]\nllamacpp_device = 'cpu'\n",
    )
    .unwrap();
    let view = server.desktop_with_ownership(&config, LemonadeOwnership::Embedded, cx);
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
    let retired = Arc::new(common::Model::default());
    let queue = rt.block_on(async { retired.queue() });
    for target in [EmbeddingTarget::Standard, EmbeddingTarget::HighQuality] {
        rt.block_on(embed_all_chunks(&graph, &queue, target))
            .unwrap();
    }
    retired.inputs.lock().unwrap().clear();
    view.update(cx, |v, cx| {
        v.set_library_queues(Some(queue.clone()), Some(queue.clone()), cx);
        search.update(cx, |p, _| {
            p.managed_demand = true;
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
                source: source.clone(),
                pages_done: 1,
                pages_selected: 1,
                issues: vec![],
                passages: vec![Passage {
                    source: source.clone(),
                    item_ref: "#/texts/0".into(),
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
    rt.block_on(Retrieval::from(library).index(
        &source,
        &queue,
        &u_forge_core::queue::CancellationToken::new(),
    ))
    .unwrap();
    first.inputs.lock().unwrap().clear();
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
                    hq_queue: None,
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
                const r = await documents.semantic({
                    document_id: book.source.document_id, query: "floodgate"
                });
                return [r.outcomes.standard_semantic.status, r.outcomes.fts.status,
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
        serde_json::json!(["applied", "intentionally_skipped", "Open the floodgate"])
    );
    view.update(cx, |v, cx| v.fail_demand("retired", cx));
    assert_eq!(
        run(cx),
        serde_json::json!(["unavailable", "applied", "Open the floodgate"])
    );
    activate(rt.block_on(async { next.queue() }), cx);
    assert_eq!(run(cx), applied);
    for model in [first, next] {
        assert_eq!(*model.inputs.lock().unwrap(), ["floodgate"]);
    }
    // The desktop discovers the fixture's inventory at startup. No model
    // request should leave the application for any of the three runs.
    for path in ["/v1/chat/completions", "/v1/responses", "/v1/embeddings"] {
        assert_eq!(server.request_count(path), 0, "{path}");
    }
}
