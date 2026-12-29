use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use gpui::{AppContext, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;
use u_forge_core::{
    AppConfig, KnowledgeGraph, ObjectBuilder, SchemaDefinition, lemonade::LemonadeConnection,
};

use crate::{
    AppView, UiTheme,
    chat_history::ChatHistoryStore,
    startup::{
        LEMONADE_METADATA_READY_MESSAGE, StartupMilestone, StartupScenario, StartupTimeline,
        prepare_app,
    },
};

#[cfg(target_os = "linux")]
mod ctrl_c;

// Missing key: default fixture. None: fail the request with a 503.
#[derive(Default)]
struct Responses {
    pulls: Mutex<Vec<String>>,
    after_pull: Mutex<Option<serde_json::Value>>,
    bodies: Mutex<HashMap<&'static str, Option<String>>>,
    once: Mutex<HashMap<&'static str, Option<String>>>,
    turns: Mutex<Option<std::sync::mpsc::Sender<HeldTurn>>>,
}

pub(crate) struct HeldTurn {
    pub(crate) request: serde_json::Value,
    pub(crate) reply: std::sync::mpsc::Sender<String>,
}

pub(crate) struct FakeLemonade {
    base_url: String,
    stopping: Arc<AtomicBool>,
    responses: Arc<Responses>,
    max_in_flight: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    thread: Option<thread::JoinHandle<()>>,
}

pub(crate) fn tool_response(delta: serde_json::Value, finish: &str) -> String {
    use serde_json::{Value, json};
    let mut stream = String::new();
    for (delta, reason) in [(delta, Value::Null), (json!({}), json!(finish))] {
        let chunk = json!({"id":"chat", "object":"chat.completion.chunk", "created":0,
            "model":"Gemma-4-E4B-it-GGUF", "choices":[{"index":0, "delta":delta, "finish_reason":reason}]});
        stream.push_str(&format!("data: {chunk}\n\n"));
    }
    stream + "data: [DONE]\n\n"
}

impl FakeLemonade {
    pub(crate) fn fresh() -> Self {
        Self::start(false)
    }

    pub(crate) fn configured() -> Self {
        Self::start(true)
    }

    fn start(configured: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Responses::default());
        let server_responses = responses.clone();
        let server_stopping = stopping.clone();
        let server_max = max_in_flight.clone();
        let server_requests = requests.clone();
        let thread = thread::spawn(move || {
            let in_flight = Arc::new(AtomicUsize::new(0));
            while !server_stopping.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let in_flight = in_flight.clone();
                        let max_in_flight = server_max.clone();
                        let requests = server_requests.clone();
                        let responses = server_responses.clone();
                        thread::spawn(move || {
                            serve_request(
                                stream,
                                configured,
                                &responses,
                                &in_flight,
                                &max_in_flight,
                                &requests,
                            );
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            stopping,
            responses,
            max_in_flight,
            requests,
            thread: Some(thread),
        }
    }

    pub(crate) fn fail_models(&self, fail: bool) {
        if fail {
            self.respond("/v1/models", None);
        } else {
            self.responses.bodies.lock().remove("/v1/models");
        }
    }

    pub(crate) fn respond(&self, path: &'static str, body: Option<serde_json::Value>) {
        self.responses
            .bodies
            .lock()
            .insert(path, body.map(|v| v.to_string()));
    }

    pub(crate) fn respond_once(&self, path: &'static str, body: Option<serde_json::Value>) {
        self.responses
            .once
            .lock()
            .insert(path, body.map(|v| v.to_string()));
    }

    pub(crate) fn hold_turns(&self) -> std::sync::mpsc::Receiver<HeldTurn> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.responses.turns.lock() = Some(tx);
        rx
    }

    pub(crate) fn connection(&self) -> Arc<LemonadeConnection> {
        Arc::new(LemonadeConnection::external(&self.base_url).unwrap())
    }

    pub(crate) fn management_connection(&self) -> Arc<LemonadeConnection> {
        self.connection_with_ownership(u_forge_core::lemonade::LemonadeOwnership::External)
    }

    pub(crate) fn connection_with_ownership(
        &self,
        ownership: u_forge_core::lemonade::LemonadeOwnership,
    ) -> Arc<LemonadeConnection> {
        Arc::new(
            LemonadeConnection::with_credentials(
                &self.base_url,
                ownership,
                Some("fixture-inference".into()),
                Some("fixture-management".into()),
                Default::default(),
            )
            .unwrap(),
        )
    }

    pub(crate) fn complete_next_pull(&self, catalog: serde_json::Value) {
        *self.responses.after_pull.lock() = Some(catalog);
    }

    pub(crate) fn loaded_options(&self) -> serde_json::Value {
        let responses = self.responses.bodies.lock();
        let health: serde_json::Value =
            serde_json::from_str(responses["/v1/health"].as_deref().unwrap()).unwrap();
        health["all_models_loaded"][0]["recipe_options"].clone()
    }

    pub(crate) fn pulls(&self) -> Vec<String> {
        self.responses.pulls.lock().clone()
    }

    pub(crate) fn saw_any_request(&self) -> bool {
        !self.requests.lock().is_empty()
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::Acquire)
    }

    pub(crate) fn desktop(&self, path: &Path, cx: &mut TestAppContext) -> gpui::Entity<AppView> {
        self.desktop_with_ownership(
            path,
            u_forge_core::lemonade::LemonadeOwnership::External,
            cx,
        )
    }

    pub(crate) fn desktop_with_ownership(
        &self,
        path: &Path,
        ownership: u_forge_core::lemonade::LemonadeOwnership,
        cx: &mut TestAppContext,
    ) -> gpui::Entity<AppView> {
        use gpui::AppContext;
        let mut config = AppConfig::load(path).unwrap();
        config.storage.db_path = path.with_extension("db");
        let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let view = cx.new(|cx| {
            AppView::new_profiled(
                u_forge_graph_view::build_snapshot(&graph).unwrap(),
                graph.clone(),
                graph.get_schema_manager(),
                config.data.import_file.clone(),
                config.data.schema_dir.clone(),
                Arc::new(config),
                Arc::new(runtime),
                StartupTimeline::default(),
                Some(self.connection_with_ownership(ownership)),
                cx,
            )
        });
        cx.run_until_parked();
        view
    }

    pub(crate) fn request_count(&self, path: &str) -> usize {
        self.requests
            .lock()
            .iter()
            .filter(|request| request.as_str() == path)
            .count()
    }
}

impl Drop for FakeLemonade {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let address = self.base_url.trim_start_matches("http://");
        let address = address.trim_end_matches("/v1");
        let _ = TcpStream::connect(address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_request(
    mut stream: TcpStream,
    configured: bool,
    responses: &Responses,
    in_flight: &AtomicUsize,
    max_in_flight: &AtomicUsize,
    requests: &Mutex<Vec<String>>,
) {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut request = String::new();
    if reader.read_line(&mut request).unwrap_or(0) == 0 {
        return;
    }
    let mut length = 0;
    for header in reader.by_ref().lines().map_while(Result::ok) {
        if header.is_empty() {
            break;
        }
        if let Some((key, value)) = header.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut payload = vec![0; length];
    if reader.read_exact(&mut payload).is_err() {
        return;
    }
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default().to_string();
    requests.lock().push(path.clone());

    let active = in_flight.fetch_add(1, Ordering::AcqRel) + 1;
    max_in_flight.fetch_max(active, Ordering::AcqRel);
    thread::sleep(Duration::from_millis(15));
    let endpoint = path.split('?').next().unwrap();
    let turns = responses.turns.lock().clone();
    if endpoint == "/v1/chat/completions"
        && let Some(turns) = &turns
    {
        let (reply, rx) = std::sync::mpsc::channel();
        let request = serde_json::from_slice(&payload).unwrap();
        turns.send(HeldTurn { request, reply }).unwrap();
        let body = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        in_flight.fetch_sub(1, Ordering::AcqRel);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let override_response = responses
        .once
        .lock()
        .remove(endpoint)
        .or_else(|| responses.bodies.lock().get(endpoint).cloned());
    let (status, body) = if let Some(response) = override_response {
        match response {
            Some(body) => ("200 OK", body),
            None => ("503 Service Unavailable", "fixture discovery failed".into()),
        }
    } else if turns.is_some() && endpoint == "/v1/unload" {
        let request: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        responses.bodies.lock().remove("/v1/health");
        (
            "200 OK",
            serde_json::json!({"status":"success","model_name":request["model_name"]}).to_string(),
        )
    } else if (method == "POST" && endpoint == "/v1/load") || endpoint.starts_with("/v1/models/") {
        if turns.is_some() && endpoint == "/v1/load" {
            // Reflect the actual requested options for live runtime revalidation.
            let options: serde_json::Value = serde_json::from_slice(&payload).unwrap();
            let name = &options["model_name"];
            let mut bodies = responses.bodies.lock();
            let catalog = bodies
                .get("/v1/models")
                .and_then(Option::as_ref)
                .and_then(|body| serde_json::from_str::<serde_json::Value>(body).ok());
            let row = catalog
                .as_ref()
                .and_then(|data| data["data"].as_array())
                .and_then(|rows| rows.iter().find(|row| &row["id"] == name));
            let recipe = row
                .and_then(|row| row["recipe"].as_str())
                .unwrap_or("llamacpp");
            let device = match (recipe, options["llamacpp_backend"].as_str()) {
                ("flm", _) => "npu",
                (_, Some("cuda")) => "gpu",
                _ => "cpu",
            };
            bodies.insert(
                "/v1/health",
                Some(
                    serde_json::json!({
                        "status":"ok", "all_models_loaded":[{
                            "model_name":name, "checkpoint":row.map_or(name, |r| &r["checkpoint"]), "recipe":recipe,
                            "type":"llm", "device":device, "recipe_options":options
                        }]
                    })
                    .to_string(),
                ),
            );
        }
        let catalog = responses
            .bodies
            .lock()
            .get("/v1/models")
            .cloned()
            .unwrap_or_else(|| Some(response_body(configured, "GET", "/v1/models")));
        if let Some(name) = endpoint.strip_prefix("/v1/models/") {
            let name = name
                .strip_prefix("user.")
                .unwrap_or(name)
                .replace("%2F", "/");
            let catalog: serde_json::Value = catalog
                .and_then(|body| serde_json::from_str(&body).ok())
                .unwrap_or_default();
            match catalog["data"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["id"] == name))
            {
                Some(row) => ("200 OK", row.to_string()),
                None => ("404 Not Found", "{}".into()),
            }
        } else {
            load_response(&payload, catalog.as_deref(), responses)
        }
    } else if method == "POST" && endpoint == "/v1/rerank" {
        // A generic `{}` success cannot settle the admitted rerank exchange.
        let request: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        let documents = request["documents"].as_array().unwrap();
        let limit = request["top_n"].as_u64().unwrap_or(documents.len() as u64);
        let results: Vec<_> = documents
            .iter()
            .enumerate()
            .take(limit as usize)
            .map(|(index, _)| serde_json::json!({"index":index,"relevance_score":0.9}))
            .collect();
        ("200 OK", serde_json::json!({"results":results}).to_string())
    } else if method == "POST" && path == "/v1/pull" {
        let request: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        responses
            .pulls
            .lock()
            .push(request["model_name"].as_str().unwrap().to_owned());
        if let Some(catalog) = responses.after_pull.lock().take() {
            responses
                .bodies
                .lock()
                .insert("/v1/models", Some(catalog.to_string()));
            (
                "200 OK",
                "event: progress\ndata: {\"percent\":37}\n\nevent: complete\ndata: {}\n\n".into(),
            )
        } else {
            (
                "503 Service Unavailable",
                "fixture model download failed".into(),
            )
        }
    } else {
        ("200 OK", response_body(configured, method, &path))
    };
    in_flight.fetch_sub(1, Ordering::AcqRel);
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let _ = stream.write_all(response.as_bytes());
}

// A completed load must identify the exact registration the client selected.
fn load_response(
    payload: &[u8],
    catalog: Option<&str>,
    responses: &Responses,
) -> (&'static str, String) {
    use serde_json::{Value, json};
    let request: Value = serde_json::from_slice(payload).unwrap();
    let name = request["model_name"].as_str().unwrap();
    let catalog: Value = catalog
        .map(|body| serde_json::from_str(body).unwrap())
        .unwrap_or_default();
    if let Some(row) = catalog["data"].as_array().and_then(|rows| {
        rows.iter()
            .find(|row| row["id"] == name && row["downloaded"] == true)
    }) {
        if matches!(row["labels"][0].as_str(), Some("embeddings" | "reranking")) {
            let device = match request["llamacpp_backend"].as_str() {
                Some("cpu") => "cpu",
                Some("vulkan" | "cuda" | "rocm") => "gpu",
                _ if row["recipe"] == "flm" => "npu",
                _ => "unknown",
            };
            let health = json!({"status":"ok","max_models":{"embedding":2},"all_models_loaded":[{
                "model_name":name, "recipe":row["recipe"], "checkpoint":row["checkpoint"],
                "type":if row["labels"][0] == "embeddings" {"embedding"} else {"reranking"},
                "device":device,"recipe_options":request
            }]});
            responses
                .bodies
                .lock()
                .insert("/v1/health", Some(health.to_string()));
        }
        return (
            "200 OK",
            json!({
                "status": "success", "model_name": row["id"],
                "recipe": row["recipe"], "checkpoint": row["checkpoint"]
            })
            .to_string(),
        );
    }
    (
        "404 Not Found",
        json!({"error": {
            "message": format!("Model '{name}' was not found."), "param": "model",
            "type": "model_not_found", "code": "model_not_found", "requested_model": name
        }})
        .to_string(),
    )
}

fn response_body(configured: bool, method: &str, path: &str) -> String {
    if method == "POST" && path.ends_with("/embeddings") {
        return serde_json::json!({
            "object": "list",
            "data": [{
                "object": "embedding",
                "embedding": vec![0.0_f32; 768],
                "index": 0
            }],
            "model": "test-embedding",
            "usage": {"prompt_tokens": 1, "total_tokens": 1}
        })
        .to_string();
    }
    if path.ends_with("/downloads") {
        return serde_json::json!({"downloads": []}).to_string();
    }
    if path.contains("/models") {
        let models = if configured {
            configured_models()
        } else {
            Vec::new()
        };
        return serde_json::json!({"data": models}).to_string();
    }
    if path.ends_with("/system-info") {
        let recipes = if configured {
            serde_json::json!({
                "llamacpp": {
                    "backends": {
                        "cpu": {
                            "state": "installed",
                            "devices": ["cpu"],
                            "version": "test"
                        }
                    }
                }
            })
        } else {
            serde_json::json!({})
        };
        return serde_json::json!({
            "Processor": "test cpu",
            "devices": {"cpu": {"available": true, "family": "x86_64"}},
            "Physical Memory": "16 GB",
            "recipes": recipes
        })
        .to_string();
    }
    if path.ends_with("/health") {
        let loaded = if configured {
            [
                "ggml-org/embeddinggemma-300M-GGUF",
                "bge-reranker-v2-m3-GGUF",
                "Gemma-4-E4B-it-GGUF",
            ]
            .into_iter()
            .map(|name| {
                serde_json::json!({
                    "model_name": name,
                    "recipe": "llamacpp",
                    "device": "cpu",
                    "type": if name.contains("embedding") { "embedding" } else { "llm" }
                })
            })
            .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        return serde_json::json!({
            "version": "test",
            "status": "ok",
            "all_models_loaded": loaded,
            "max_models": {"embedding": 2}
        })
        .to_string();
    }
    serde_json::json!({}).to_string()
}

pub(crate) fn configured_models() -> Vec<serde_json::Value> {
    vec![
        model(
            "ggml-org/embeddinggemma-300M-GGUF",
            "llamacpp",
            &["embeddings"],
            "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
        ),
        model(
            "bge-reranker-v2-m3-GGUF",
            "llamacpp",
            &["reranking"],
            "bge-reranker-v2-m3-GGUF",
        ),
        model(
            "Gemma-4-E4B-it-GGUF",
            "llamacpp",
            &["chat", "tool-calling"],
            "Gemma-4-E4B-it-GGUF",
        ),
        serde_json::json!({
            "id": "Qwen3-Embedding-4B-GGUF",
            "checkpoint": "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf",
            "recipe": "llamacpp",
            "labels": ["embeddings"],
            "downloaded": false
        }),
    ]
}

fn model(id: &str, recipe: &str, labels: &[&str], checkpoint: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "recipe": recipe,
        "labels": labels,
        "downloaded": true,
        "checkpoint": checkpoint,
        "recipe_options": {"llamacpp_backend": "cpu"}
    })
}

fn load_test_config(root: &Path, configured: bool, timeline: &StartupTimeline) -> Arc<AppConfig> {
    let source_path = root.join("config.toml");
    if configured && !source_path.exists() {
        std::fs::write(
            &source_path,
            format!(
                // Match the CPU-only catalog. Legacy embedding flags default to a GPU lane.
                "[storage]\ndb_path = {:?}\n\n[embedding.standard]\nnpu_enabled = false\nllamacpp_device = 'cpu'\n",
                root.join("db")
            ),
        )
        .unwrap();
    }
    let _phase = timeline.phase("config_load");
    let mut config = AppConfig::load(&source_path).unwrap();
    // A missing config intentionally resolves built-in defaults. Redirect only
    // its database path so the fresh-start test remains isolated.
    config.storage.db_path = root.join("db");
    config.embedding.npu_enabled = false;
    config.embedding.high_quality_embedding = false;
    Arc::new(config)
}

fn event_index(timeline: &StartupTimeline, phase: &str) -> usize {
    timeline
        .events()
        .iter()
        .position(|event| event.phase == phase)
        .unwrap_or_else(|| panic!("startup event {phase:?} was not recorded"))
}

#[test]
fn desktop_reopen_rejects_the_same_write_as_core_without_changing_schemas() {
    let temp = TempDir::new().unwrap();
    let timeline = StartupTimeline::default();
    let config = load_test_config(temp.path(), true, &timeline);
    let graph = KnowledgeGraph::new(&config.storage.db_path).unwrap();
    let manager = graph.get_schema_manager();
    manager
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    manager
        .save_schema(&SchemaDefinition::new(
            "world".into(),
            "1".into(),
            String::new(),
        ))
        .unwrap();
    drop(manager);
    drop(graph);

    let invalid = ObjectBuilder::character("Hardin".into())
        .with_property("undeclared".into(), "value".into())
        .build();
    let core = KnowledgeGraph::new(&config.storage.db_path).unwrap();
    let expected = core.add_object(invalid.clone()).unwrap_err().to_string();
    assert!(expected.contains("undeclared"), "{expected}");
    drop(core);

    let prepared = prepare_app(&config, &timeline).unwrap();
    assert_eq!(
        prepared.graph.add_object(invalid).unwrap_err().to_string(),
        expected
    );
    assert_eq!(prepared.graph.list_schemas().unwrap(), ["default", "world"]);
    assert!(prepared.schema_manager.is_valid_object_type("character"));
}

#[test]
fn desktop_reopen_recovers_committed_search_without_edit_replay() {
    let temp = TempDir::new().unwrap();
    let timeline = StartupTimeline::default();
    let config = load_test_config(temp.path(), false, &timeline);
    let graph = KnowledgeGraph::with_storage_config(&config.storage).unwrap();
    let id = ObjectBuilder::location("Westhaven".into())
        .add_to_graph(&graph)
        .unwrap();
    assert!(graph.search_chunks_fts("Westhaven", 2).unwrap().is_empty());
    drop(graph);
    let prepared = prepare_app(&config, &timeline).unwrap();
    let hits = prepared.graph.search_chunks_fts("Westhaven", 2).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].1, id);
    assert_eq!(prepared.graph.get_stats().unwrap().node_count, 1);
}

#[test]
fn desktop_reopen_preserves_schema_less_world() {
    let temp = TempDir::new().unwrap();
    let timeline = StartupTimeline::default();
    let config = load_test_config(temp.path(), false, &timeline);
    drop(KnowledgeGraph::new(&config.storage.db_path).unwrap());

    let prepared = prepare_app(&config, &timeline).unwrap();
    assert!(prepared.graph.list_schemas().unwrap().is_empty());
    ObjectBuilder::custom("oath".into(), "Promise".into())
        .with_property("undeclared".into(), "value".into())
        .add_to_graph(&prepared.graph)
        .unwrap();
}

#[test]
fn desktop_reopen_fails_before_snapshot_on_malformed_schema() {
    let temp = TempDir::new().unwrap();
    let timeline = StartupTimeline::default();
    let config = load_test_config(temp.path(), true, &timeline);
    drop(KnowledgeGraph::new(&config.storage.db_path).unwrap());
    let conn = rusqlite::Connection::open(config.storage.db_path.join("knowledge.db")).unwrap();
    conn.execute(
        "INSERT INTO schemas (name, definition) VALUES ('world', '{')",
        [],
    )
    .unwrap();
    drop(conn);

    let error = prepare_app(&config, &timeline)
        .err()
        .expect("must reject broken schema");
    let message = error.to_string();
    assert!(
        message.contains("world") && message.contains("repair or restore"),
        "{message}"
    );
    assert!(
        !timeline
            .events()
            .iter()
            .any(|event| event.phase == "graph_snapshot_build")
    );
}

#[gpui::test]
fn onboarding_downloads_the_smallest_chat_then_caches_the_next_without_switching(
    cx: &mut TestAppContext,
) {
    use serde_json::json;
    use u_forge_core::lemonade::{LemonadeOwnership, chat_selection::ChatProfiles};

    cx.update(UiTheme::init);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(&path, include_str!("../../../defaults/config/u-forge.toml")).unwrap();
    let server = FakeLemonade::configured();
    let mut models = configured_models();
    models.retain(|row| row["labels"][0] != "chat");
    for (id, size) in [("Second-GGUF", 0.9), ("Smallest-GGUF", 0.4)] {
        models.push(json!({
            "id":id, "size":size, "checkpoint":id, "recipe":"llamacpp",
            "labels":["chat","tool-calling"], "downloaded":false
        }));
    }
    server.respond("/v1/models", Some(json!({"data":models})));
    models.last_mut().unwrap()["downloaded"] = json!(true);
    server.complete_next_pull(json!({"data":models}));
    let app = server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(app.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Empty Universe");
    assert_eq!(server.pulls(), ["Smallest-GGUF"]);
    models
        .iter_mut()
        .find(|m| m["id"] == "Second-GGUF")
        .unwrap()["downloaded"] = json!(true);
    server.complete_next_pull(json!({"data":models}));
    crate::ui::click_control(cx, "Queue Second-GGUF");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(server.pulls(), ["Smallest-GGUF", "Second-GGUF"]);
    app.read_with(cx, |app, _| {
        let config = &app.state.app_config;
        let profiles =
            ChatProfiles::from_catalog(app.state.lemonade_catalog.as_ref().unwrap(), config);
        let choice = profiles.resolve(config.chat.mode(), &config.chat);
        assert_eq!(choice.profile.unwrap().model, "Smallest-GGUF");
        assert!(!config.embedding.high_quality_embedding);
    });
}

#[gpui::test]
fn onboarding_retries_initial_defaults_after_discovery_failure(cx: &mut TestAppContext) {
    use serde_json::json;
    use u_forge_core::lemonade::LemonadeOwnership;

    cx.update(UiTheme::init);
    for (restart, import) in [(false, false), (true, false), (true, true), (false, true)] {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("u-forge.toml");
        std::fs::write(&path, include_str!("../../../defaults/config/u-forge.toml")).unwrap();
        let server = FakeLemonade::configured();
        server.fail_models(true);
        let start = |cx: &mut TestAppContext| {
            server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx)
        };
        let app = start(cx);
        let (_, window) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(app.clone(), window, cx));
        window.run_until_parked();
        if import {
            crate::ui::click_control(window, "Import Schema/Universe");
            let saved = AppConfig::load(&path).unwrap();
            let mut newer = saved.data.clone();
            newer.import_file = "newer.jsonl".into();
            saved.persist_world_paths(&newer).unwrap();
            crate::ui::click_control(window, "Browse for a path");
            window.simulate_path_prompt_response(|_| {
                Some(vec![
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../defaults/example_data/asterion/ontology"),
                ])
            });
            window.run_until_parked();
            for button in ["Next", "Create"] {
                crate::ui::click_control(window, button);
            }
        } else {
            crate::ui::click_control(window, "Empty Universe");
        }
        window.simulate_keystrokes("escape");
        window.run_until_parked();
        if restart {
            window.update(|window, _| window.remove_window());
        }
        assert!(app.read_with(cx, |app, _| app.state.schema_loaded));
        assert!(
            !AppConfig::load(&path)
                .unwrap()
                .lemonade
                .hardware_profile_initialized
        );
        let mut models = configured_models();
        models.push(json!({
            "id":"Smallest-GGUF","checkpoint":"Smallest-GGUF","recipe":"llamacpp",
            "labels":["chat"],"size":0.3,"downloaded":true
        }));
        server.respond("/v1/models", Some(json!({"data":models})));
        let app = if restart {
            drop(app);
            let app = start(cx);
            assert!(app.read_with(cx, |app, _| app.world_setup.is_none()));
            app
        } else {
            app.update(cx, |app, cx| app.do_init_lemonade(cx));
            cx.run_until_parked();
            app
        };
        app.read_with(cx, |app, _| {
            let config = &app.state.app_config;
            assert_eq!(
                config.chat.active_device_config().model.as_deref(),
                Some("Smallest-GGUF")
            );
            assert!(!config.embedding.high_quality_embedding);
            if import {
                assert_eq!(
                    AppConfig::load(&path).unwrap().data.import_file,
                    Path::new("newer.jsonl")
                );
                assert_eq!(app.state.data_file, Path::new("newer.jsonl"));
            }
        });
    }
}

#[gpui::test]
fn fresh_start_measures_until_setup_is_painted(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let temp = TempDir::new().unwrap();
    let server = FakeLemonade::fresh();
    let timeline = StartupTimeline::new(StartupScenario::Fresh);
    let config = load_test_config(temp.path(), false, &timeline);
    let runtime = {
        let _phase = timeline.phase("tokio_runtime_create");
        Arc::new(tokio::runtime::Runtime::new().unwrap())
    };
    let prepared = prepare_app(&config, &timeline).unwrap();
    let data_file = config.data.import_file.clone();
    let schema_dir = config.data.schema_dir.clone();
    let connection = server.connection();
    let test_timeline = timeline.clone();

    let view = cx.new(move |cx| {
        AppView::new_profiled(
            prepared.snapshot,
            prepared.graph,
            prepared.schema_manager,
            data_file,
            schema_dir,
            config,
            runtime,
            test_timeline,
            Some(connection),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();

    assert!(view.read_with(cx, |app, _| app.world_setup.is_some()
        && app.settings_view.is_none()));
    assert!(timeline.contains(StartupMilestone::SetupFirstPaint));
    assert!(timeline.contains(StartupMilestone::LemonadeMetadataReady));
    assert_eq!(server.request_count("/v1/models?show_all=true"), 1);
    assert_eq!(server.request_count("/v1/downloads"), 1);
    assert!(server.max_in_flight() >= 2, "metadata GETs must overlap");
}

#[gpui::test]
fn configured_start_measures_metadata_before_activation(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let temp = TempDir::new().unwrap();
    let server = FakeLemonade::configured();

    // Pre-existing config, graph DB, persisted schema, and chat DB are fixture setup,
    // deliberately outside the measured interval.
    let preseed_timeline = StartupTimeline::new(StartupScenario::Normal);
    let preseed_config = load_test_config(temp.path(), true, &preseed_timeline);
    KnowledgeGraph::with_storage_config(&preseed_config.storage)
        .unwrap()
        .get_schema_manager()
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    drop(ChatHistoryStore::open(&preseed_config.storage.db_path).unwrap());

    let timeline = StartupTimeline::new(StartupScenario::Configured);
    let config = load_test_config(temp.path(), true, &timeline);
    let runtime = {
        let _phase = timeline.phase("tokio_runtime_create");
        Arc::new(tokio::runtime::Runtime::new().unwrap())
    };
    let prepared = prepare_app(&config, &timeline).unwrap();
    let data_file = config.data.import_file.clone();
    let schema_dir = config.data.schema_dir.clone();
    let connection = server.connection();
    let test_timeline = timeline.clone();
    // A configured backend can still open world setup for the default schema.
    let view = cx.new(move |cx| {
        AppView::new_profiled(
            prepared.snapshot,
            prepared.graph,
            prepared.schema_manager,
            data_file,
            schema_dir,
            config,
            runtime,
            test_timeline,
            Some(connection),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();

    assert_eq!(
        LEMONADE_METADATA_READY_MESSAGE,
        "Lemonade connected — capabilities discovered"
    );
    assert!(timeline.contains(StartupMilestone::LemonadeMetadataReady));
    cx.read(|app| {
        let view = view.read(app);
        assert!(view.settings_view.is_none());
        // Setup is complete, but the fake probe names a different model.
        // Activation must keep keyword search rather than trust that response.
        assert_eq!(server.request_count("/v1/embeddings"), 1);
        let queue = view.state.inference_queue.as_ref().unwrap();
        assert!(!queue.has_embedding());
        assert!(
            view.state
                .retrieval_status
                .as_deref()
                .unwrap()
                .contains("Keyword search")
        );
    });
    assert!(
        event_index(&timeline, StartupMilestone::LemonadeMetadataReady.as_str())
            < event_index(&timeline, "standard_inference_queue_build")
    );
    assert!(timeline.contains(StartupMilestone::StartupReady));
    assert_eq!(server.request_count("/v1/models?show_all=true"), 1);
    assert_eq!(server.request_count("/v1/downloads"), 1);
    assert!(server.max_in_flight() >= 2, "metadata GETs must overlap");
}

#[test]
fn startup_events_are_unique_and_keep_phase_durations() {
    let timeline = StartupTimeline::new(StartupScenario::Fresh);
    {
        let _phase = timeline.phase("test_phase");
    }
    assert!(timeline.milestone(StartupMilestone::AppFirstPaint));
    assert!(!timeline.milestone(StartupMilestone::AppFirstPaint));
    let counts =
        timeline
            .events()
            .into_iter()
            .fold(HashMap::<String, usize>::new(), |mut counts, event| {
                *counts.entry(event.phase).or_default() += 1;
                counts
            });
    assert_eq!(counts.get("test_phase"), Some(&1));
    assert_eq!(counts.get("app_first_paint"), Some(&1));
}
