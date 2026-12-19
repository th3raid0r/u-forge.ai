#[cfg(target_os = "linux")]
use std::time::Duration;
use std::{fs, path::Path};

use gpui::TestAppContext;
#[cfg(target_os = "linux")]
use gpui::{AppContext, Entity, Modifiers, VisualTestContext};
use u_forge_core::{
    AppConfig, KnowledgeGraph,
    lemonade::{LemonadeConnection, cpu_chat::MODEL},
};
#[cfg(target_os = "linux")]
use u_forge_core::{
    ChunkType, EmbeddingSpace, ObjectBuilder, routing_activation::RoutingMode,
    routing_policy::ManualRoutingPreference,
};

use super::*;
use crate::{UiTheme, startup::StartupTimeline, startup_tests::FakeLemonade};

fn request_standard(config: &AppConfig) -> AppConfig {
    let path = config.source_path.as_ref().unwrap();
    let text = fs::read_to_string(path).unwrap();
    fs::write(
        path,
        format!("{text}native_cpu_standard_model = 'ggml-org/embeddinggemma-300M-GGUF'\n[embedding.standard]\nllamacpp_device = 'cpu'\n"),
    )
    .unwrap();
    let mut requested = AppConfig::load(path).unwrap();
    requested.storage.db_path = config.storage.db_path.clone();
    requested
}

fn profile(root: &Path) -> AppConfig {
    let path = root.join("u-forge.toml");
    fs::write(
        &path,
        format!(
            r#"manual_routing_preference = "performance"
[chat]
preferred_device = "cpu"
alpha = 1.0
[chat.cpu]
model = "{MODEL}"
max_tokens = 24
[chat.gpu]
model = "Qwen4-35B-A3B-Gufo"
[embedding]
high_quality_embedding = true
gpu_weight = 123
"#
        ),
    )
    .unwrap();
    let mut config = AppConfig::load(&path).unwrap();
    config.storage.db_path = root.join("db");
    config
}

fn runtime() -> Arc<tokio::runtime::Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    )
}

#[tokio::test]
async fn quit_waiter_preserves_unconfirmed_startup_retirement() {
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let launch = CpuLaunch {
        cancellation,
        result: async move {
            token.cancelled().await;
            Err(CpuChatLaunchError::retirement_unconfirmed(anyhow::anyhow!(
                "fixture lost its router anchor"
            )))
        }
        .boxed()
        .shared(),
    };
    let error = launch.shutdown().await.unwrap_err();
    assert!(matches!(
        error.downcast::<CpuChatLaunchError>(),
        Ok(CpuChatLaunchError::RetirementUnconfirmed(source))
            if source.to_string() == "fixture lost its router anchor"
    ));

    let launch = CpuLaunch {
        cancellation: CancellationToken::new(),
        result: futures::future::ready(Err(CpuChatLaunchError::Unavailable(Arc::new(
            std::io::Error::other("no cached input"),
        ))))
        .boxed()
        .shared(),
    };
    launch.shutdown().await.unwrap();
}

fn app(
    config: AppConfig,
    graph: Arc<KnowledgeGraph>,
    rt: Arc<tokio::runtime::Runtime>,
    connection: Option<Arc<LemonadeConnection>>,
    cx: &mut Context<AppView>,
) -> AppView {
    AppView::new_profiled(
        u_forge_graph_view::build_snapshot(&graph).unwrap(),
        graph.clone(),
        graph.get_schema_manager(),
        config.data.import_file.clone(),
        config.data.schema_dir.clone(),
        Arc::new(config),
        rt,
        StartupTimeline::default(),
        connection,
        cx,
    )
}

// Keep an independent handle before the first frame. A rendering panic can
// leave the GPUI window unusable, so cleanup must not re-enter the view.
#[cfg(target_os = "linux")]
struct Retire<'a> {
    rt: &'a tokio::runtime::Runtime,
    launch: Option<CpuLaunch>,
}

#[cfg(target_os = "linux")]
impl Retire<'_> {
    fn serving(&self) -> Arc<CpuChat> {
        let launch = self.launch.as_ref().unwrap();
        self.rt.block_on(launch.result.clone()).unwrap()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Retire<'_> {
    fn drop(&mut self) {
        if let Some(launch) = self.launch.take()
            && let Err(error) = self.rt.block_on(launch.shutdown())
        {
            eprintln!("CPU fixture retirement unconfirmed: {error:#}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn fixture_awaits_launch_cancellation_on_unwind() {
    let (done, retired) = std::sync::mpsc::channel();
    let result = std::panic::catch_unwind(|| {
        let rt = runtime();
        let cancellation = CancellationToken::new();
        let token = cancellation.clone();
        let _retire = Retire {
            rt: &rt,
            launch: Some(CpuLaunch {
                cancellation,
                result: async move {
                    let _ = done.send(token.is_cancelled());
                    Err(CpuChatLaunchError::Unavailable(Arc::new(
                        std::io::Error::other("cancelled"),
                    )))
                }
                .boxed()
                .shared(),
            }),
        };
        panic!("fixture failed before the first frame");
    });
    assert!(result.is_err());
    assert!(retired.try_recv().unwrap());
}

#[cfg(target_os = "linux")]
fn cpu_window<'a, 'rt>(
    config: AppConfig,
    graph: &Arc<KnowledgeGraph>,
    rt: &'rt Arc<tokio::runtime::Runtime>,
    cx: &'a mut TestAppContext,
) -> (Entity<AppView>, &'a mut VisualTestContext, Retire<'rt>) {
    let mut retire = Retire { rt, launch: None };
    let view = cx.new(|cx| {
        let view = app(config, graph.clone(), rt.clone(), None, cx);
        let launch = view.cpu_launch.as_ref().unwrap();
        retire.launch = Some(CpuLaunch {
            cancellation: launch.cancellation.clone(),
            result: launch.result.clone(),
        });
        view
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    (view, cx, retire)
}

fn no_legacy(view: &AppView) {
    assert!(view.state.lemonade_connection.is_none());
    assert!(view.state.lemonade_catalog.is_none());
    assert!(view.state.embedded_lemonade.is_none());
    assert!(view.state.inference_queue.is_none());
    assert!(view.state.hq_queue.is_none());
}

#[gpui::test]
fn opted_profile_rejects_external_without_even_discovering_it(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let root = tempfile::tempdir().unwrap();
    let config = request_standard(&profile(root.path()));
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let id = u_forge_core::ObjectBuilder::location("Harbor".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(id, "Tidebeacon".into(), u_forge_core::ChunkType::UserNote)
        .unwrap();
    let external = FakeLemonade::configured();
    let view = cx.new(|cx| {
        app(
            config,
            graph,
            runtime(),
            Some(external.management_connection()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            no_legacy(view);
            assert!(view.cpu_launch.is_none());
            assert!(view.cpu_status.contains("external"));
            let rejected =
                view.start_staged_cpu_search("Find tidebeacon".into(), CancellationToken::new());
            assert!(matches!(rejected, Err(error) if error.to_string().contains("unsupported")));
            view.open_settings(window, cx);
            view.do_init_lemonade(cx);
            view.do_refresh_lemonade_setup(cx);
            view.do_init_lemonade(cx);
            no_legacy(view);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("backend-service").is_none());
    assert!(cx.debug_bounds("settings-inference-routing").is_none());
    let panel = view.read_with(cx, |view, _| view.search_panel.clone());
    panel.update(cx, |panel, cx| panel.submit_test_query("tidebeacon", cx));
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.has_test_result(id)));
    assert!(!external.saw_any_request());
}

#[cfg(target_os = "linux")]
#[gpui::test]
#[ignore = "run make test-desktop-cpu-chat with verified cached artifacts"]
fn desktop_native_cpu_chat_settings_and_search(cx: &mut TestAppContext) {
    // The real Tokio worker and file/socket I/O wake the GPUI test dispatcher.
    // Keep the normal deterministic restriction in all graph-only tests.
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let root = tempfile::tempdir().unwrap();
    let config = profile(root.path());
    let config_path = config.source_path.clone().unwrap();
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let id = ObjectBuilder::location("Harbor".into())
        .add_to_graph(&graph)
        .unwrap();
    let chunk = graph
        .add_text_chunk(id, "Secret tidebeacon".into(), ChunkType::UserNote)
        .unwrap()[0];
    let vector = vec![1.0; config.storage.embedding_dimensions];
    let space = EmbeddingSpace {
        model: "prior standard lane".into(),
        checkpoint_revision: "fixture:v1".into(),
        preprocessing: "literal:v1".into(),
        output_transform: "f32:v1".into(),
        implementation: "constant:v1".into(),
        dimensions: vector.len(),
    };
    graph
        .upsert_chunk_embedding(&space, chunk, &vector)
        .unwrap();
    let rt = runtime();
    let (view, cx, fixture) = cpu_window(config, &graph, &rt, cx);
    let serving = fixture.serving();
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            no_legacy(view);
            assert!(Arc::ptr_eq(&serving, view.cpu_chat.as_ref().unwrap()));
            view.open_settings(window, cx);
        })
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("settings-routing-saver")
        .expect("live Settings routing button");
    cx.simulate_click(bounds.center(), Modifiers::none());
    let mut changes = serving.changes().unwrap();
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(10),
            changes.wait_for(|status| {
                status
                    .effective()
                    .is_some_and(|active| active.mode == RoutingMode::PowerSaver)
            }),
        )
        .await
        .unwrap()
        .unwrap();
    });
    let saved = AppConfig::load(&config_path).unwrap();
    assert_eq!(
        saved.manual_routing_preference,
        Some(ManualRoutingPreference::PowerSaver)
    );
    assert_eq!(saved.chat.gpu.model.as_deref(), Some("Qwen4-35B-A3B-Gufo"));
    assert_eq!(saved.chat.alpha, 1.0);
    assert_eq!(saved.embedding.gpu_weight, 123);

    let completion = view.update(cx, |view, cx| {
        view.close_settings_now(cx);
        view.chat_panel
            .update(cx, |chat, cx| chat.send_cpu_test_message("Say hello.", cx))
    });
    let result = rt.block_on(completion);
    assert!(
        matches!(result, Ok(None)),
        "production send did not complete: {result:?}"
    );
    let panel = view.read_with(cx, |view, _| view.search_panel.clone());
    panel.update(cx, |panel, cx| panel.submit_test_query("tidebeacon", cx));
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.has_test_result(id)));
    assert!(
        graph
            .search_chunks_semantic(&space, &vector, 5)
            .unwrap()
            .iter()
            .any(|hit| hit.0 == chunk)
    );
    view.update(cx, |view, cx| {
        view.join_chat_for_exit(cx);
        view.shutdown_for_exit();
        no_legacy(view);
    });
    assert!(
        serving
            .start_run(
                u_forge_core::lemonade::ChatRequest::new(vec![]),
                CancellationToken::new()
            )
            .is_err()
    );
    assert!(serving.changes().is_none());
}

#[cfg(target_os = "linux")]
#[gpui::test]
#[ignore = "run make test-desktop-cpu-search with verified cached inputs"]
fn desktop_staged_cpu_search_reuses_owner_and_retires_exactly(cx: &mut TestAppContext) {
    use u_forge_core::lemonade::ChatEvent;

    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let root = tempfile::tempdir().unwrap();
    let config = profile(root.path());
    let config_path = config.source_path.clone().unwrap();
    let original_toml = fs::read(&config_path).unwrap();
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    const LOCATION: &str = "Quartz Petrel Observatory";
    let node = ObjectBuilder::location(LOCATION.into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(node, "Coral reef".into(), ChunkType::UserNote)
        .unwrap();
    let before = graph.search_chunks_fts("coral", 5).unwrap();
    let mut changes = graph.subscribe_changes();

    let rt = runtime();
    let (view, cx, fixture) = cpu_window(config, &graph, &rt, cx);
    let serving = fixture.serving();
    cx.run_until_parked();
    let cache = Path::new(&std::env::var_os("XDG_CACHE_HOME").unwrap()).join("u-forge");
    let snapshots = || {
        fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("u-forge-cpu-chat-")
            })
            .collect::<Vec<_>>()
    };
    let active_snapshot = snapshots();
    assert_eq!(active_snapshot.len(), 1);

    let mut run = view.read_with(cx, |view, _| {
        no_legacy(view);
        assert!(Arc::ptr_eq(&serving, view.cpu_chat.as_ref().unwrap()));
        view.start_staged_cpu_search(
            "Use search_hybrid with the query coral. Then answer only with the location name you found.".into(),
            CancellationToken::new(),
        ).unwrap()
    });
    let result = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(90), async {
            let mut tools = Vec::new();
            let mut text = String::new();
            while let Some(event) = run.events.recv().await {
                match event {
                    ChatEvent::ToolResult { content, .. } => tools.push(content),
                    ChatEvent::TextDelta(delta) => text.push_str(&delta),
                    _ => (),
                }
            }
            (run.completion.clone().await, tools, text)
        })
        .await
    });
    let (outcome, tools, text) = result.expect("private desktop search deadline");
    assert!(
        matches!(outcome, Ok(Some(answer)) if answer.contains(LOCATION)),
        "{text:?}"
    );
    assert!(text.contains(LOCATION));
    let [tool] = tools.as_slice() else {
        panic!("exactly one search result expected")
    };
    assert!(
        tool.contains(LOCATION) && tool.contains("[FTS]") && tool.contains("standard semantic:")
    );
    assert_eq!(snapshots(), active_snapshot);
    assert!(
        changes.try_recv().is_err(),
        "a staged search emitted a graph change"
    );
    assert_eq!(graph.search_chunks_fts("coral", 5).unwrap(), before);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    assert_eq!(fs::read(&config_path).unwrap(), original_toml);

    // The ordinary Send still does direct chat; retaining the staged
    // completion/receiver does not keep the routing slot or child alive.
    let direct = view.update(cx, |view, cx| {
        view.chat_panel
            .update(cx, |chat, cx| chat.send_cpu_test_message("Say hello.", cx))
    });
    assert!(matches!(rt.block_on(direct), Ok(None)));
    view.update(cx, |view, cx| {
        view.join_chat_for_exit(cx);
        view.shutdown_for_exit();
        no_legacy(view);
        assert!(
            view.start_staged_cpu_search("Find coral".into(), CancellationToken::new())
                .is_err()
        );
    });
    assert!(serving.prepare_native_search().is_err());
    assert!(snapshots().is_empty());
    assert_eq!(fs::read(&config_path).unwrap(), original_toml);
}

#[cfg(target_os = "linux")]
#[gpui::test]
#[ignore = "run make test-desktop-cpu-embedding with verified cached inputs"]
fn desktop_native_cpu_embedding_index_and_search(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let root = tempfile::tempdir().unwrap();
    let config = request_standard(&profile(root.path()));
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let node = ObjectBuilder::location("Private harbor".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(node, "Secret tidebeacon".into(), ChunkType::UserNote)
        .unwrap();
    let before = graph.search_chunks_fts("tidebeacon", 5).unwrap();
    let rt = runtime();
    let (view, cx, fixture) = cpu_window(config, &graph, &rt, cx);
    let serving = fixture.serving();
    assert!(serving.standard_embeddings().unwrap().is_some());
    cx.run_until_parked();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while graph.get_stats().unwrap().embedded_count == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "startup did not index the graph"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    view.read_with(cx, |view, _| {
        assert!(view.state.lemonade_connection.is_none());
        assert!(view.state.embedded_lemonade.is_none());
        assert!(view.state.lemonade_catalog.is_none());
        assert!(view.state.hq_queue.is_none());
        assert!(view.state.inference_queue.as_ref().unwrap().has_embedding());
        assert!(Arc::ptr_eq(&serving, view.cpu_chat.as_ref().unwrap()));
    });
    let panel = view.read_with(cx, |view, _| view.search_panel.clone());
    panel.update(cx, |panel, cx| panel.submit_test_query("tidebeacon", cx));
    cx.run_until_parked();
    assert!(
        panel.read_with(cx, |panel, _| panel.test_standard_semantics_applied()
            && panel.has_test_result(node))
    );

    // Reuse the verified, resident route with an unbound graph as after an
    // aborted first sweep. The panel alone cannot populate that graph.
    let empty_graph = Arc::new(KnowledgeGraph::new(root.path().join("empty-index")).unwrap());
    let unindexed = ObjectBuilder::location("Unindexed harbor".into())
        .add_to_graph(&empty_graph)
        .unwrap();
    empty_graph
        .add_text_chunk(unindexed, "Old watchtower".into(), ChunkType::UserNote)
        .unwrap();
    let empty_panel = view.update(cx, |view, cx| {
        let selection = view.selection.clone();
        let config = view.state.app_config.clone();
        let queue = view.state.inference_queue.clone().unwrap();
        cx.new(|cx| {
            let mut panel = crate::search_panel::SearchPanel::new(
                selection,
                empty_graph.clone(),
                config,
                rt.clone(),
                cx,
            );
            panel.use_cpu_standard_queue(queue);
            panel
        })
    });
    empty_panel.update(cx, |panel, cx| panel.submit_test_query("watchtower", cx));
    cx.run_until_parked();
    assert!(empty_panel.read_with(cx, |panel, _| {
        panel.test_used_words_without_standard_semantics() && panel.has_test_result(unindexed)
    }));
    assert_eq!(empty_graph.get_stats().unwrap().embedded_count, 0);

    // A retired lane still referenced by a panel must degrade to FTS, even
    // when Best Match has a saved pure-semantic weight. Never attach legacy.
    rt.block_on(serving.shutdown()).unwrap();
    panel.update(cx, |panel, cx| panel.submit_test_query("tidebeacon", cx));
    cx.run_until_parked();
    assert!(
        panel.read_with(cx, |panel, _| !panel.test_standard_semantics_applied()
            && panel.has_test_result(node))
    );
    assert_eq!(graph.search_chunks_fts("tidebeacon", 5).unwrap(), before);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
    view.update(cx, |view, _| view.shutdown_for_exit());
}
