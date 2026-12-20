use super::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
    time::timeout,
};

const MODEL: &str = "Qwen4-35B-A3B-Gufo";
const JOB: &str = "backend:gufo:rocm";
const CPU_CHAT: &str = "Gemma-4-E4B-it-GGUF";

struct GgufSetup {
    bge_cached: bool,
    vulkan: Option<&'static str>,
}

const STANDARD: &str = "ggml-org/embeddinggemma-300M-GGUF";
const HQ: &str = "Qwen3-Embedding-4B-GGUF";
const RERANK: &str = "bge-reranker-v2-m3-GGUF";

#[derive(Default)]
struct Retrieval {
    cached: Vec<String>,
    limit: Option<usize>,
    loaded: Vec<Value>,
    awaiting_health: bool,
    fail: bool,
    gpu: bool,
    routed: bool,
    replace_rank_on_pull: bool,
}

impl Retrieval {
    fn row(&self, id: &str) -> Value {
        let checkpoint = if id == STANDARD {
            "ggml-org/embeddinggemma-300M-GGUF:Q8_0"
        } else if id == HQ {
            "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf"
        } else if self.replace_rank_on_pull && self.cached.iter().any(|name| name == RERANK) {
            "replacement"
        } else {
            "bge:Q8_0"
        };
        let label = if id == RERANK {
            "reranking"
        } else {
            "embeddings"
        };
        let mut model = json!({"id":id,"recipe":"llamacpp","labels":[label],"checkpoint":checkpoint,"downloaded": self.cached.iter().any(|v| v == id)});
        if self.routed {
            model["cloud_provider"] = "remote".into();
        }
        model
    }

    fn response(&mut self, path: &str, body: Option<Value>) -> String {
        let body = body.unwrap_or_default();
        match path {
            "/internal/config" => json!({"max_loaded_models":self.limit.unwrap_or(2)}),
            "/internal/set" => {
                self.limit = Some(body["max_loaded_models"].as_u64().unwrap() as usize);
                json!({})
            }
            "/v1/system-info" if self.gpu => json!({
                "devices":{"cpu":{"available":true},"amd_gpu":[{"available":true,"family":"gfx1151"}]},
                "recipes":{"llamacpp":{"backends":{"cpu":{"devices":["cpu"],"state":"installed"},"vulkan":{"devices":["amd_gpu"],"state":"installed"}}}}
            }),
            "/v1/system-info" => json!({"devices":{"cpu":{"available":true}},"recipes":{"llamacpp":{"backends":{"cpu":{"devices":["cpu"],"state":"installed"}}}}}),
            "/v1/health" => {
                self.awaiting_health = false;
                json!({"status":"ok","max_models":{"embedding":2},"all_models_loaded":self.loaded})
            },
            "/v1/downloads" => json!([]),
            "/v1/models?show_all=true" => json!({"data":[self.row(STANDARD),self.row(HQ),self.row(RERANK)]}),
            "/v1/pull" => {
                if self.fail {return "event: error\ndata: {}\n\n".into();}
                self.cached.push(body["model_name"].as_str().unwrap().trim_start_matches("user.").into());
                return "event: complete\ndata: {}\n\n".into();
            }
            "/v1/load" => {
                let id=body["model_name"].as_str().unwrap();
                let row=self.row(id.trim_start_matches("user."));
                assert_eq!(row["downloaded"],true);
                let device = match body["llamacpp_backend"].as_str() {
                    Some("cpu") => "cpu",
                    Some("vulkan") => "gpu",
                    _ => panic!("unexpected retrieval backend: {body}"),
                };
                let mut options = body.clone();
                options.as_object_mut().unwrap().remove("model_name");
                self.loaded.retain(|entry| entry["model_name"] != row["id"]);
                self.loaded.push(json!({
                    "model_name":row["id"],"recipe":"llamacpp","checkpoint":row["checkpoint"],
                    "type":if row["id"] == RERANK {"reranking"} else {"embedding"},
                    "device":device,"recipe_options":options
                }));
                self.awaiting_health = true;
                json!({"status":"success","model_name":id,"recipe":"llamacpp","checkpoint":row["checkpoint"]})
            }
            "/v1/rerank" => {
                assert!(!self.awaiting_health);
                json!({"results":[{"index":0,"relevance_score":0.9}]})
            },
            "/v1/embeddings" => {
                assert!(!self.awaiting_health);
                let width = if body["model"] == HQ {2560} else {768};
                let data = (0..body["input"].as_array().map_or(1,Vec::len)).map(|i| json!({"object":"embedding","index":i,"embedding":vec![0.1; width]})).collect::<Vec<_>>();
                json!({"model":body["model"],"object":"list","data":data,"usage":{"prompt_tokens":1,"total_tokens":1}})
            }
            _ => {
                let id = path.strip_prefix("/v1/models/").unwrap().trim_start_matches("user.").replace("%2F","/");
                self.row(&id)
            }
        }.to_string()
    }
}

struct PullGate {
    model: &'static str,
    started: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

struct ServerState {
    retrieval: Option<Retrieval>,
    pull_gate: Option<PullGate>,
    backend: &'static str,
    xdna_available: bool,
    downloaded: bool,
    cached_after_install: bool,
    ready_alternative: bool,
    mixed_gpu: bool,
    checkpoint: &'static str,
    replace_on_install: bool,
    replace_on_pull: bool,
    loaded: Option<Value>,
    hide_guest: bool,
    install_event: &'static str,
    state_after_install: &'static str,
    job: Option<Value>,
    ready_embeddings: Vec<SetupRole>,
    gguf: Option<GgufSetup>,
    posts: Vec<(String, Value)>,
}

impl ServerState {
    fn response(&mut self, path: &str, body: Option<Value>) -> String {
        if let Some(retrieval) = &mut self.retrieval {
            if let Some(body) = &body {
                self.posts.push((path.into(), body.clone()));
            }
            return retrieval.response(path, body);
        }
        if let Some(body) = body {
            self.posts.push((path.to_owned(), body.clone()));
            match path {
                "/v1/install" => {
                    if let Some(gguf) = &mut self.gguf {
                        assert_eq!(gguf.vulkan, Some("installable"));
                        assert_eq!(
                            body,
                            json!({"recipe":"llamacpp","backend":"vulkan","stream":true,"subscribe":true})
                        );
                        gguf.vulkan = Some("installed");
                        return "event: complete\ndata: {}\n\n".into();
                    }
                    assert_eq!(
                        body,
                        json!({"recipe":"gufo","backend":"rocm","stream":true,"subscribe":true})
                    );
                    if self.install_event == "complete" {
                        self.backend = self.state_after_install;
                        self.downloaded = self.cached_after_install;
                        if self.replace_on_install {
                            self.checkpoint = "substitute";
                        }
                    }
                    return format!(
                        "event: progress\ndata: {{\"percent\":20}}\n\nevent: {}\ndata: {{}}\n\n",
                        self.install_event
                    );
                }
                "/v1/pull" => {
                    assert!(matches!(self.backend, "installed" | "update_available"));
                    assert!(!self.downloaded);
                    let chat = if self.gguf.is_some() { CPU_CHAT } else { MODEL };
                    assert_eq!(
                        body,
                        json!({"model_name":chat,"stream":true,"subscribe":true})
                    );
                    self.downloaded = true;
                    if self.replace_on_pull {
                        self.checkpoint = "substitute";
                    }
                    return "event: complete\ndata: {}\n\n".into();
                }
                "/v1/load" => {
                    assert_eq!(body["model_name"], MODEL);
                    self.loaded = Some(
                        json!({"model_name":MODEL,"recipe":"gufo","type":"llm","device":"gpu",
                        "checkpoint":self.checkpoint,"recipe_options":body}),
                    );
                    return json!({"status":"success","model_name":MODEL,"recipe":"gufo",
                        "checkpoint":self.checkpoint})
                    .to_string();
                }
                "/v1/chat/completions" => {
                    assert_eq!(body["model"], MODEL);
                    return "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into();
                }
                "/v1/downloads/control" => {
                    assert_eq!(body["action"], "remove");
                    let job = self.job.take().unwrap();
                    assert_eq!(body["id"], job["id"]);
                    assert_eq!(job["running"], false);
                    return json!({"status":"ok"}).to_string();
                }
                _ => panic!("unexpected mutation {path}"),
            }
        }
        match (path, &self.gguf) {
            ("/v1/system-info", Some(gguf)) => {
                let mut info = json!({
                    "devices": {"cpu": {"available": true}},
                    "recipes": {"llamacpp": {"backends": {
                        "cpu": {"state": self.backend, "devices": ["cpu"]}
                    }}}
                });
                if self.mixed_gpu {
                    info["recipes"]["llamacpp"]["backends"]["rocm"] = json!({"state":"installable","devices":["amd_gpu"]});
                    info["recipes"]["loom"] = json!({"backends":{"hrx":{"state":"installed","devices":["amd_gpu"]}}});
                }
                if let Some(state) = gguf.vulkan {
                    info["devices"]["amd_gpu"] = json!([{"available":true,"family":"gfx1151"}]);
                    info["recipes"]["llamacpp"]["backends"]["vulkan"] = json!({"state":state,"devices":["amd_gpu"]});
                }
                info
            }
            ("/v1/models?show_all=true", Some(gguf)) => {
                let checkpoint = if self.replace_on_install && gguf.vulkan == Some("installed") { "substitute" } else { "gemma:Q4_K_M" };
                let mut models = vec![json!(
                {"id":CPU_CHAT,"labels":["chat","tool-calling"],"recipe":"llamacpp",
                 "checkpoint":checkpoint,"downloaded":self.downloaded}),
                json!({"id":"bge-reranker-v2-m3-GGUF","labels":["reranking"],"recipe":"llamacpp",
                 "checkpoint":"bge:Q8_0","downloaded":gguf.bge_cached})];
                if self.mixed_gpu {
                    models.push(json!({"id":"gemma-4-E4B-it-Loom","labels":["chat"],"recipe":"loom","checkpoint":"gemma:loom","downloaded":true}));
                }
                if self.ready_alternative {
                    models.push(json!({"id":"Ready-GGUF","labels":["chat"],"recipe":"llamacpp","checkpoint":"ready:Q4","downloaded":true}));
                }
                json!({"data":models})
            },
            ("/v1/models?show_all=true", None) if self.hide_guest && self.backend != "installed" => json!({"data":[]}),
            ("/v1/models?show_all=true", None) => {
                let mut models = vec![json!({"id":MODEL,"labels":["chat"],"recipe":"gufo","checkpoint":self.checkpoint,"downloaded":self.downloaded})];
                models.extend(initial_setup_components().into_iter().filter(|c| self.ready_embeddings.contains(&c.role)).map(|c| json!({
                    "id": c.model_id,
                    "labels": ["embeddings"],
                    "recipe": c.recipe.unwrap_or("llamacpp"),
                    "checkpoint": c.checkpoint.unwrap_or_default(),
                    "downloaded": true,
                })));
                json!({"data": models})
            }
            ("/internal/config", _) => json!({"max_loaded_models":2}),
            ("/v1/health", _) => json!({"status":"ok","all_models_loaded":self.loaded.iter().collect::<Vec<_>>()}),
            (path, None) if path.starts_with("/v1/models/") => {
                let id = path.trim_start_matches("/v1/models/").trim_start_matches("user.");
                assert_eq!(id, MODEL);
                json!({"id":MODEL,"labels":["chat"],"recipe":"gufo","checkpoint":self.checkpoint,"downloaded":self.downloaded})
            }
            ("/v1/system-info", None) => {
                let mut info = json!({"devices":{"amd_gpu":[{"available":true,"family":"gfx1151","integrated":true}],"amd_npu":{"available":self.xdna_available,"family":"XDNA2"}},"recipes":{"gufo":{"backends":{"rocm":{"state":self.backend,"devices":["amd_gpu"],"format":"container","message":"Account cannot open GPU devices","action":"untrusted server text"}}}}});
                if !self.ready_embeddings.is_empty() {
                    info["recipes"]["llamacpp"] = json!({"backends":{"cpu":{"state":"installed"}}});
                }
                if self.ready_embeddings.contains(&SetupRole::NpuEmbedding) {
                    info["recipes"]["flm"] = json!({"backends":{"npu":{"state":"installed","devices":["amd_npu"]}}});
                }
                info
            }
            ("/v1/downloads", _) => json!(self.job.iter().collect::<Vec<_>>()),
            _ => panic!("unexpected read {path}"),
        }.to_string()
    }
}

struct Fixture {
    state: Arc<Mutex<ServerState>>,
    connection: Arc<LemonadeConnection>,
    lock: Arc<tokio::sync::Mutex<()>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(ownership: LemonadeOwnership) -> Self {
        let state = Arc::new(Mutex::new(ServerState {
            retrieval: None,
            pull_gate: None,
            backend: "action_required",
            xdna_available: true,
            downloaded: false,
            cached_after_install: false,
            ready_alternative: false,
            mixed_gpu: false,
            checkpoint: "expected",
            replace_on_install: false,
            replace_on_pull: false,
            loaded: None,
            hide_guest: false,
            install_event: "complete",
            state_after_install: "installed",
            job: None,
            ready_embeddings: Vec::new(),
            gguf: None,
            posts: vec![],
        }));
        let shared = state.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{}", listener.local_addr().unwrap()),
                ownership,
                Some("api".into()),
                Some("admin".into()),
                Default::default(),
            )
            .unwrap(),
        );
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                let mut length = 0;
                loop {
                    line.clear();
                    let n = socket.read_line(&mut line).await.unwrap();
                    if line == "\r\n" || n == 0 {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut data = vec![0; length];
                socket.read_exact(&mut data).await.unwrap();
                let body: Option<Value> =
                    (!data.is_empty()).then(|| serde_json::from_slice(&data).unwrap());
                let gate = shared.lock().pull_gate.take_if(|gate| {
                    path == "/v1/pull"
                        && body
                            .as_ref()
                            .and_then(|body| body["model_name"].as_str())
                            .is_some_and(|name| name.trim_start_matches("user.") == gate.model)
                });
                if let Some(gate) = gate {
                    gate.started.send(()).unwrap();
                    gate.resume.await.unwrap();
                }
                let body = shared.lock().response(&path, body);
                let content_type = if path == "/v1/chat/completions" {
                    "Content-Type: text/event-stream\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\n{content_type}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self {
            state,
            connection,
            lock: Default::default(),
            server,
        }
    }
    fn block_pull(&self, model: &'static str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (started, observed) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        self.state.lock().pull_gate = Some(PullGate {
            model,
            started,
            resume,
        });
        (observed, release)
    }

    fn demand(&self) -> Demand {
        Demand {
            reviewed: None,
            connection: self.connection.clone(),
            events: tokio::sync::broadcast::channel(16).0,
            lock: self.lock.clone(),
            cancellation: CancellationToken::new(),
        }
    }
    async fn catalog(&self) -> LemonadeServerCatalog {
        Discovery::Backend.read(&self.connection).await.unwrap()
    }
    async fn session(&self) -> Result<SetupSession> {
        SetupSession::start(
            self.connection.clone(),
            tokio::sync::broadcast::channel(16).0,
            self.lock.clone(),
            false,
            Discovery::Backend,
        )
        .await
    }
    async fn provision(&self) -> Result<bool> {
        let mut config = AppConfig::default();
        config.chat.gpu.model = Some(MODEL.into());
        self.session()
            .await?
            .prepare_chat(&target(), &u_forge_core::ChatDevice::Gpu, &config)
            .await
    }
    fn paths(&self) -> Vec<String> {
        self.state
            .lock()
            .posts
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn external_save_waits_for_engine_install_before_discovery(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    cx.update(crate::UiTheme::init);
    let tmp = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(tmp.path());
    config.storage.db_path = tmp.path().join("world.db");
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let f = rt.block_on(Fixture::new(LemonadeOwnership::External));
    {
        let mut state = f.state.lock();
        state.backend = "installable";
        state.cached_after_install = true;
    }
    let view = cx.new(|cx| {
        AppView::new_profiled(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
            graph.clone(),
            graph.get_schema_manager(),
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            Arc::new(config.clone()),
            rt,
            StartupTimeline::default(),
            Some(f.connection.clone()),
            cx,
        )
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(view.state.catalog_chat_profile.is_none());
        view.do_install_lemonade_backend(
            SetupBackendInstallRequested {
                recipe: "gufo".into(),
                backend: "rocm".into(),
                confirmed_external: true,
            },
            cx,
        );
        // Save before GPUI can run the install. External discovery doesn't
        // acquire the management lock and would race ahead of installation.
        config.chat.response_reserve += 1;
        let review = AcquisitionReview::capture(view.chat_catalog().unwrap(), &config);
        view.saved_config = Some(config.clone());
        view.request_live_profile(review, cx);
        view.advance_live_profile(cx);
        assert_ne!(view.lemonade_init_state, LemonadeInitState::Discovering);
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(!view.profile_pending);
        assert_eq!(
            view.state.app_config.chat.response_reserve,
            config.chat.response_reserve
        );
        assert!(
            view.chat_panel
                .read(cx)
                .selected_chat_route()
                .unwrap()
                .contains(MODEL)
        );
    });
    assert_eq!(f.paths(), ["/v1/install"]);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn cold_queued_turn_requires_the_original_registration(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    cx.update(crate::UiTheme::init);
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    for (startup, replace, exact_saver) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (false, true, false),
        (true, false, true),
        (false, true, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = chat_only_config(tmp.path());
        if exact_saver {
            config.chat.routing_preference =
                Some(u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver);
            config.chat.preferred_device = u_forge_core::ChatDevice::Gpu;
        }
        config.storage.db_path = tmp.path().join("world.db");
        let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
        let f = rt.block_on(Fixture::new(LemonadeOwnership::Embedded));
        {
            let mut state = f.state.lock();
            state.backend = "installed";
            state.replace_on_pull = replace;
            // Leave startup cold for the on-use cases, then clear the stopped job.
            if !startup {
                state.job =
                    Some(json!({"id":format!("model:{MODEL}"),"status":"error","running":false}));
            }
        }
        let view = cx.new(|cx| {
            AppView::new_profiled(
                u_forge_graph_view::build_snapshot(&graph).unwrap(),
                graph.clone(),
                graph.get_schema_manager(),
                config.data.import_file.clone(),
                config.data.schema_dir.clone(),
                Arc::new(config),
                rt.clone(),
                StartupTimeline::default(),
                Some(f.connection.clone()),
                cx,
            )
        });
        let panel = view.read_with(cx, |view, _| view.chat_panel.clone());
        let runtime = rt.clone();
        let mut queue_at_metadata = startup;
        let _observer = view.update(cx, |_, cx| {
            cx.observe(&panel, move |view, panel, cx| {
                if queue_at_metadata
                    && view.lemonade_init_state == LemonadeInitState::CapabilitiesLoading
                {
                    queue_at_metadata = false;
                    panel.update(cx, |panel, cx| panel.queue_startup_turn(cx));
                }
                // Join before GPUI polls its observer on the deterministic dispatcher.
                if let Some(run) = panel.read(cx).test_completion() {
                    runtime.block_on(async {
                        tokio::time::timeout(std::time::Duration::from_secs(5), run)
                            .await
                            .unwrap()
                            .unwrap();
                    });
                }
            })
        });
        cx.run_until_parked();
        if !startup {
            assert!(f.paths().is_empty());
            f.state.lock().job = None;
            panel.update(cx, |panel, cx| panel.queue_startup_turn(cx));
            cx.run_until_parked();
        }
        // A later warm inventory check must not replay either terminal turn.
        view.update(cx, |view, cx| assert!(view.check_demand(None, cx)));
        cx.run_until_parked();
        let paths = f.paths();
        let count = |path| paths.iter().filter(|p| p.as_str() == path).count();
        assert_eq!(count("/v1/pull"), 1, "{paths:?}");
        assert_eq!(count("/v1/load"), usize::from(!replace), "{paths:?}");
        assert_eq!(
            count("/v1/chat/completions"),
            usize::from(!replace),
            "startup={startup} {paths:?}"
        );
        panel.read_with(cx, |panel, cx| {
            assert!(!panel.has_active_run());
            let message = panel.last_test_message(cx);
            let expected = if replace {
                "model changed. Message not sent"
            } else {
                "ready"
            };
            assert!(message.contains(expected), "{message}");
        });
    }
}

#[cfg(target_os = "linux")]
fn retrieval_desktop(
    cx: &mut gpui::TestAppContext,
    dir: &std::path::Path,
) -> (Fixture, gpui::Entity<AppView>, u_forge_core::ObjectId) {
    use gpui::AppContext;
    use u_forge_core::{ChunkType, LlamaCppDevice, ObjectBuilder};
    cx.update(crate::UiTheme::init);
    let mut config = AppConfig::default();
    config.storage.db_path = dir.join("world.db");
    config.lemonade.hardware_profile_initialized = true;
    config.lemonade.max_loaded_models = 2;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.standard.npu_enabled = false;
    config.embedding.high_quality_embedding = false;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Disabled;
    config.chat.rerank = false;
    let path = dir.join("u-forge.toml");
    let baseline = AppConfig {
        source_path: Some(path.clone()),
        ..Default::default()
    };
    baseline.persist_settings(&config).unwrap();
    let config = AppConfig::load(&path).unwrap();
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let id = ObjectBuilder::character("Mayor".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(id, "Seldon Vault".into(), ChunkType::Description)
        .unwrap();
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let f = rt.block_on(Fixture::new(LemonadeOwnership::Embedded));
    f.state.lock().retrieval = Some(Retrieval {
        gpu: true,
        ..Default::default()
    });
    let view = cx.new(|cx| {
        AppView::new_profiled(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
            graph.clone(),
            graph.get_schema_manager(),
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            Arc::new(config.clone()),
            rt,
            StartupTimeline::default(),
            Some(f.connection.clone()),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        graph.get_stats().unwrap().embedded_count,
        1,
        "{:?}",
        f.paths()
    );
    (f, view, id)
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn managed_limit_save_applies_live_without_another_pull(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let (f, view, _) = retrieval_desktop(cx, tmp.path());
    let start = f.paths().len();
    let (settings, mut config) = view.update(cx, |view, cx| {
        view.select_preferences(true, cx);
        (
            view.settings_view.clone().unwrap(),
            (*view.state.app_config).clone(),
        )
    });
    config.lemonade.max_loaded_models = 3;
    settings.update(cx, |s, cx| s.save_test_profile(&config, cx));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(!v.profile_pending);
        assert_eq!(v.lemonade_init_state, LemonadeInitState::Ready);
        assert_eq!(v.state.app_config.lemonade.max_loaded_models, 3);
    });
    assert_eq!(f.state.lock().retrieval.as_ref().unwrap().limit, Some(3));
    assert!(!f.paths()[start..].iter().any(|p| p == "/v1/pull"));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn live_save_waits_for_backfill_and_retires_the_old_search(cx: &mut gpui::TestAppContext) {
    use crate::search_panel::SearchPanelStatus;
    use u_forge_core::{ChunkType, ObjectBuilder};

    let tmp = tempfile::tempdir().unwrap();
    let (f, view, mayor) = retrieval_desktop(cx, tmp.path());
    let (graph, search, mut latest) = view.read_with(cx, |view, _| {
        (
            view.state.graph.clone(),
            view.search_panel.clone(),
            (*view.state.app_config).clone(),
        )
    });
    let planet = ObjectBuilder::location("Terminus".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(planet, "Foundation".into(), ChunkType::Description)
        .unwrap();

    let mut obsolete = latest.clone();
    obsolete.embedding.high_quality_embedding = true;
    view.read_with(cx, |view, _| {
        enable_hq_device(&mut obsolete, view.chat_catalog())
    });
    latest.chat.response_reserve += 1;
    let reserve = latest.chat.response_reserve;

    let settings = view.update(cx, |view, cx| {
        view.select_preferences(true, cx);
        view.settings_view.clone().unwrap()
    });
    // Step through the shared inventory check, stopping at dispatch before
    // GPUI can deliver either completion.
    view.update(cx, |view, cx| view.run_embedding_plan(true, cx));
    search.update(cx, |panel, cx| panel.submit_test_query("Vault", cx));
    let start = std::time::Instant::now();
    while !view.read_with(cx, |view, _| view.state.embedding_plan.is_active()) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5) && cx.background_executor.tick(),
            "backfill never started"
        );
    }
    assert_eq!(
        search.read_with(cx, |p, _| p.status()),
        Some(SearchPanelStatus::Searching)
    );
    for config in [obsolete, latest] {
        settings.update(cx, |settings, cx| settings.save_test_profile(&config, cx));
        let saved = AppConfig::load(&tmp.path().join("u-forge.toml")).unwrap();
        assert_eq!(
            saved.embedding.high_quality_embedding,
            config.embedding.high_quality_embedding
        );
        assert_eq!(saved.chat.response_reserve, config.chat.response_reserve);
        view.update(cx, |view, cx| {
            // Even another drain notification cannot skip plan acknowledgment.
            view.advance_live_profile(cx);
            assert!(view.profile_pending);
            assert_eq!(view.lemonade_init_state, LemonadeInitState::Ready);
            assert!(view.state.embedding_plan.is_active());
            assert_ne!(view.state.app_config.chat.response_reserve, reserve);
        });
    }
    assert_eq!(search.read_with(cx, |p, _| p.status()), None);
    search.update(cx, |panel, cx| panel.submit_test_query("Foundation", cx));
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(!view.profile_pending);
        assert_eq!(view.lemonade_init_state, LemonadeInitState::Ready);
        assert_eq!(view.state.app_config.chat.response_reserve, reserve);
        assert!(!view.state.app_config.embedding.high_quality_embedding);
        assert!(view.state.hq_queue.is_none());
        assert!(!view.state.embedding_plan.is_active());
    });
    assert_eq!(f.paths().iter().filter(|p| *p == "/v1/pull").count(), 1);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 2);
    search.read_with(cx, |panel, _| {
        assert!(panel.test_used_words_without_standard_semantics());
        assert!(panel.has_test_result(planet));
        assert!(!panel.has_test_result(mayor));
    });
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn saving_hq_model_replaces_a_full_old_index_and_resumes_search(cx: &mut gpui::TestAppContext) {
    use u_forge_core::{EmbeddingSpace, EmbeddingTarget, StorageConfig};
    let tmp = tempfile::tempdir().unwrap();
    let old = EmbeddingSpace {
        model: "retired-hq".into(),
        checkpoint_revision: "original".into(),
        preprocessing: "literal".into(),
        output_transform: "cosine".into(),
        implementation: "fixture".into(),
        dimensions: 4096,
    };
    let storage = StorageConfig {
        db_path: tmp.path().join("world.db"),
        high_quality_embedding_dimensions: old.dimensions,
        ..Default::default()
    };
    drop(KnowledgeGraph::with_storage_config(&storage).unwrap());
    let (f, view, id) = retrieval_desktop(cx, tmp.path());
    let (graph, mut config) = view.read_with(cx, |view, _| {
        (view.state.graph.clone(), (*view.state.app_config).clone())
    });
    let chunk = graph.get_text_chunks(id).unwrap()[0].id;
    graph
        .upsert_chunk_embedding_hq(&old, chunk, &[0.5; 4096])
        .unwrap();
    assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 1);
    config.embedding.high_quality_embedding = true;
    view.update(cx, |view, cx| {
        enable_hq_device(&mut config, view.chat_catalog());
        let review = AcquisitionReview::capture(view.chat_catalog().unwrap(), &config);
        view.saved_config = Some(config);
        view.request_live_profile(review, cx);
    });
    cx.run_until_parked();
    let search = view.read_with(cx, |view, _| {
        assert!(!view.profile_pending && !view.state.embedding_plan.is_active());
        let current = view
            .state
            .hq_queue
            .as_ref()
            .unwrap()
            .embedding_space()
            .unwrap();
        assert_eq!(current.dimensions, 2560);
        graph
            .check_embedding_space(EmbeddingTarget::HighQuality, current)
            .unwrap();
        view.search_panel.clone()
    });
    assert!(
        graph
            .check_embedding_space(EmbeddingTarget::HighQuality, &old)
            .is_err()
    );
    let before = f.paths();
    view.update(cx, |view, cx| view.run_embedding_plan(true, cx));
    cx.run_until_parked();
    assert_eq!(f.paths(), before);
    search.update(cx, |panel, cx| panel.submit_test_query("Seldon", cx));
    cx.run_until_parked();
    assert!(search.read_with(cx, |panel, _| panel.test_hq_semantics_applied()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn desktop_reactivates_evicted_weights_and_resumes_pending_search(cx: &mut gpui::TestAppContext) {
    use u_forge_core::LlamaCppDevice;
    let tmp = tempfile::tempdir().unwrap();
    let (f, view, id) = retrieval_desktop(cx, tmp.path());
    let (graph, mut config) = view.read_with(cx, |view, _| {
        (view.state.graph.clone(), (*view.state.app_config).clone())
    });
    f.state.lock().retrieval.as_mut().unwrap().cached.clear();
    let search = view.read_with(cx, |view, _| view.search_panel.clone());
    search.update(cx, |panel, cx| panel.submit_test_query("Vault", cx));
    cx.run_until_parked();
    assert!(search.read_with(cx, |panel, _| panel.has_test_result(id)));
    assert!(
        search.read_with(cx, |panel, _| panel.test_standard_semantics_applied()),
        "{:?}",
        f.paths()
    );
    assert_eq!(
        f.paths()
            .iter()
            .filter(|p| p.as_str() == "/v1/pull")
            .count(),
        2
    );
    // A successful Save hands its new profile to this same live boundary.
    config.embedding.high_quality_embedding = true;
    view.read_with(cx, |view, _| {
        enable_hq_device(&mut config, view.chat_catalog())
    });
    assert_eq!(
        config.embedding.high_quality.llamacpp_device,
        LlamaCppDevice::Gpu
    );
    view.update(cx, |view, cx| {
        let review = AcquisitionReview::capture(view.chat_catalog().unwrap(), &config);
        view.saved_config = Some(config);
        view.request_live_profile(review, cx);
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| !view.profile_pending
        && view.state.app_config.embedding.high_quality_embedding));
    assert_eq!(
        f.paths()
            .iter()
            .filter(|p| p.as_str() == "/v1/pull")
            .count(),
        3
    );
    assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
    assert!(
        view.read_with(cx, |view, _| view.state.hq_queue.is_some()),
        "{:?}",
        f.paths()
    );
    assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 1);
    let indexed = f.paths();
    view.update(cx, |view, cx| view.run_embedding_plan(true, cx));
    cx.run_until_parked();
    assert_eq!(f.paths(), indexed, "no work on a warm, complete index");
    search.update(cx, |panel, cx| panel.submit_test_query("Seldon", cx));
    cx.run_until_parked();
    assert!(search.read_with(cx, |panel, _| panel.test_hq_semantics_applied()));
    assert!(search.read_with(cx, |panel, _| panel.has_test_result(id)));
}

fn assert_downloaded(catalog: &LemonadeServerCatalog, id: &str, downloaded: bool) {
    assert_eq!(
        catalog
            .models
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.downloaded),
        Some(downloaded),
        "{id}"
    );
}

#[tokio::test]
async fn standard_inventory_arrives_while_reranking_pull_is_pending() {
    use u_forge_core::{LlamaCppDevice, config::AutoChat};

    for cached in [false, true] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        f.state.lock().retrieval = Some(Retrieval {
            cached: cached.then(|| STANDARD.into()).into_iter().collect(),
            ..Default::default()
        });
        let mut config = AppConfig::default();
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
        config.embedding.standard.npu_enabled = false;
        config.embedding.high_quality_embedding = false;
        config.chat.rerank = true;
        config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
        config.workload.auto_chat = AutoChat::ReadyOnly;

        let (started, release) = f.block_pull(RERANK);
        let (send, receive) = oneshot::channel();
        let (inventory, early) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                f.demand().reconcile_with_standard(&config, Some(send)),
                async {
                    started.await.unwrap();
                    let early = receive.await.expect("successful Standard inventory");
                    assert!(f.lock.try_lock().is_err());
                    release.send(()).unwrap();
                    early
                }
            )
        })
        .await
        .expect("Standard must be reported before the blocked reranking pull completes");
        let inventory = inventory.unwrap();
        assert!(inventory.issues.is_empty(), "{:?}", inventory.issues);
        assert!(inventory.changed);
        assert_eq!(early.base_url, inventory.catalog.base_url);
        assert!(early.has_ready_backend("llamacpp", "cpu"));
        assert_downloaded(&early, STANDARD, true);
        assert_downloaded(&early, RERANK, false);
        assert_downloaded(&inventory.catalog, STANDARD, true);
        assert_downloaded(&inventory.catalog, RERANK, true);
        assert_eq!(f.paths().len(), if cached { 1 } else { 2 });

        let (send, receive) = oneshot::channel();
        drop(receive);
        let no_op = f
            .demand()
            .reconcile_with_standard(&config, Some(send))
            .await
            .unwrap();
        assert!(no_op.issues.is_empty(), "{:?}", no_op.issues);
        assert!(!no_op.changed);
    }
}

#[tokio::test]
async fn cached_npu_inventory_is_reported_only_when_standard_is_enabled() {
    use u_forge_core::{LlamaCppDevice, config::AutoChat};

    let npu = initial_setup_components()
        .into_iter()
        .find(|c| c.role == SetupRole::NpuEmbedding)
        .unwrap()
        .model_id;
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().ready_embeddings = vec![SetupRole::NpuEmbedding];
    let mut config = AppConfig::default();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    config.embedding.high_quality_embedding = false;
    config.chat.rerank = false;
    config.workload.auto_chat = AutoChat::ReadyOnly;
    for enabled in [false, true] {
        config.embedding.standard.npu_enabled = enabled;
        let (send, receive) = oneshot::channel();
        let inventory = f
            .demand()
            .reconcile_with_standard(&config, Some(send))
            .await
            .unwrap();
        assert!(inventory.issues.is_empty(), "{:?}", inventory.issues);
        assert!(!inventory.changed);
        assert_downloaded(&inventory.catalog, npu, true);
        if enabled {
            let early = receive.await.unwrap();
            assert_downloaded(&early, npu, true);
            assert!(early.has_ready_backend("flm", "npu"));
        } else {
            assert!(receive.await.is_err());
        }
    }
    assert!(f.paths().is_empty());
}

#[tokio::test]
async fn cancellation_during_standard_pull_closes_milestone_without_inventory() {
    use u_forge_core::{LlamaCppDevice, config::AutoChat};

    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval::default());
    let mut config = AppConfig::default();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.standard.npu_enabled = false;
    config.embedding.high_quality_embedding = false;
    config.chat.rerank = false;
    config.workload.auto_chat = AutoChat::ReadyOnly;

    let (started, release) = f.block_pull(STANDARD);
    let demand = f.demand();
    let token = demand.cancellation.clone();
    let (send, receive) = oneshot::channel();
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(demand.reconcile_with_standard(&config, Some(send)), async {
            started.await.unwrap();
            token.supersede();
        })
    })
    .await
    .expect("reconciliation must stop while the Standard pull is blocked");
    assert_eq!(result.err().unwrap().to_string(), "Profile superseded");
    assert!(receive.await.is_err());
    assert!(f.lock.try_lock().is_ok());
    release.send(()).unwrap();
}

#[tokio::test]
async fn unsupported_hq_context_is_not_downloaded() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval {
        gpu: true,
        cached: vec![STANDARD.into()],
        ..Default::default()
    });
    let mut config = AppConfig::default();
    config.chat.rerank = false;
    config.embedding.standard.npu_enabled = false;
    config.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu;
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = u_forge_core::LlamaCppDevice::Gpu;
    config
        .models
        .load_params
        .entry(HQ.into())
        .or_default()
        .ctx_size = Some(2048);
    let inventory = f.demand().reconcile(&config).await.unwrap();
    assert!(
        inventory
            .issues
            .iter()
            .any(|message| message.contains("Unsupported embedding registration"))
    );
    assert!(f.paths().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn exact_saver_standard_unlocks_auto_cpu_hq_only_when_enabled() {
    use u_forge_core::{
        LlamaCppDevice,
        config::{ExactSelection, ExecutionTarget},
        routing_policy::ManualRoutingPreference::PowerSaver,
    };
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval {
        gpu: true,
        cached: vec![STANDARD.into()],
        ..Default::default()
    });
    let mut config = AppConfig::default();
    config.chat.routing_preference = Some(PowerSaver);
    config.chat.rerank = false;
    config.embedding.standard.npu_enabled = false;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;

    // A seeded GPU is not consent, and an exact choice cannot enable a disabled lane.
    f.demand().reconcile(&config).await.unwrap();
    assert!(f.paths().is_empty());
    config.selections.standard = Some(ExactSelection {
        model: STANDARD.into(),
        target: ExecutionTarget::Gpu,
    });
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    f.demand().reconcile(&config).await.unwrap();
    assert!(f.paths().is_empty());

    config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    f.demand().reconcile(&config).await.unwrap();
    assert!(f.paths().is_empty(), "Auto HQ cannot inherit GPU consent");

    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
    let ready = f.demand().reconcile(&config).await.unwrap();
    assert!(ready.issues.is_empty(), "{:?}", ready.issues);
    assert_eq!(f.paths(), ["/v1/pull"]);
    assert_eq!(f.state.lock().posts[0].1["model_name"], HQ);
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let chat = prepare_lemonade_chat(f.connection.clone(), &ready.catalog, &config);
    let activation = activate_lemonade_capabilities(
        chat,
        ready.catalog,
        Arc::new(config),
        &graph,
        StartupTimeline::default(),
    )
    .await
    .unwrap();
    assert!(activation.queue.has_embedding());
    // The HTTP fixture can exercise CPU activation through the probe, but
    // cannot attest a native CPU router. Width alone must not publish HQ.
    assert!(activation.hq_queue.is_none());
    let state = f.state.lock();
    assert!(
        state
            .posts
            .iter()
            .any(|(path, body)| path == "/v1/embeddings"
                && body["model"] == HQ
                && body["input"] == json!(["dimension probe"]))
    );
    for (model, backend) in [(STANDARD, "vulkan"), (HQ, "cpu")] {
        assert!(
            state.posts.iter().any(|(path, body)| path == "/v1/load"
                && body["model_name"] == model
                && body["llamacpp_backend"] == backend),
            "{:?}",
            state.posts
        );
    }
}

#[tokio::test]
async fn exact_saver_retrieval_pulls_only_selected_ids_and_dispatches_on_selected_backend() {
    exercise_retrieval(false).await;
}

#[tokio::test]
async fn portable_retrieval_pulls_only_selected_ids_and_dispatches_on_enabled_backend() {
    exercise_retrieval(true).await;
}

async fn exercise_retrieval(portable: bool) {
    use u_forge_core::{
        LlamaCppDevice,
        config::{ExactSelection, ExecutionTarget},
        routing_policy::ManualRoutingPreference::PowerSaver,
    };
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval {
        gpu: true,
        ..Default::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let mut config = AppConfig::default();
    config.chat.routing_preference = Some(PowerSaver);
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    config.chat.rerank = true;
    config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
    let gpu = |model: &str| {
        Some(ExactSelection {
            model: model.into(),
            target: ExecutionTarget::Gpu,
        })
    };
    config.selections.standard = gpu("missing");
    config.selections.high_quality = gpu("missing-hq");
    config.selections.reranking = gpu("missing-rank");
    let missing = f.demand().reconcile(&config).await.unwrap();
    assert!(!missing.issues.is_empty());
    assert!(f.paths().is_empty());
    config.selections.standard = gpu(STANDARD);
    config.selections.high_quality = gpu(HQ);
    config.selections.reranking = gpu(RERANK);
    if portable {
        config.logical_standard = missing
            .catalog
            .logical_id_for(Capability::Embedding, STANDARD);
        config.logical_high_quality = missing.catalog.logical_id_for(Capability::Embedding, HQ);
        config.logical_reranking = missing
            .catalog
            .logical_id_for(Capability::Reranking, RERANK);
        assert!(
            config.logical_standard.is_some()
                && config.logical_high_quality.is_some()
                && config.logical_reranking.is_some()
        );
        config.selections = Default::default();
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
        config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
        let deferred = f.demand().reconcile(&config).await.unwrap();
        assert!(!deferred.changed);
        assert!(f.paths().is_empty());
        config.chat.routing_preference =
            Some(u_forge_core::routing_policy::ManualRoutingPreference::Performance);
    }
    let (send, receive) = oneshot::channel();
    let ready = f
        .demand()
        .reconcile_with_standard(&config, Some(send))
        .await
        .unwrap();
    assert!(ready.issues.is_empty(), "{:?}", ready.issues);
    assert_eq!(f.paths(), vec!["/v1/pull"; 3]);
    let early = receive.await.unwrap();
    assert_downloaded(&early, STANDARD, true);
    assert_downloaded(&early, RERANK, false);
    assert_downloaded(&early, HQ, false);
    let chat = prepare_lemonade_chat(f.connection.clone(), &ready.catalog, &config);
    let activation = activate_lemonade_capabilities(
        chat,
        ready.catalog,
        Arc::new(config.clone()),
        &graph,
        StartupTimeline::default(),
    )
    .await
    .unwrap();
    assert!(
        activation.queue.has_embedding() && activation.hq_queue.is_some(),
        "{:?}",
        activation.retrieval_status
    );
    let hits = activation
        .queue
        .rerank("Mayor", vec!["Vault".into()], None)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!f.demand().reconcile(&config).await.unwrap().changed);
    let state = f.state.lock();
    for model in [STANDARD, HQ, RERANK] {
        assert_eq!(
            state
                .posts
                .iter()
                .filter(|(path, body)| path == "/v1/pull" && body["model_name"] == model)
                .count(),
            1
        );
        assert!(
            state.posts.iter().any(|(path, body)| path == "/v1/load"
                && body["model_name"] == model
                && body["llamacpp_backend"] == "vulkan"),
            "{:?}",
            state.posts
        );
    }
}

#[tokio::test]
async fn exact_retrieval_refuses_to_publish_a_replaced_registration() {
    use u_forge_core::{
        LlamaCppDevice,
        config::{ExactSelection, ExecutionTarget},
    };
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval {
        replace_rank_on_pull: true,
        ..Default::default()
    });
    let mut config = AppConfig::default();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    config.embedding.standard.npu_enabled = false;
    config.embedding.high_quality_embedding = false;
    config.chat.rerank = true;
    config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
    config.selections.reranking = Some(ExactSelection {
        model: RERANK.into(),
        target: ExecutionTarget::Cpu,
    });
    let error = f.demand().reconcile(&config).await.err().unwrap();
    assert!(error.to_string().contains("Registration changed"));
    assert_eq!(f.paths(), ["/v1/pull"]);
}

#[tokio::test]
async fn saver_gufo_needs_explicit_target_and_xdna_before_pull_or_activation() {
    use u_forge_core::{ChatDevice, routing_policy::ManualRoutingPreference::PowerSaver};
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().backend = "installable";
    let tmp = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(tmp.path());
    config.chat.routing_preference = Some(PowerSaver);
    for (device, xdna) in [(ChatDevice::Auto, true), (ChatDevice::Gpu, false)] {
        config.chat.preferred_device = device;
        f.state.lock().xdna_available = xdna;
        let inventory = f.demand().reconcile(&config).await.unwrap();
        assert!(f.paths().is_empty());
        assert!(
            prepare_lemonade_chat(f.connection.clone(), &inventory.catalog, &config)
                .provider
                .is_none()
        );
    }
    f.state.lock().xdna_available = true;
    let ready = f.demand().reconcile(&config).await.unwrap();
    assert!(ready.issues.is_empty(), "{:?}", ready.issues);
    assert_eq!(f.paths(), ["/v1/install", "/v1/pull"]);
    let chat = prepare_lemonade_chat(f.connection.clone(), &ready.catalog, &config);
    assert_eq!(chat.provider.unwrap().model, MODEL);
    assert_eq!(chat.models[0].recipe, "gufo");
    assert_eq!(chat.profile.unwrap().backend(), "rocm");
}

#[tokio::test]
async fn automatic_retrieval_provisions_and_serves_on_the_same_concrete_backend() {
    use u_forge_core::{
        ChunkType, ObjectBuilder,
        routing_policy::ManualRoutingPreference::{Performance, PowerSaver},
    };
    for (gpu, mode, backend) in [
        (true, Performance, "vulkan"),
        (true, PowerSaver, "cpu"),
        (false, Performance, "cpu"),
    ] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        f.state.lock().retrieval = Some(Retrieval {
            gpu,
            ..Default::default()
        });
        let tmp = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();
        let id = ObjectBuilder::character("Mayor".into())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunks(vec![(id, "Seldon Vault".into(), ChunkType::Description)])
            .unwrap();
        let mut fresh = AppConfig::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../defaults/config/u-forge.toml"
        )))
        .unwrap();
        let catalog = LemonadeServerCatalog::discover_with_connection(f.connection.clone())
            .await
            .unwrap();
        assert!(fresh.initialize_hardware_profile(&catalog));
        let mut pair = fresh.backend_profiles();
        pair.active = mode;
        pair.get_mut(mode).embedding.high_quality_embedding = false;
        let config = pair.project(&fresh);
        let ready = f.demand().reconcile(&config).await.unwrap();
        assert!(ready.issues.is_empty(), "{:?}", ready.issues);
        assert_eq!(f.paths(), vec!["/v1/pull"; 2]);
        let chat = prepare_lemonade_chat(f.connection.clone(), &ready.catalog, &config);
        let activation = activate_lemonade_capabilities(
            chat,
            ready.catalog,
            Arc::new(config),
            &graph,
            StartupTimeline::default(),
        )
        .await
        .unwrap();
        let queue = &activation.queue;
        EmbeddingPlan::embed_all()
            .execute(&graph, queue, None, |_| {})
            .await;
        assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
        assert_eq!(queue.embed("Mayor").await.unwrap().len(), 768);
        assert_eq!(
            queue
                .rerank("Mayor", vec!["Vault".into()], None)
                .await
                .unwrap()
                .len(),
            1
        );
        let state = f.state.lock();
        for id in [STANDARD, RERANK] {
            assert!(
                state
                    .posts
                    .iter()
                    .any(|(p, b)| p == "/v1/load" && b["model_name"] == id)
            );
        }
        for (path, body) in &state.posts {
            if path == "/v1/load" {
                assert_eq!(body["llamacpp_backend"], backend);
                assert_ne!(body["model_name"], HQ);
            }
        }
    }
}

#[tokio::test]
async fn cold_then_enable_hq_and_resume_missing_only_index() {
    use u_forge_core::{ChunkType, LlamaCppDevice, ObjectBuilder};
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval::default());
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let id = ObjectBuilder::character("Mayor".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunks(vec![(id, "Seldon Vault".into(), ChunkType::Description)])
        .unwrap();
    let mut config = AppConfig::default();
    config.lemonade.hardware_profile_initialized = true;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.standard.npu_enabled = false;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Disabled;
    config.embedding.high_quality_embedding = false;
    config.chat.rerank = true;
    config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
    // Ready only constrains ordinary chat, not independent retrieval jobs.
    config.workload.auto_chat = u_forge_core::config::AutoChat::ReadyOnly;
    let first = f.demand().reconcile(&config).await.unwrap();
    assert!(first.issues.is_empty(), "{:?}", first.issues);
    assert!(
        !first
            .catalog
            .models
            .iter()
            .find(|m| m.id == HQ)
            .unwrap()
            .downloaded
    );
    config.embedding.high_quality_embedding = true;
    enable_hq_device(&mut config, Some(&first.catalog));
    assert_eq!(
        config.embedding.high_quality.llamacpp_device,
        LlamaCppDevice::Cpu
    );
    let (a, b) = tokio::join!(f.demand().reconcile(&config), f.demand().reconcile(&config));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.changed, b.changed);
    assert!(a.issues.is_empty(), "{:?}", a.issues);
    assert!(
        a.catalog
            .models
            .iter()
            .find(|m| m.id == HQ)
            .unwrap()
            .downloaded
    );
    assert_eq!(f.paths(), vec!["/v1/pull"; 3]);
    let chat = prepare_lemonade_chat(f.connection.clone(), &a.catalog, &config);
    let activation = activate_lemonade_capabilities(
        chat,
        a.catalog,
        Arc::new(config.clone()),
        &graph,
        StartupTimeline::default(),
    )
    .await
    .unwrap();
    assert!(
        activation.queue.has_embedding(),
        "{:?} {:?}",
        activation.retrieval_status,
        f.paths()
    );
    assert!(activation.queue.has_reranking());
    assert!(
        f.state
            .lock()
            .posts
            .iter()
            .any(|(p, b)| p == "/v1/embeddings" && b["model"] == HQ)
    );
    // On this base an HTTP fixture cannot attest a real CPU router. Never
    // accept width as proof; still publish and resume the standard lane.
    let plan = EmbeddingPlan::embed_all();
    plan.execute(
        &graph,
        &activation.queue,
        activation.hq_queue.as_ref(),
        |_| {},
    )
    .await;
    assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
    let paths = f.paths();
    assert!(!f.demand().reconcile(&config).await.unwrap().changed);
    EmbeddingPlan::embed_all()
        .execute(
            &graph,
            &activation.queue,
            activation.hq_queue.as_ref(),
            |_| {},
        )
        .await;
    assert_eq!(paths, f.paths());
    f.state
        .lock()
        .retrieval
        .as_mut()
        .unwrap()
        .cached
        .retain(|id| id != HQ);
    assert!(f.demand().reconcile(&config).await.unwrap().changed);
    assert_eq!(f.paths().len(), paths.len() + 1);
}

#[tokio::test]
async fn owned_failures_supersession_and_external_are_not_retried() {
    for owner in [LemonadeOwnership::External, LemonadeOwnership::Embedded] {
        let f = Fixture::new(owner).await;
        f.state.lock().retrieval = Some(Retrieval {
            cached: if owner == LemonadeOwnership::External {
                vec![STANDARD.into()]
            } else {
                vec![]
            },
            fail: true,
            ..Default::default()
        });
        let mut config = AppConfig::default();
        config.chat.rerank = false;
        config.embedding.standard.npu_enabled = false;
        config.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu;
        config.embedding.high_quality_embedding = false;
        let demand = f.demand();
        demand.cancellation.supersede();
        let _ = demand.reconcile(&config).await;
        assert!(f.paths().is_empty());
        let (send, receive) = oneshot::channel();
        let inventory = f
            .demand()
            .reconcile_with_standard(&config, Some(send))
            .await
            .unwrap();
        assert!(receive.await.is_err());
        if owner == LemonadeOwnership::Embedded {
            assert_eq!(f.paths(), ["/v1/pull"]);
            assert!(!inventory.issues.is_empty());
        } else {
            assert!(f.paths().is_empty());
            assert_downloaded(&inventory.catalog, STANDARD, true);
        }
        assert!(!inventory.changed);
    }
}

#[tokio::test]
async fn recommended_lineup_keeps_ready_vulkan_over_installable_rocm() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.ready_alternative = true;
        state.mixed_gpu = true;
        state.gguf = Some(GgufSetup {
            bge_cached: true,
            vulkan: Some("installed"),
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.chat.gpu.model = None;
    config.chat.preferred_device = u_forge_core::ChatDevice::Auto;
    let catalog = f.catalog().await;
    assert_eq!(
        ChatProfiles::acquisition_target(&catalog, &config)
            .unwrap()
            .backend(),
        "hrx"
    );
    config.models.chat_lineup =
        u_forge_core::config::ChatLineup::try_from(vec!["Ready-GGUF".into()]).unwrap();
    assert_ready_vulkan(&f, &catalog, &config);
    let inventory = f.demand().reconcile(&config).await.unwrap();
    assert!(
        !inventory.changed && inventory.issues.is_empty(),
        "{:?}",
        inventory.issues
    );
    assert!(f.paths().is_empty());
    assert_ready_vulkan(&f, &inventory.catalog, &config);
}

fn assert_ready_vulkan(f: &Fixture, catalog: &LemonadeServerCatalog, config: &AppConfig) {
    let profiles = ChatProfiles::from_catalog(catalog, config);
    let ready = profiles
        .resolve(config.chat.mode(), &config.chat)
        .profile
        .unwrap();
    assert_eq!(ready.model, "Ready-GGUF");
    assert_eq!(ready.backend(), "vulkan");
    assert_eq!(profiles.configured_target(), Some(ready));
    assert_eq!(profiles.preview(&config.chat).profile, Some(ready));
    let activation = prepare_lemonade_chat(f.connection.clone(), catalog, config);
    assert_eq!(activation.profile.as_ref(), Some(ready));
    assert!(activation.acquiring.is_none() && activation.provider.is_some());
}

#[tokio::test]
async fn recommended_lineup_rechecks_runnable_winner_after_install() {
    for (pinned, replaced) in [(false, false), (true, false), (false, true)] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        {
            let mut state = f.state.lock();
            state.backend = "installed";
            state.replace_on_install = replaced;
            state.ready_alternative = true;
            state.gguf = Some(GgufSetup {
                bge_cached: true,
                vulkan: Some("installable"),
            });
        }
        let dir = tempfile::tempdir().unwrap();
        let mut config = chat_only_config(dir.path());
        config.chat.gpu.model = pinned.then(|| CPU_CHAT.to_owned());
        config.chat.preferred_device = u_forge_core::ChatDevice::Auto;
        config.models.llm_model_preferences = vec![CPU_CHAT.into()];
        config.models.chat_lineup =
            u_forge_core::config::ChatLineup::try_from(vec!["Ready-GGUF".into()]).unwrap();
        let catalog = f.catalog().await;
        let target = ChatProfiles::acquisition_target(&catalog, &config).unwrap();
        assert_eq!(target.model, CPU_CHAT);
        assert_eq!(target.backend(), "vulkan");
        let inventory = f.demand().reconcile(&config).await.unwrap();
        if replaced {
            assert!(
                inventory
                    .issues
                    .iter()
                    .any(|issue| issue.contains("registration changed")),
                "{:?}",
                inventory.issues
            );
            assert_eq!(f.paths(), ["/v1/install"]);
            continue;
        }
        assert!(
            inventory.changed && inventory.issues.is_empty(),
            "{:?}",
            inventory.issues
        );
        if pinned {
            assert_eq!(f.paths(), ["/v1/install", "/v1/pull"]);
            assert_eq!(
                prepare_lemonade_chat(f.connection.clone(), &inventory.catalog, &config)
                    .profile
                    .as_ref(),
                Some(&target)
            );
        } else {
            assert_eq!(f.paths(), ["/v1/install"]);
            assert_ready_vulkan(&f, &inventory.catalog, &config);
        }
    }
}

#[tokio::test]
async fn prefer_ready_matches_cold_picker_and_managed_demand_without_install_or_pull() {
    use u_forge_core::{ChatDevice, config::AutoChat};
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.ready_alternative = true;
        state.gguf = Some(GgufSetup {
            bge_cached: true,
            vulkan: Some("installable"),
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.chat.gpu.model = None;
    config.chat.preferred_device = ChatDevice::Auto;
    config.models.llm_model_preferences = vec![CPU_CHAT.into()];
    let catalog = f.catalog().await;
    let cold = prepare_lemonade_chat(f.connection.clone(), &catalog, &config);
    let recommended = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(
        recommended.preview(&config.chat).profile,
        cold.acquiring.as_ref()
    );
    assert_eq!(cold.acquiring.unwrap().model, CPU_CHAT);
    assert!(cold.provider.is_none());

    // The favorite is ready only on CPU. It cannot promote a Vulkan
    // install, and losing it must restore the ordinary acquisition plan.
    config.models.chat_lineup =
        u_forge_core::config::ChatLineup::try_from(vec!["Ready-GGUF".into()]).unwrap();
    assert_eq!(
        ChatProfiles::acquisition_target(&catalog, &config)
            .unwrap()
            .model,
        CPU_CHAT
    );
    config.workload.auto_chat = AutoChat::PreferReady;
    let preview = ChatProfiles::from_catalog(&catalog, &config);
    let ready = preview.preview(&config.chat).profile.unwrap();
    assert_eq!(ready.model, "Ready-GGUF");
    assert_eq!(ready.backend(), "cpu");
    let initial = prepare_lemonade_chat(f.connection.clone(), &catalog, &config);
    assert_eq!(initial.profile.as_ref(), Some(ready));
    assert!(initial.acquiring.is_none());
    let result = f.demand().reconcile(&config).await.unwrap();
    assert!(
        !result.changed && result.issues.is_empty(),
        "{:?}",
        result.issues
    );
    assert!(f.paths().is_empty());
    let activated = prepare_lemonade_chat(f.connection.clone(), &result.catalog, &config);
    assert_eq!(activated.provider.unwrap().model, ready.model);

    config.workload.auto_chat = AutoChat::ReadyOnly;
    let warm = f.demand().reconcile(&config).await.unwrap();
    assert!(!warm.changed && warm.issues.is_empty());
    let activated = prepare_lemonade_chat(f.connection.clone(), &warm.catalog, &config);
    assert_eq!(activated.profile.as_ref(), Some(ready));
    assert!(activated.acquiring.is_none());

    f.state.lock().ready_alternative = false;
    let cold = f.demand().reconcile(&config).await.unwrap();
    assert!(!cold.changed && cold.issues.is_empty());
    let preview = ChatProfiles::from_catalog(&cold.catalog, &config);
    assert!(preview.preview(&config.chat).profile.is_none());
    let chat = prepare_lemonade_chat(f.connection.clone(), &cold.catalog, &config);
    assert!(chat.provider.is_none() && chat.acquiring.is_none() && chat.models.is_empty());
    assert!(
        chat.unavailable
            .contains(preview.preview(&config.chat).reason)
    );
    assert!(chat.unavailable.contains("Ready only"));
    assert!(f.paths().is_empty());

    config.workload.auto_chat = AutoChat::PreferReady;
    let acquired = f.demand().reconcile(&config).await.unwrap();
    assert!(acquired.changed, "{:?}", acquired.issues);
    assert_eq!(f.paths(), ["/v1/install", "/v1/pull"]);
    assert_eq!(
        prepare_lemonade_chat(f.connection.clone(), &acquired.catalog, &config)
            .provider
            .unwrap()
            .model,
        CPU_CHAT
    );
}

#[gpui::test]
fn portable_rejected_projector_stays_blocked_on_ordinary_demand(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    use u_forge_core::config::AutoChat;

    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.storage.db_path = dir.path().join("world.db");
    config.chat.gpu.model = None;
    config.chat.preferred_device = u_forge_core::ChatDevice::Auto;
    config.workload.auto_chat = AutoChat::ReadyOnly;
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let f = rt.block_on(Fixture::new(LemonadeOwnership::Embedded));
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.gguf = Some(GgufSetup {
            bge_cached: true,
            vulkan: None,
        });
    }
    let view = cx.new(|cx| {
        AppView::new_profiled(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
            graph.clone(),
            graph.get_schema_manager(),
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            Arc::new(config.clone()),
            rt,
            StartupTimeline::default(),
            Some(f.connection.clone()),
            cx,
        )
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        let reviewed = view.state.lemonade_catalog.as_mut().unwrap();
        config.workload.auto_chat = AutoChat::Recommended;
        config.chat.logical_model = Some(
            reviewed
                .logical_id_for(Capability::TextGeneration, CPU_CHAT)
                .unwrap(),
        );
        reviewed
            .models
            .iter_mut()
            .find(|m| m.id == CPU_CHAT)
            .unwrap()
            .checkpoints
            .insert("projector".into(), "reviewed".into());
        let review = AcquisitionReview::capture(reviewed, &config);
        view.saved_config = Some(config);
        view.request_live_profile(review, cx);
        view.advance_live_profile(cx);
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(!view.profile_pending);
        assert!(
            view.acquisition_issues
                .iter()
                .any(|issue| issue.contains("Chat download")),
            "{:?}",
            view.acquisition_issues
        );
        assert!(f.paths().is_empty(), "{:?}", f.paths());
        assert!(view.check_demand(None, cx));
    });
    cx.run_until_parked();
    assert!(f.paths().is_empty(), "{:?}", f.paths());
    view.read_with(cx, |view, _| {
        assert!(
            view.acquisition_issues
                .iter()
                .any(|issue| issue.contains("Chat download"))
        );
    });
}

#[tokio::test]
async fn portable_management_rejects_changed_artifact_but_not_expired_preview() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.gguf = Some(GgufSetup {
            bge_cached: true,
            vulkan: None,
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.chat.gpu.model = None;
    config.chat.preferred_device = u_forge_core::ChatDevice::Auto;
    let mut reviewed = f.catalog().await;
    config.chat.logical_model = Some(
        reviewed
            .logical_id_for(Capability::TextGeneration, CPU_CHAT)
            .unwrap(),
    );
    let mut confirmed = f.demand();
    confirmed.reviewed = Some(Arc::new(AcquisitionReview::capture(&reviewed, &config)));
    let mut different = reviewed.clone();
    different
        .models
        .iter_mut()
        .find(|m| m.id == CPU_CHAT)
        .unwrap()
        .checkpoints
        .insert("projector".into(), "different".into());
    let mut stale = f.demand();
    stale.reviewed = Some(Arc::new(AcquisitionReview::capture(&different, &config)));
    // The old preview expires during drain, not the concrete approval.
    reviewed.topology_observation.expire_for_test();
    assert!(reviewed.topology_observation.is_stale());
    assert!(ChatProfiles::acquisition_target(&reviewed, &config).is_none());
    let refused = stale.reconcile(&config).await.unwrap();
    assert!(!refused.issues.is_empty() && f.paths().is_empty());
    let ready = confirmed.reconcile(&config).await.unwrap();
    assert!(ready.changed, "{:?}", ready.issues);
    assert_eq!(f.paths(), ["/v1/pull"]);
    assert_eq!(
        prepare_lemonade_chat(f.connection.clone(), &ready.catalog, &config)
            .profile
            .unwrap()
            .model,
        CPU_CHAT
    );
}

#[tokio::test]
async fn automatic_and_explicit_cpu_chat_share_a_single_pull_without_saving_a_pin() {
    use u_forge_core::ChatDevice;
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.gguf = Some(GgufSetup {
            bge_cached: true,
            vulkan: None,
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.chat.gpu.model = None;
    config.chat.preferred_device = ChatDevice::Auto;
    let before = f.catalog().await;
    assert!(
        prepare_lemonade_chat(f.connection.clone(), &before, &config)
            .provider
            .is_none()
    );
    let manual = async {
        let mut exact = config.clone();
        exact.chat.preferred_device = ChatDevice::Cpu;
        exact.chat.cpu.model = Some(CPU_CHAT.into());
        f.session()
            .await
            .unwrap()
            .prepare_chat(
                &SetupChatTarget {
                    id: CPU_CHAT.into(),
                    artifacts: Default::default(),
                    origin: Default::default(),
                    recipe: "llamacpp".into(),
                    checkpoint: "gemma:Q4_K_M".into(),
                },
                &ChatDevice::Cpu,
                &exact,
            )
            .await
            .unwrap()
    };
    let (a, b, manual) =
        tokio::join!(biased; f.demand().reconcile(&config),f.demand().reconcile(&config),manual);
    let inventory = a.unwrap();
    assert!(inventory.changed, "{:?}", inventory.issues);
    assert!(!b.unwrap().changed && !manual);
    assert_eq!(f.paths(), ["/v1/pull"]);
    assert_eq!(
        prepare_lemonade_chat(f.connection.clone(), &inventory.catalog, &config)
            .provider
            .unwrap()
            .model,
        CPU_CHAT
    );
    assert!(config.chat.cpu.model.is_none());
    f.state.lock().downloaded = false;
    config.chat.cpu.model = Some("unknown-pin".into());
    config.chat.preferred_device = ChatDevice::Cpu;
    let missing = f.demand().reconcile(&config).await.unwrap();
    assert!(!missing.issues.is_empty());
    assert_eq!(
        f.paths(),
        ["/v1/pull"],
        "an unavailable pin must not pull a substitute"
    );

    // Ready only must not suppress a subsequent explicit or legacy choice.
    config.workload.auto_chat = u_forge_core::config::AutoChat::ReadyOnly;
    for device in [ChatDevice::Cpu, ChatDevice::Auto] {
        f.state.lock().downloaded = false;
        config.chat.preferred_device = device;
        config.chat.active_device_config_mut().model = Some(CPU_CHAT.into());
        let inventory = f.demand().reconcile(&config).await.unwrap();
        assert!(
            inventory.changed && inventory.issues.is_empty(),
            "{:?}",
            inventory.issues
        );
        let activated = prepare_lemonade_chat(f.connection.clone(), &inventory.catalog, &config);
        assert_eq!(activated.provider.unwrap().model, CPU_CHAT);
    }
    assert_eq!(f.paths(), ["/v1/pull"; 3]);
}

#[tokio::test]
async fn cloud_metadata_and_supersession_under_lock_prevent_mutation() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().retrieval = Some(Retrieval {
        routed: true,
        ..Default::default()
    });
    let mut config = AppConfig::default();
    config.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu;
    config.embedding.standard.npu_enabled = false;
    let result = f.demand().reconcile(&config).await.unwrap();
    assert!(!result.issues.is_empty());
    assert!(f.paths().is_empty());
    f.state.lock().retrieval = Some(Retrieval::default());
    let lock = f.lock.lock().await;
    let demand = f.demand();
    let token = demand.cancellation.clone();
    let switch = async {
        token.supersede();
        drop(lock);
    };
    let (result, ()) = tokio::join!(biased; demand.reconcile(&config),switch);
    assert!(result.is_err());
    assert!(f.paths().is_empty());
}

#[tokio::test]
async fn recover_running_job_then_replace_only_evicted_weights() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    let id = format!("model:{MODEL}");
    {
        let mut s = f.state.lock();
        s.backend = "installed";
        s.job = Some(json!({"id":id,"status":"downloading","running":true}));
    }
    let mut session = f.session().await.unwrap();
    let recover = session.prepare_job(&id, false);
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let mut s = f.state.lock();
        s.downloaded = true;
        s.job = Some(json!({"id":id,"status":"completed","running":false}));
    };
    assert!(!tokio::join!(recover, finish).0.unwrap());
    assert!(session.catalog.models[0].downloaded);
    drop(session);
    assert!(f.paths().is_empty());
    f.state.lock().downloaded = false;
    let (one, two) = tokio::join!(f.provision(), f.provision());
    assert_ne!(one.unwrap(), two.unwrap());
    assert_eq!(f.paths(), ["/v1/downloads/control", "/v1/pull"]);
}

#[tokio::test]
async fn recheck_install_and_pull_only_when_still_missing() {
    for cached in [false, true] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        let err = f
            .session()
            .await
            .unwrap()
            .ensure_backend("gufo", &["rocm".into()], false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Account cannot open GPU devices"));
        assert!(f.paths().is_empty());
        {
            let mut s = f.state.lock();
            s.backend = "installable";
            s.cached_after_install = cached;
        }
        // Merely rediscovering an installable engine must not enqueue anything.
        let snapshot = f.catalog().await;
        assert_eq!(snapshot.backends[0].state, "installable");
        assert!(f.paths().is_empty());
        let (a, b) = tokio::join!(f.provision(), f.provision());
        assert_eq!(
            usize::from(a.unwrap()) + usize::from(b.unwrap()),
            usize::from(!cached)
        );
        assert_eq!(
            f.paths(),
            if cached {
                vec!["/v1/install"]
            } else {
                vec!["/v1/install", "/v1/pull"]
            }
        );
    }
}

fn startup_lists_gufo(catalog: &LemonadeServerCatalog) -> bool {
    let config = AppConfig::default();
    u_forge_core::lemonade::ModelSelector::new(catalog, &config.models, &config.embedding)
        .select_all_llm_models()
        .iter()
        .any(|model| model.model_id == MODEL)
}

#[tokio::test]
async fn optional_backend_update_does_not_install_or_block_chat_provisioning() {
    use u_forge_core::{
        ChatDevice,
        lemonade::chat_selection::{ChatPhase, recommend_chat},
    };

    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().backend = "update_available";
    let snapshot = f.catalog().await;
    assert_eq!(
        recommend_chat(&snapshot, ChatPhase::Setup, &ChatDevice::Auto, None).model,
        Some(MODEL)
    );
    assert!(f.paths().is_empty());

    // A user can download missing weights without updating the engine.
    assert!(f.provision().await.unwrap());
    let snapshot = f.catalog().await;
    assert_eq!(
        recommend_chat(&snapshot, ChatPhase::Activation, &ChatDevice::Auto, None).model,
        Some(MODEL)
    );
    assert!(startup_lists_gufo(&snapshot));
    assert!(!f.provision().await.unwrap());
    assert_eq!(f.paths(), ["/v1/pull"]);
}

fn chat_only_config(dir: &std::path::Path) -> AppConfig {
    let path = dir.join("u-forge.toml");
    std::fs::write(
        &path,
        r#"
[lemonade]
hardware_profile_initialized = true
[embedding]
high_quality_embedding = false
[embedding.standard]
npu_enabled = false
llamacpp_device = "disabled"
[embedding.high_quality]
llamacpp_device = "disabled"
[reranking]
llamacpp_device = "disabled"
[chat.gpu]
model = "Qwen4-35B-A3B-Gufo"
"#,
    )
    .unwrap();
    AppConfig::load(&path).unwrap()
}

fn target() -> SetupChatTarget {
    SetupChatTarget {
        id: MODEL.into(),
        artifacts: Default::default(),
        origin: Default::default(),
        recipe: "gufo".into(),
        checkpoint: "expected".into(),
    }
}

fn chat_setup_request(high_quality_embedding: bool) -> SetupRequested {
    SetupRequested {
        chat_model: target(),
        chat_pin: Some(MODEL.into()),
        high_quality_embedding,
        preferred_device: u_forge_core::ChatDevice::Gpu,
        reasoning_control: Default::default(),
        confirmed_external: false,
    }
}

#[tokio::test]
async fn setup_still_requires_backend_discovery() {
    let server = crate::startup_tests::FakeLemonade::configured();
    server.respond(
        "/v1/models",
        Some(json!({"data":[{
            "id":MODEL, "recipe":"gufo", "checkpoint":"expected",
            "labels":["chat"], "downloaded":false
        }]})),
    );
    server.respond("/v1/system-info", None);
    let error = provision_lemonade(
        server.connection_with_ownership(LemonadeOwnership::Embedded),
        AppConfig::default(),
        chat_setup_request(false),
        tokio::sync::broadcast::channel(16).0,
        Default::default(),
    )
    .await
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Cannot verify backend prerequisites"),
        "{error}"
    );
    assert!(server.pulls().is_empty());
    assert_eq!(server.request_count("/v1/install"), 0);
}

#[tokio::test]
async fn manual_setup_never_pulls_a_replacement_checkpoint() {
    use u_forge_core::routing_policy::ManualRoutingPreference::Performance;
    for during_install in [false, true] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        f.state.lock().backend = "installable";
        let dir = tempfile::tempdir().unwrap();
        let mut config = chat_only_config(dir.path());
        config.chat.routing_preference = Some(Performance);
        config.chat.gpu.model = Some(MODEL.into());
        let catalog = f.catalog().await;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        let request = panel.setup_request().unwrap();
        assert_eq!(request.chat_model, target());
        if during_install {
            f.state.lock().replace_on_install = true;
        } else {
            f.state.lock().checkpoint = "substitute";
        }
        let error = provision_lemonade(
            f.connection.clone(),
            config,
            request,
            tokio::sync::broadcast::channel(16).0,
            f.lock.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("registration changed"),
            "{error}"
        );
        if during_install {
            assert_eq!(f.paths(), ["/v1/install"]);
        } else {
            assert!(f.paths().is_empty());
        }
    }
}

#[tokio::test]
async fn setup_downloads_cpu_chat_and_provisions_only_eligible_gpu_reranking() {
    use u_forge_core::{
        ChatDevice, LlamaCppDevice, routing_policy::ManualRoutingPreference::Performance,
    };
    for (bge_cached, vulkan) in [
        (true, None),
        (false, None),
        (true, Some("action_required")),
        (true, Some("installable")),
    ] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        {
            let mut state = f.state.lock();
            state.backend = "installed";
            state.gguf = Some(GgufSetup { bge_cached, vulkan });
        }
        let dir = tempfile::tempdir().unwrap();
        let original = chat_only_config(dir.path());
        let mut config = original.clone();
        config.chat.routing_preference = Some(Performance);

        config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
        original.persist_settings(&config).unwrap();

        let catalog = f.catalog().await;
        let mut draft = config.clone();
        draft.chat.preferred_device = ChatDevice::Cpu;
        draft.chat.cpu.model = Some(CPU_CHAT.into());
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &draft);
        assert!(!panel.is_complete());
        let request = panel.setup_request().unwrap();
        let path = config
            .persist_lemonade_setup(
                request.high_quality_embedding,
                request.preferred_device.clone(),
                request.chat_pin.as_deref(),
                request.reasoning_control,
            )
            .unwrap();
        let (refreshed, _, message) = provision_lemonade(
            f.connection.clone(),
            AppConfig::load(&path).unwrap(),
            request,
            tokio::sync::broadcast::channel(16).0,
            f.lock.clone(),
        )
        .await
        .unwrap();
        panel.refresh_catalog(&refreshed);
        assert!(panel.is_complete());
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.cpu.model.as_deref(), Some(CPU_CHAT));
        assert_eq!(saved.reranking.llamacpp_device, LlamaCppDevice::Gpu);
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        let plan = RetrievalPlan::for_startup(&refreshed, &saved, &graph).unwrap();
        if vulkan == Some("installable") {
            assert_eq!(f.paths(), ["/v1/install", "/v1/pull"]);
            assert_eq!(plan.rerank.unwrap().backend.as_deref(), Some("vulkan"));
        } else {
            assert_eq!(f.paths(), ["/v1/pull"]);
            assert!(message.contains("GPU reranking unavailable"));
            assert_eq!(plan.rerank.unwrap_err(), Skip::NoProfile);
        }
        if bge_cached && vulkan.is_none() {
            // A later Recheck can make the GPU provisionable. The installed
            // CPU backend still cannot satisfy that requirement.
            f.state.lock().gguf = Some(GgufSetup {
                bge_cached,
                vulkan: Some("installable"),
            });
            panel.refresh_catalog(&f.catalog().await);
            assert!(!panel.is_complete());
        }
    }
}

#[tokio::test]
async fn setup_provisions_chat_with_all_embedding_lanes_disabled() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().backend = "update_available";
    let dir = tempfile::tempdir().unwrap();
    let config = chat_only_config(dir.path());
    let mut gpu_only = config.clone();
    gpu_only.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Gpu;
    let acquired = f.demand().reconcile(&gpu_only).await.unwrap();
    assert!(acquired.changed);
    assert_eq!(
        f.paths(),
        ["/v1/pull"],
        "GPU-only must not auto-install the CPU baseline"
    );
    assert_eq!(f.state.lock().posts[0].1["model_name"], MODEL);

    let (events, _) = tokio::sync::broadcast::channel(16);
    let (catalog, downloads, _) = provision_lemonade(
        f.connection.clone(),
        config.clone(),
        chat_setup_request(false),
        events.clone(),
        f.lock.clone(),
    )
    .await
    .unwrap();

    assert!(startup_lists_gufo(&catalog));
    assert_eq!(downloads, json!([]));
    // Metadata refresh rebuilds this panel and uses is_complete to reopen Setup.
    let refreshed = f.catalog().await;
    let panel = SetupPanel::new(LemonadeOwnership::Embedded, &refreshed, &config);
    assert!(panel.is_complete(), "chat-only Setup should stay complete");

    // The metadata refresh after Setup must not pull the default CPU embedding either.
    assert!(!f.demand().reconcile(&config).await.unwrap().changed);
    assert_eq!(f.paths(), ["/v1/pull"]);
}

#[tokio::test]
async fn setup_rejects_requested_hq_without_an_embedding_lane() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().backend = "installable";
    let dir = tempfile::tempdir().unwrap();

    let error = provision_lemonade(
        f.connection.clone(),
        chat_only_config(dir.path()),
        chat_setup_request(true),
        tokio::sync::broadcast::channel(16).0,
        f.lock.clone(),
    )
    .await
    .expect_err("an explicit HQ request without an eligible lane should fail");

    assert!(
        error
            .to_string()
            .contains("high-quality embedding device is disabled")
    );

    assert!(f.paths().is_empty());
}

async fn assert_invalid_hq_request(
    ready_role: SetupRole,
    configure: impl FnOnce(&mut AppConfig),
    expected: &str,
) {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.ready_embeddings = vec![ready_role];
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    configure(&mut config);

    let result = provision_lemonade(
        f.connection.clone(),
        config,
        chat_setup_request(true),
        tokio::sync::broadcast::channel(16).0,
        f.lock.clone(),
    )
    .await;

    let error = result.expect_err("invalid HQ request was accepted");
    assert!(error.to_string().contains(expected), "{error:#}");

    assert!(f.paths().is_empty());
}

#[tokio::test]
async fn setup_rejects_requested_hq_when_its_device_is_disabled() {
    assert_invalid_hq_request(
        SetupRole::StandardEmbedding,
        |config| config.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu,
        "high-quality embedding device is disabled",
    )
    .await;
}

#[tokio::test]
async fn setup_rejects_requested_hq_without_standard_even_when_hq_is_ready() {
    assert_invalid_hq_request(
        SetupRole::HighQualityEmbedding,
        |config| config.embedding.high_quality.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu,
        "requires a standard embedding lane",
    )
    .await;
}

#[tokio::test]
async fn setup_accepts_requested_hq_with_standard_npu_only() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installed";
        state.ready_embeddings = vec![SetupRole::NpuEmbedding, SetupRole::HighQualityEmbedding];
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = chat_only_config(dir.path());
    config.embedding.standard.npu_enabled = true;
    config.embedding.high_quality.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu;

    provision_lemonade(
        f.connection.clone(),
        config,
        chat_setup_request(true),
        tokio::sync::broadcast::channel(16).0,
        f.lock.clone(),
    )
    .await
    .unwrap();

    assert_eq!(f.paths(), ["/v1/pull"]);
}

#[tokio::test]
async fn required_backend_update_blocks_activation_until_explicitly_provisioned() {
    use u_forge_core::{
        ChatDevice,
        lemonade::chat_selection::{ChatPhase, recommend_chat},
    };

    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut s = f.state.lock();
        s.backend = "update_required";
        s.downloaded = true;
        s.cached_after_install = true;
        s.state_after_install = "update_available";
    }
    let snapshot = f.catalog().await;
    assert_eq!(
        recommend_chat(&snapshot, ChatPhase::Setup, &ChatDevice::Auto, None).model,
        Some(MODEL)
    );
    assert!(!startup_lists_gufo(&snapshot));
    assert!(f.paths().is_empty());

    assert!(!f.provision().await.unwrap());
    let snapshot = f.catalog().await;
    assert!(startup_lists_gufo(&snapshot));
    assert_eq!(f.paths(), ["/v1/install"]);
}

#[tokio::test]
async fn cpu_or_npu_picker_never_installs_or_pulls_gufo() {
    use u_forge_core::ChatDevice;
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    f.state.lock().backend = "installable";
    let mut session = f.session().await.unwrap();
    for device in [ChatDevice::Cpu, ChatDevice::Npu] {
        let error = session
            .prepare_chat(&target(), &device, &{
                let mut config = AppConfig::default();
                config.chat.gpu.model = Some(MODEL.into());
                config
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cannot run"));
    }
    assert!(f.paths().is_empty());
}

#[tokio::test]
async fn gufo_does_not_install_or_pull_without_xdna_hardware() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut state = f.state.lock();
        state.backend = "installable";
        state.xdna_available = false;
    }
    assert!(
        f.provision()
            .await
            .unwrap_err()
            .to_string()
            .contains("not a supported chat model")
    );
    assert!(f.paths().is_empty());
}

#[tokio::test]
async fn installing_guest_exposes_model_without_implicitly_pulling_it() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    {
        let mut s = f.state.lock();
        s.hide_guest = true;
        s.backend = "installable";
    }
    let mut session = f.session().await.unwrap();
    assert!(session.catalog.models.is_empty());
    session
        .ensure_backend("gufo", &["rocm".into()], false)
        .await
        .unwrap();
    assert_eq!(session.catalog.models[0].id, MODEL);
    assert!(!session.catalog.models[0].downloaded);
    assert_eq!(f.paths(), ["/v1/install"]);
    drop(session);
    // A separate user request after rediscovery may now download that model.
    assert!(f.provision().await.unwrap());
    assert!(!f.provision().await.unwrap());
    assert_eq!(f.paths(), ["/v1/install", "/v1/pull"]);
}

#[tokio::test]
async fn failed_or_cancelled_backend_never_starts_model_download() {
    for event in ["error", "cancelled"] {
        let f = Fixture::new(LemonadeOwnership::Embedded).await;
        {
            let mut s = f.state.lock();
            s.backend = "installable";
            s.install_event = event;
        }
        assert!(f.provision().await.is_err());
        assert_eq!(f.paths(), ["/v1/install"]);
        {
            let mut s = f.state.lock();
            s.job = Some(json!({"id":JOB,"status":"cancelled","running":true}));
            s.install_event = "complete";
        }
        assert!(f.provision().await.is_err());
        assert!(f.session().await.unwrap().retry(JOB).await.is_err());
        assert_eq!(f.paths(), ["/v1/install"]);
        f.state.lock().job.as_mut().unwrap()["running"] = false.into();
        f.session().await.unwrap().retry(JOB).await.unwrap();
        // A repeated retry observes the installed engine; a backend retry never pulls a model.
        f.session().await.unwrap().retry(JOB).await.unwrap();
        assert_eq!(
            f.paths(),
            ["/v1/install", "/v1/downloads/control", "/v1/install"]
        );
    }
}

#[tokio::test]
async fn retry_stopped_model_only_if_needed_and_backend_still_ready() {
    let f = Fixture::new(LemonadeOwnership::Embedded).await;
    let id = format!("model:{MODEL}");
    f.state.lock().job = Some(json!({"id":id,"status":"error","running":false}));
    assert!(f.session().await.unwrap().retry(&id).await.is_err());
    assert!(f.paths().is_empty());
    f.state.lock().backend = "installed";
    f.session().await.unwrap().retry(&id).await.unwrap();
    f.session().await.unwrap().retry(&id).await.unwrap();
    assert_eq!(f.paths(), ["/v1/downloads/control", "/v1/pull"]);
}

#[tokio::test]
async fn external_without_confirmation_starts_no_management_operation() {
    let f = Fixture::new(LemonadeOwnership::External).await;
    assert!(
        f.provision()
            .await
            .unwrap_err()
            .to_string()
            .contains("not confirmed")
    );
    assert!(f.paths().is_empty());
}
