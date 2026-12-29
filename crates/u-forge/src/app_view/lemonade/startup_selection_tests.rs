use super::{LemonadeChatActivation, activate_lemonade_capabilities, prepare_lemonade_chat};
use crate::{chat_panel::AvailableModel, startup::StartupTimeline};
use std::sync::Arc;
use u_forge_core::{
    AppConfig, ChatDevice, ModelLoadOptions,
    config::ModelLoadParams,
    lemonade::{
        CatalogModel, InstalledBackend, LemonadeConnection, LemonadeServerCatalog,
        system_info::AmdDevices,
    },
};

const GGUF: &str = "Pinned-GGUF";
const LOOM: &str = "gemma-4-E4B-it-Loom";
const GUFO: &str = "Qwen4-35B-A3B-Gufo";

fn catalog(xdna: bool) -> LemonadeServerCatalog {
    let mut devices = serde_json::json!({"amd_gpu": [{"available": true, "family": "gfx1151"}]});
    if xdna {
        devices["amd_npu"] = serde_json::json!({"available": true, "family": "XDNA2"});
    }
    devices["cpu"] = serde_json::json!({"available":true});
    let mut catalog = LemonadeServerCatalog {
        models: [(GGUF, "llamacpp"), (LOOM, "loom"), (GUFO, "gufo")]
            .into_iter()
            .map(|(id, recipe)| CatalogModel {
                id: id.into(),
                recipe: recipe.into(),
                downloaded: true,
                labels: ["chat".into()].into(),
                ..Default::default()
            })
            .collect(),
        backends: [("llamacpp", "cpu"), ("loom", "hrx"), ("gufo", "rocm")]
            .into_iter()
            .map(|(recipe, backend)| InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                state: "installed".into(),
                devices: vec![if backend == "cpu" { "cpu" } else { "amd_gpu" }.into()],
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    catalog.set_devices_for_test(devices);
    catalog
}

async fn startup_pickers(
    catalog: LemonadeServerCatalog,
    config: &AppConfig,
) -> [LemonadeChatActivation; 2] {
    // With no retrieval models, even a failed load attempt would be a regression.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let connection = Arc::new(LemonadeConnection::external(&url).unwrap());
    let early = prepare_lemonade_chat(connection.clone(), &catalog, config);
    let tmp = tempfile::tempdir().unwrap();
    let graph = u_forge_core::KnowledgeGraph::new(tmp.path()).unwrap();
    let activation = activate_lemonade_capabilities(
        early.clone(),
        catalog,
        Arc::new(config.clone()),
        &graph,
        StartupTimeline::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!activation.queue.has_embedding());
    assert!(activation.hq_queue.is_none());
    let pickers = [early, activation.chat];
    for chat in &pickers {
        assert!(Arc::ptr_eq(chat.runtime.connection(), &connection));
        assert_eq!(
            chat.provider.as_ref().map(|p| &p.model),
            chat.models.get(chat.preferred_idx).map(|m| &m.model_id)
        );
    }
    pickers
}

async fn startup_profiles(
    catalog: LemonadeServerCatalog,
    config: &AppConfig,
) -> [AvailableModel; 2] {
    startup_pickers(catalog, config)
        .await
        .map(|chat| chat.models[chat.preferred_idx].clone())
}

pub(super) fn embedding_probe(server: &crate::startup_tests::FakeLemonade, model: &str) {
    server.respond(
        "/v1/embeddings",
        Some(serde_json::json!({
            "object":"list", "data":[{"object":"embedding","embedding":vec![0.5;768],"index":0}],
            "model":model, "usage":{"prompt_tokens":1,"total_tokens":1},
        })),
    );
}

#[gpui::test]
fn incomplete_discovery_respects_reopened_assistant_zoom(cx: &mut gpui::TestAppContext) {
    use crate::app_view::{AppView, DockState, Launch, PanelId};
    use gpui::AppContext;

    cx.update(|cx| {
        crate::UiTheme::init(cx);
        // Disable background I/O; drive the production completion handler below.
        cx.set_global(crate::GraphOnlyDriver);
    });
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let config = Arc::new(AppConfig::load(&path.join("config.toml")).unwrap());
    let graph = u_forge_core::KnowledgeGraph::new(path).unwrap();
    u_forge_core::ObjectBuilder::location("Stormwatch Beacon".into())
        .add_to_graph(&graph)
        .unwrap();
    drop(graph);
    let mut dock = DockState::default();
    dock.toggle_zoom(PanelId::Assistant);
    for (launch, reopened) in [(Launch::Automatic, false), (Launch::Open, true)] {
        dock.save(&DockState::state_path(path)).unwrap();
        let startup = StartupTimeline::default();
        let world = crate::startup::reopen_world(path, &startup).unwrap();
        let view = cx.new(|cx| {
            AppView::workspace(
                world.snapshot,
                world.graph,
                Default::default(),
                Default::default(),
                config.clone(),
                Arc::new(tokio::runtime::Runtime::new().unwrap()),
                startup,
                None,
                path.to_owned(),
                launch,
                cx,
            )
        });
        let (_, window) =
            cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
        window.update(|window, cx| {
            view.update(cx, |app, cx| {
                assert_eq!(app.dock_state.zoomed_panel(), Some(PanelId::Assistant));
                let metadata = super::LemonadeMetadata {
                    connection: Arc::new(
                        LemonadeConnection::external("http://localhost:13305/v1").unwrap(),
                    ),
                    embedded: None,
                    catalog: LemonadeServerCatalog::default(),
                    downloads: Ok(serde_json::json!([])),
                };
                app.apply_lemonade_metadata(metadata, cx);
                assert!(!app.setup_panel.read(cx).is_complete());
                if reopened {
                    assert_eq!(app.dock_state.zoomed_panel(), Some(PanelId::Assistant));
                    assert!(!app.backend_tab);
                    app.open_backend_settings(window, cx);
                }
                assert!(app.backend_tab);
                assert_eq!(app.dock_state.zoomed_panel(), None);
            });
            window.remove_window();
        });
    }
}

#[gpui::test]
fn retrieval_delay_keeps_queued_chat_unless_newer_discovery_revokes_it(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;

    enum Refresh {
        Fresh,
        None,
        Unchanged,
        Replaced,
        ReplacedAndAged,
    }
    cx.update(crate::UiTheme::init);
    let server = crate::startup_tests::FakeLemonade::configured();
    // Portable Gemma requires a reply correlated with the loaded registration.
    embedding_probe(&server, "ggml-org/embeddinggemma-300M-GGUF");
    for (mode, refresh) in [
        ("performance", Refresh::Fresh),
        ("power_saver", Refresh::Fresh),
        ("performance", Refresh::None),
        ("power_saver", Refresh::None),
        ("performance", Refresh::Unchanged),
        ("power_saver", Refresh::Unchanged),
        ("performance", Refresh::Replaced),
        ("power_saver", Refresh::ReplacedAndAged),
    ] {
        let replaced = matches!(refresh, Refresh::Replaced | Refresh::ReplacedAndAged);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u-forge.toml");
        std::fs::write(&path, format!("[chat]\nrouting_preference = '{mode}'\n[embedding.standard]\nllamacpp_device = 'cpu'\n")).unwrap();
        let view = server.desktop(&path, cx);
        let (rt, connection, config) = view.update(cx, |view, _| {
            (
                view.state.tokio_rt.clone(),
                view.state.lemonade_connection.clone().unwrap(),
                view.state.app_config.clone(),
            )
        });
        let metadata = rt
            .block_on(super::discover_lemonade_metadata(
                Some(connection.clone()),
                None,
                1,
                StartupTimeline::default(),
            ))
            .unwrap();
        let mut catalog = metadata.catalog.clone();
        let mut early = view.update(cx, |view, cx| {
            view.publish_catalog(catalog.clone(), cx);
            view.chat_panel
                .update(cx, |panel, _| panel.begin_rediscovery());
            view.apply_lemonade_metadata(metadata, cx)
        });
        let provider = early.provider.as_ref().unwrap();
        let initial_model = provider.model.clone();
        if replaced {
            let mut newer = rt
                .block_on(LemonadeServerCatalog::discover_with_connection(
                    connection.clone(),
                ))
                .unwrap();
            newer
                .models
                .iter_mut()
                .find(|m| m.id == provider.model)
                .unwrap()
                .checkpoint = "replacement".into();
            view.update(cx, |view, cx| view.publish_catalog(newer, cx));
        } else if matches!(refresh, Refresh::Unchanged) {
            view.update(cx, |view, cx| {
                let settings = cx.new(|cx| super::SettingsView::new((*config).clone(), None, cx));
                view.settings_view = Some(settings.clone());
                view.refresh_chat_profiles(settings, cx);
            });
            cx.run_until_parked();
            view.update(cx, |view, cx| view.close_settings_now(cx));
        }
        view.update(cx, |view, cx| {
            let latest = view.state.lemonade_catalog.as_ref().unwrap();
            assert_eq!(
                latest.topology().snapshot_started_at() > early.observed_at,
                !matches!(refresh, Refresh::Fresh | Refresh::None)
            );
            view.chat_panel
                .update(cx, |panel, cx| panel.queue_startup_turn(cx));
        });

        // The ordinary policy can only probe fresh inventory. Unlike the old
        // legacy selector, a correlated reply cannot rescue stale evidence.
        let fresh = matches!(refresh, Refresh::Fresh);
        if !fresh {
            // Backdate both observations without sleeping, preserving their order.
            // Aging just the refresh would make it older than the launch.
            catalog.topology_observation.expire_for_test();
            early.observed_at = catalog.topology().snapshot_started_at();
            view.update(cx, |view, _| {
                let latest = view.state.lemonade_catalog.as_mut().unwrap();
                if matches!(refresh, Refresh::None) {
                    *latest = catalog.clone();
                } else {
                    if !matches!(refresh, Refresh::Replaced) {
                        latest.topology_observation.expire_for_test();
                    }
                    assert!(latest.topology().snapshot_started_at() > early.observed_at);
                }
            });
            assert!(
                prepare_lemonade_chat(connection.clone(), &catalog, &config)
                    .provider
                    .is_none()
            );
        }
        let before = server.request_count("/v1/embeddings");
        let activation = rt
            .block_on(activate_lemonade_capabilities(
                early,
                catalog,
                config,
                &view.read_with(cx, |view, _| view.state.graph.clone()),
                StartupTimeline::default(),
            ))
            .unwrap();
        assert_eq!(activation.queue.has_embedding(), fresh);
        assert_eq!(
            server.request_count("/v1/embeddings"),
            before + usize::from(fresh)
        );
        assert_eq!(
            activation
                .retrieval_status
                .as_ref()
                .unwrap()
                .contains("Keyword search"),
            !fresh
        );
        let provider = activation
            .chat
            .provider
            .as_ref()
            .expect("lost the metadata-ready picker");
        assert_eq!(provider.model, initial_model);
        view.update(cx, |view, cx| {
            view.apply_lemonade_activation(activation, cx);
            view.chat_panel.update(cx, |panel, cx| {
                assert_eq!(panel.selected_chat_route().is_some(), !replaced);
                panel.assert_startup_dispatch(!replaced, cx);
            });
        });
        cx.run_until_parked();
    }
}

#[gpui::test]
fn deferred_retrieval_does_not_gate_world_import_or_start_a_gpu_load(
    cx: &mut gpui::TestAppContext,
) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    std::fs::write(
        &path,
        r#"
[chat]
routing_preference = "power_saver"
route_retrieval = true
[embedding]
high_quality_embedding = true
[embedding.standard]
llamacpp_device = "gpu"
[embedding.high_quality]
llamacpp_device = "gpu"
[reranking]
llamacpp_device = "gpu"
"#,
    )
    .unwrap();
    cx.update(crate::UiTheme::init);
    let server = crate::startup_tests::FakeLemonade::configured();
    server.respond(
        "/v1/system-info",
        Some(serde_json::json!({
            "devices": {"cpu": {"available": true}, "nvidia_gpu": [{"available": true}]},
            "recipes": {"llamacpp": {"backends": {
                "cpu": {"state": "installed", "devices": ["cpu"]},
                "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
            }}}
        })),
    );
    let view = server.desktop(&path, cx);
    let data = tmp.path().join("initial.jsonl");
    std::fs::write(&data, "{}\n").unwrap();
    crate::world_setup::WorldSetupModal::request_initial_import(&data, cx);
    view.read_with(cx, |view, _| {
        let queue = view.state.inference_queue.as_ref().unwrap();
        assert!(!queue.has_embedding() && !queue.has_reranking());
        assert!(view.state.hq_queue.is_none());
        let status = view.state.retrieval_status.as_deref().unwrap();
        assert!(status.contains("Standard: GPU deferred"));
        assert!(status.contains("HQ indexing and search: GPU deferred"));
        assert!(status.contains("Reranking: GPU deferred"));
    });
    for path in ["/v1/load", "/v1/embeddings", "/v1/rerank", "/v1/pull"] {
        assert_eq!(server.request_count(path), 0, "{path}");
    }

    // Performance can register the GPU reranker, but the fixture's default
    // probe names a different model and cannot establish the Gemma space.
    let restart = tmp.path().join("performance.toml");
    let profile = std::fs::read_to_string(&path)
        .unwrap()
        .replace("power_saver", "performance");
    std::fs::write(&restart, profile).unwrap();
    let performance = server.desktop(&restart, cx);
    performance.read_with(cx, |view, _| {
        let queue = view.state.inference_queue.as_ref().unwrap();
        assert!(!queue.has_embedding() && queue.has_reranking());
        let status = view.state.retrieval_status.as_deref().unwrap();
        assert!(status.contains("Reranking: bge-reranker-v2-m3-GGUF on cuda"));
        assert!(!status.contains("deferred"));
    });
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn retrieval_probes_only_the_attestable_standard_and_rejects_missing_live_proof() {
    use u_forge_core::{
        KnowledgeGraph, LlamaCppDevice,
        lemonade::LemonadeOwnership,
        routing_policy::ManualRoutingPreference::{Performance, PowerSaver},
    };
    const MODEL: &str = "generic-embedding-GGUF";
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let server = crate::startup_tests::FakeLemonade::configured();
    // Unlike portable Gemma, a generic owned CPU registration still needs
    // live attestation even after a matching load and 768-wide probe.
    server.respond(
        "/v1/models",
        Some(serde_json::json!({"data": [{
            "id": MODEL, "recipe": "llamacpp", "checkpoint": "generic/embedding:Q8_0",
            "downloaded": true, "labels": ["embeddings"]
        }]})),
    );
    embedding_probe(&server, MODEL);
    let connection = Arc::new(
        LemonadeConnection::with_credentials(
            server.connection().api_base(),
            LemonadeOwnership::Embedded,
            None,
            None,
            Default::default(),
        )
        .unwrap(),
    );
    let mut catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
        .await
        .unwrap();
    catalog.models.insert(
        0,
        CatalogModel {
            id: "unverified".into(),
            recipe: "flm".into(),
            downloaded: true,
            labels: ["embeddings".into()].into(),
            ..Default::default()
        },
    );
    let mut config = AppConfig::default();
    config.embedding.standard.npu_enabled = true;
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    config.reranking.llamacpp_device = LlamaCppDevice::Disabled;
    config.models.embedding_model_preferences = vec!["unverified".into(), MODEL.into()];

    for mode in [Performance, PowerSaver] {
        config.chat.routing_preference = Some(mode);
        let startup = StartupTimeline::default();
        let chat = prepare_lemonade_chat(connection.clone(), &catalog, &config);
        let before = server.request_count("/v1/embeddings");
        let activation = activate_lemonade_capabilities(
            chat,
            catalog.clone(),
            Arc::new(config.clone()),
            &graph,
            startup.clone(),
        )
        .await
        .unwrap();
        assert_eq!(server.request_count("/v1/embeddings") - before, 1);
        let attempts: Vec<_> = startup
            .events()
            .into_iter()
            .filter(|e| e.phase.starts_with("provider_build."))
            .map(|e| e.phase)
            .collect();
        assert_eq!(attempts, [format!("provider_build.Embedding.{MODEL}")]);
        assert!(!activation.queue.has_embedding());
        assert!(!activation.queue.has_reranking());
        assert!(activation.hq_queue.is_none());
        let status = activation.retrieval_status.unwrap();
        assert!(
            status.contains("Standard: requires a verified embedding profile"),
            "{status}"
        );
        assert_eq!(status.contains("GPU deferred"), mode == PowerSaver);
        assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    }
}

#[tokio::test]
async fn ordinary_policy_selects_one_actual_backend_in_both_pickers() {
    use u_forge_core::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
    let server = crate::startup_tests::FakeLemonade::configured();
    server.respond(
        "/v1/models",
        Some(serde_json::json!({"data": [{
            "id": GGUF, "recipe": "llamacpp", "labels": ["chat","tool-calling"],
            "downloaded": true, "checkpoint": "same-gguf",
        }]})),
    );
    server.respond(
        "/v1/system-info",
        Some(serde_json::json!({
            "devices": {"cpu": {"available": true}, "nvidia_gpu": [{"available": true}]},
            "recipes": {"llamacpp": {"backends": {
                "cpu": {"state": "installed", "devices": ["cpu"]},
                "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
            }}}
        })),
    );
    let catalog = LemonadeServerCatalog::discover_with_connection(server.connection())
        .await
        .unwrap();
    let mut config = AppConfig::default();
    config.initialize_hardware_profile(&catalog);
    for (mode, backend) in [(Performance, "cuda"), (PowerSaver, "cpu")] {
        config.chat.routing_preference = Some(mode);
        for chat in startup_pickers(catalog.clone(), &config).await {
            assert_eq!(chat.models.len(), 1);
            let model = &chat.models[0];
            assert_eq!(model.model_id, GGUF);
            assert_eq!(model.backend.as_deref(), Some(backend));
            assert_eq!(
                model.load_options.llamacpp_backend.as_deref(),
                Some(backend)
            );
            assert_eq!(
                model.logical,
                chat.profile.as_ref().map(|p| p.logical.clone())
            );
            assert!(model.tool_capable);
        }
    }
    config.chat.preferred_device = ChatDevice::Gpu;
    config.chat.gpu.model = Some(GGUF.into());
    for chat in startup_pickers(catalog.clone(), &config).await {
        assert_eq!(chat.models[0].backend.as_deref(), Some("cuda"));
        assert_eq!(
            chat.models[0].load_options.llamacpp_backend.as_deref(),
            Some("cuda")
        );
        assert!(chat.models[0].logical.is_some());
    }
    config.chat.gpu.model = None;
    for chat in startup_pickers(catalog, &config).await {
        assert!(chat.provider.is_none() && chat.models.is_empty());
        assert!(chat.unavailable.contains("Power saver"));
    }
}

#[tokio::test]
async fn packaged_and_saved_generation_ceilings_reach_rig_on_gpu_and_npu() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(
        &path,
        include_str!("../../../../../defaults/config/u-forge.toml"),
    )
    .unwrap();
    let packaged = AppConfig::load(&path).unwrap();
    packaged.persist_settings(&packaged).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    let mut inventory = catalog(true);
    inventory.backends.push(InstalledBackend {
        recipe: "flm".into(),
        backend: "npu".into(),
        state: "installed".into(),
        devices: vec!["amd_npu".into()],
        ..Default::default()
    });
    inventory.models.push(CatalogModel {
        id: "gemma4-it-e4b-FLM".into(),
        recipe: "flm".into(),
        downloaded: true,
        ..Default::default()
    });
    for model in &mut inventory.models {
        model.labels = ["chat".into(), "tool-calling".into()].into();
        model.max_context_window = Some(32_768);
    }
    for mut config in [packaged, saved] {
        for (device, recipe) in [(ChatDevice::Gpu, "gufo"), (ChatDevice::Npu, "flm")] {
            config.chat.preferred_device = device;
            let [model, _] = startup_profiles(inventory.clone(), &config).await;
            assert_eq!(model.recipe, recipe);
            assert!(model.tool_capable);
            assert_eq!(model.generation.max_tokens, Some(262_144));
            assert_eq!(model.agent_budget.context_tokens, 32_768);
            tokio::time::timeout(std::time::Duration::from_secs(10), assert_agent_wire(model))
                .await
                .unwrap();
        }
    }
}

async fn assert_agent_wire(model: AvailableModel) {
    use serde_json::json;
    use tokio::io::AsyncWriteExt;
    use u_forge_agent::{AgentRunRequest, GraphAgent};
    use u_forge_core::{
        KnowledgeGraph, ReasoningPolicy,
        lemonade::{ChatRunContext, model_fixture},
        queue::InferenceQueueBuilder,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let agent = GraphAgent::new(&url, graph, queue, None, "system").unwrap();
    let mut run = Arc::new(agent).start_run(AgentRunRequest {
        model_id: model.model_id.clone(),
        prompt: "Find lore".into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params: model.agent_params(u_forge_core::AssistantMode::Hybrid, Default::default()),
        context: ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
    });
    let server = async {
        let mut limits = Vec::new();
        for (delta, finish) in [
            (
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"s","type":"function","function":{"name":"search_fts","arguments":"{\"query\":\"lore\"}"}}]}),
                "tool_calls",
            ),
            (json!({"role":"assistant","content":"done"}), "stop"),
        ] {
            let socket = model_fixture::accept(&listener, |path| {
                model_fixture::direct(path, &model.recipe, "chat")
            })
            .await;
            let (mut io, request) =
                model_fixture::read_request(socket, "/v1/chat/completions").await;
            limits.push(request["max_tokens"].as_u64().unwrap());
            if finish == "stop" {
                assert_eq!(
                    request["messages"].as_array().unwrap().last().unwrap()["tool_call_id"],
                    "s"
                );
            }
            let chunk = |delta, reason| {
                format!(
                    "data: {}\n\n",
                    json!({
                        "id":"chat","object":"chat.completion.chunk","created":0,"model":model.model_id,
                        "choices":[{"index":0,"delta":delta,"finish_reason":reason}]
                    })
                )
            };
            let body =
                chunk(delta, json!(null)) + &chunk(json!({}), json!(finish)) + "data: [DONE]\n\n";
            io.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
        assert!((1..32_768).contains(&limits[0]));
        assert!((1..limits[0]).contains(&limits[1]));
    };
    tokio::select! {
        biased;
        () = server => {}
        outcome = &mut run.completion => panic!("stopped before continuation: {outcome:?}"),
    }
    assert_eq!(run.completion.await.unwrap().as_deref(), Some("done"));
}

#[tokio::test]
async fn missing_pin_preserves_generation_limits_and_model_identity_in_both_pickers() {
    let mut catalog = catalog(true);
    catalog.backends.push(InstalledBackend {
        recipe: "flm".into(),
        backend: "npu".into(),
        state: "installed".into(),
        devices: vec!["amd_npu".into()],
        ..Default::default()
    });
    catalog.models.push(CatalogModel {
        id: "NPU".into(),
        recipe: "flm".into(),
        downloaded: true,
        labels: ["chat".into()].into(),
        max_context_window: Some(512),
        ..Default::default()
    });
    let mut config = AppConfig::default();
    config.models.load_params.clear();
    config.models.llm_model_preferences = vec![GGUF.into(), LOOM.into(), "NPU".into()];
    config.chat.preferred_device = ChatDevice::Npu;
    config.chat.npu.model = Some("missing".into());
    config.chat.npu.max_tokens = Some(1024);
    config.chat.gpu.max_tokens = Some(256);
    config.chat.cpu.max_tokens = None;
    config.chat.response_reserve = 128;
    config.chat.agent.repeated_call_limit = 3;
    config.chat.max_tool_turns = 7;

    for chat in startup_pickers(catalog.clone(), &config).await {
        assert!(chat.provider.is_none() && chat.models.is_empty());
        assert!(chat.unavailable.contains("Pinned model unavailable"));
    }
    config.chat.npu.model = Some("NPU".into());
    for (device, id, generation, context) in [
        (ChatDevice::Cpu, GGUF, 128, usize::MAX),
        (ChatDevice::Gpu, GUFO, 256, usize::MAX),
        (ChatDevice::Npu, "NPU", 512, 512),
    ] {
        config.chat.preferred_device = device;
        for chat in startup_pickers(catalog.clone(), &config).await {
            assert_eq!(chat.preferred_idx, 0);
            assert!(chat.provider.is_some());
            assert_eq!(chat.models.len(), 1);
            let model = &chat.models[0];
            assert_eq!(model.model_id, id);
            assert_eq!(
                model.logical,
                catalog.logical_id_for(u_forge_core::lemonade::Capability::TextGeneration, id)
            );
            let limits = model.effective_limits.as_ref().unwrap();
            assert_eq!(limits.context, context);
            assert_eq!(limits.direct_generation, generation);
            assert_eq!(limits.agent_generation, generation);
            assert_eq!(model.agent_budget.context_tokens, context);
            assert_eq!(model.agent_budget.repeated_call_limit, 3);
            assert_eq!(model.max_tool_turns, 7);
            assert_eq!(
                limits
                    .diagnostics
                    .iter()
                    .any(|d| d.contains("Pinned model.")),
                id == "NPU"
            );
        }
    }
}

#[tokio::test]
async fn degraded_discovery_keeps_downloaded_chat_or_leaves_graph_only_startup() {
    let mut catalog = catalog(true);
    catalog.diagnostics.health = Some("offline".into());
    catalog.diagnostics.system_info = Some("offline".into());
    catalog.amd_devices = AmdDevices::default();
    catalog.backends.clear();
    let config = AppConfig::default();
    for chat in startup_pickers(catalog.clone(), &config).await {
        assert!(chat.models.is_empty() && chat.provider.is_none());
        assert!(
            chat.unavailable
                .contains("system-info failed. Reconnect to refresh inventory.")
        );
    }
    catalog.models[0].downloaded = false;
    for chat in startup_pickers(catalog, &config).await {
        assert!(chat.models.is_empty());
        assert!(chat.provider.is_none());
    }
}

#[tokio::test]
async fn auto_startup_uses_loom_on_gpu_only_and_gufo_with_xdna_without_flm() {
    let mut config = AppConfig::default();
    config.lemonade.hardware_profile_initialized = false;
    config.models.llm_model_preferences = vec![GGUF.into()];
    for (id, ctx_size) in [(LOOM, 4096), (GUFO, 8192)] {
        config.models.load_params.insert(
            id.into(),
            ModelLoadParams {
                ctx_size: Some(ctx_size),
                ..Default::default()
            },
        );
    }
    // Both engines and weights are present; only the XDNA inventory changes.
    for (xdna, id, recipe, ctx_size) in [(false, LOOM, "loom", 4096), (true, GUFO, "gufo", 8192)] {
        let catalog = catalog(xdna);
        let mut config = config.clone();
        assert!(config.initialize_hardware_profile(&catalog));
        assert_eq!(config.chat.preferred_device, ChatDevice::Auto);
        assert!(config.chat.gpu.model.is_none());
        for profile in startup_profiles(catalog, &config).await {
            assert_eq!(
                (
                    profile.model_id.as_str(),
                    profile.recipe.as_str(),
                    profile.backend
                ),
                (id, recipe, None)
            );
            assert_eq!(
                profile.load_options,
                ModelLoadOptions {
                    ctx_size: Some(ctx_size),
                    ..Default::default()
                }
            );
            assert!(profile.logical.is_some());
        }
    }
}

#[tokio::test]
async fn gpu_startup_diagnoses_conflicting_gguf_pin_without_rewriting_it() {
    const DEFAULT_CPU: &str = "First-CPU-GGUF";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let saved = format!(
        r#"
[lemonade]
hardware_profile_initialized = true
[chat]
preferred_device = "gpu"
[chat.gpu]
model = "{GGUF}"
temperature = 0.25
[chat.cpu]
temperature = 0.75
[models]
llm_model_preferences = ["{DEFAULT_CPU}", "{GGUF}"]
[models.load_params]
"{GGUF}" = {{ ctx_size = 4096, batch_size = 128 }}
"{LOOM}" = {{ ctx_size = 8192 }}
"#
    );
    std::fs::write(&path, &saved).unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut catalog = catalog(false);
    catalog.models.push(CatalogModel {
        id: DEFAULT_CPU.into(),
        recipe: "llamacpp".into(),
        downloaded: true,
        labels: ["chat".into()].into(),
        ..Default::default()
    });
    // A GPU profile can run only if Loom's weights are present; the pin is
    // runnable on CPU in both cases, and Gufo is ineligible without XDNA.
    for loom_downloaded in [false, true] {
        catalog
            .models
            .iter_mut()
            .find(|model| model.id == LOOM)
            .unwrap()
            .downloaded = loom_downloaded;
        // Neither an alternative GPU model nor the right weights on CPU
        // can satisfy an exact GPU selection.
        for chat in startup_pickers(catalog.clone(), &config).await {
            assert!(chat.models.is_empty() && chat.provider.is_none());
            assert!(chat.unavailable.contains("Pinned model unavailable"));
        }
        let mut auto = config.clone();
        auto.chat.preferred_device = ChatDevice::Auto;
        auto.chat.gpu.model = None;
        for profile in startup_profiles(catalog.clone(), &auto).await {
            assert_eq!(
                profile.model_id,
                if loom_downloaded { LOOM } else { DEFAULT_CPU }
            );
        }
        let mut recovered = catalog.clone();
        recovered.backends.push(InstalledBackend {
            recipe: "llamacpp".into(),
            backend: "vulkan".into(),
            state: "installed".into(),
            devices: vec!["amd_gpu".into()],
            ..Default::default()
        });
        for profile in startup_profiles(recovered, &config).await {
            assert_eq!(profile.model_id, GGUF);
            assert_eq!(profile.backend.as_deref(), Some("vulkan"));
            assert_eq!(
                profile.load_options,
                ModelLoadOptions {
                    ctx_size: Some(4096),
                    batch_size: Some(128),
                    llamacpp_backend: Some("vulkan".into()),
                    ..Default::default()
                }
            );
            assert!(profile.logical.is_some());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }
}
