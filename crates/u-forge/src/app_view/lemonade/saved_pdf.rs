use super::*;
use gpui::TestAppContext;
use u_forge_documents::{CancelToken, Import, Library, Passage, Retrieval};

#[path = "../../../../u-forge-documents/tests/common/mod.rs"]
mod common;

#[gpui::test]
#[ignore = "run make pi-plugin first; uses the desktop's native Code Mode plugin"]
fn saved_pdf_standard_without_chat(cx: &mut TestAppContext) {
    // Run with a private global library and the production beside-executable plugin lookup.
    let exe = std::env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    if exe.file_name().unwrap() != "pdf-fixture" {
        let dir = tempfile::tempdir_in(root).unwrap();
        let child = dir.path().join("pdf-fixture");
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
        return;
    }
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
        let result = ChatPanel::run_pdf_fixture(&panel, cx);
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
