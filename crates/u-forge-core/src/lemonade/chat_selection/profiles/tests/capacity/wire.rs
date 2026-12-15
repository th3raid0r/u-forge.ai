//! Resolve through the production preview and send the resulting load and
//! completion under one real runtime lease. No host service or model files.
use super::*;
use crate::lemonade::{
    ChatMessage, ChatRequest, LemonadeConnection, ProviderFactory, model_fixture,
    serving_admission::SHARED_OWNER_TEST,
};
use serde_json::Value;
use std::sync::Arc;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

async fn record(
    listener: TcpListener,
    row: CatalogModel,
    device: &str,
    reject: bool,
) -> Vec<(String, Value)> {
    let mut posts = vec![];
    let mut loaded = vec![];
    loop {
        let socket = model_fixture::accept(&listener, |path| {
            if path == "/v1/health" {
                return Some(
                    json!({"status":"ok", "version":"2026.50.10", "all_models_loaded":loaded}),
                );
            }
            let id = path.strip_prefix("/v1/models/")?;
            Some(model_fixture::row(
                id.strip_prefix("user.").unwrap_or(id),
                &row.recipe,
                "chat",
                &row.checkpoint,
            ))
        })
        .await;
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST "), "{line}");
        let path = line.split_whitespace().nth(1).unwrap().to_owned();
        let mut len = 0;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = size.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let (status, response) = match path.as_str() {
            "/v1/load" if reject => (
                "400 Bad Request",
                json!({"error":{"code":"model_load_refused","type":"model_load_refused","param":"model","requested_model":row.id,"message":"insufficient memory"}}),
            ),
            "/v1/load" => {
                loaded.push(json!({"model_name":row.id,"recipe":row.recipe,"device":device,"checkpoint":row.checkpoint,"recipe_options":body}));
                (
                    "200 OK",
                    json!({"status":"success","model_name":row.id,"recipe":row.recipe,"checkpoint":row.checkpoint}),
                )
            }
            "/v1/chat/completions" => (
                "200 OK",
                json!({"id":"test", "choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]}),
            ),
            _ => panic!("unexpected operation {path}"),
        };
        posts.push((path, body));
        let response = response.to_string();
        reader.into_inner().write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
        if reject || posts.len() == 2 {
            return posts;
        }
    }
}

async fn exercise(
    c: &LemonadeServerCatalog,
    cfg: &AppConfig,
    id: Option<&LogicalModelId>,
    wire: &str,
    backend: &str,
    reject: bool,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = Arc::new(
        LemonadeConnection::with_credentials(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            LemonadeOwnership::External,
            None,
            None,
            Default::default(),
        )
        .unwrap(),
    );
    let preview = choice(c, cfg, id);
    assert_eq!(preview.model, wire);
    assert_eq!(preview.backend(), backend);
    let model = preview
        .selected_model(&ModelSelector::new(c, &cfg.models, &cfg.embedding))
        .unwrap();
    let chat = ProviderFactory::prepare_llm(&connection, &model);
    let device = if backend == "cpu" { "cpu" } else { "gpu" };
    assert_eq!(chat.profile.device.as_deref(), Some(device));
    if wire == GUFO {
        assert_eq!(preview.class, RouteClass::GpuWithXdna);
    }
    let row = c.models.iter().find(|m| m.id == wire).unwrap().clone();
    let send = async {
        let activation = chat.runtime.acquire(&chat.profile).await;
        if reject {
            assert!(format!("{:#}", activation.err().unwrap()).contains("model_load_refused"));
            return;
        }
        let request = ChatRequest::new(vec![ChatMessage::user("hello")]);
        let reply = chat
            .provider
            .complete_with_lease(request, activation.unwrap())
            .await
            .unwrap();
        assert_eq!(reply.first_content(), Some("ok"));
    };
    let (posts, ()) = tokio::join!(record(listener, row, device, reject), send);
    assert_eq!(posts[0].0, "/v1/load");
    let mut expected = json!({"model_name":wire});
    if model.recipe == "llamacpp" {
        expected["llamacpp_backend"] = json!(backend);
    }
    assert_eq!(posts[0].1, expected);
    if !reject {
        assert_eq!(posts[1].0, "/v1/chat/completions");
        assert_eq!(posts[1].1["model"], wire);
    }
}

#[tokio::test]
async fn saved_choice_reprojects_without_freezing_auto_or_a_backend() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let app = AppConfig::load(&path).unwrap();
    let mut pair = config().backend_profiles();
    pair.power_saver.models.load_params.clear();
    let c = machine(false, false, Some(32.));
    let gemma = logical(&c, GEMMA);
    pair.logical.lineup = vec![gemma.clone()];
    let saved = app.persist_backend_profiles(&pair).unwrap();
    let auto = AppConfig::load(&path).unwrap();
    assert!(auto.chat.unpinned_auto());
    exercise(&c, &auto, None, GEMMA, "cuda", false).await;
    assert!(auto.backend_profiles().logical.chat.is_none());

    pair.logical.lineup.clear();
    pair.logical.chat = Some(gemma);
    saved.persist_backend_profiles(&pair).unwrap();
    let cfg = AppConfig::load(&path).unwrap();
    exercise(&c, &cfg, None, GEMMA, "cuda", false).await;
    let mut draft = cfg.backend_profiles();
    draft.performance.models.default_gpu_runtime = Vulkan;
    exercise(&c, &draft.project(&cfg), None, GEMMA, "vulkan", false).await;
    draft.active = PowerSaver;
    exercise(&c, &draft.project(&cfg), None, GEMMA, "cpu", false).await;
    assert_eq!(draft.logical, pair.logical);
}

#[tokio::test]
async fn preview_matches_exact_activation_and_completion() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut cfg = config();
        let nvidia = machine(false, false, Some(12.));
        let gemma = logical(&nvidia, GEMMA);
        let qwen = logical(&nvidia, QWEN);
        exercise(&nvidia, &cfg, None, GEMMA, "cuda", false).await;
        exercise(&nvidia, &cfg, Some(&qwen), QWEN, "cpu", false).await;
        exercise(&nvidia, &cfg, None, GEMMA, "cuda", true).await;
        let mut update = nvidia.clone();
        update
            .backends
            .iter_mut()
            .find(|b| b.backend == "cpu")
            .unwrap()
            .state = "update_available".into();
        exercise(&update, &cfg, Some(&qwen), QWEN, "cpu", false).await;
        cfg.chat.routing_preference = Some(PowerSaver);
        exercise(&update, &cfg, Some(&gemma), GEMMA, "cpu", false).await;
        update.models.retain(|m| m.id == GEMMA);
        assert!(cfg.chat.unpinned_auto() && cfg.logical_lineup.is_empty());
        exercise(&update, &cfg, None, GEMMA, "cpu", false).await;
        cfg.chat.routing_preference = Some(Performance);
        let amd = machine(true, true, None);
        exercise(&amd, &cfg, None, GUFO, "rocm", false).await;
        let no_xdna = machine(true, false, None);
        exercise(&no_xdna, &cfg, Some(&qwen), QWEN, "rocm", false).await;
        for (c, name, backend) in [(&amd, LOOM, "hrx"), (&nvidia, GEMMA, "cuda")] {
            cfg.models.default_gpu_runtime = Vendor;
            cfg.chat.routing_preference = Some(Performance);
            exercise(c, &cfg, Some(&gemma), name, backend, false).await;
            cfg.models.default_gpu_runtime = Vulkan;
            exercise(c, &cfg, Some(&gemma), GEMMA, "vulkan", false).await;
            cfg.chat.routing_preference = Some(PowerSaver);
            exercise(c, &cfg, Some(&gemma), GEMMA, "cpu", false).await;
        }
        cfg.chat.routing_preference = Some(Performance);
        let mut small = machine(false, false, Some(4.));
        exercise(&small, &cfg, Some(&gemma), GEMMA, "cpu", false).await;
        small.topology_observation = fixture(true, false, false).topology_observation;
        exercise(&small, &cfg, Some(&gemma), GEMMA, "cpu", false).await;
    })
    .await
    .unwrap();
}
