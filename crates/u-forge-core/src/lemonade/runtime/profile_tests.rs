//! Ordinary management requests under a real generation grant.
use super::*;
use crate::{lemonade::LemonadeOwnership, queue::InferenceError};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);
const A: &str = r#"{"status":"ok","all_models_loaded":[{"model_name":"A","recipe":"llamacpp"}]}"#;
const B: &str = r#"{"status":"ok","all_models_loaded":[{"model_name":"B","recipe":"llamacpp"}]}"#;
const COLD: &str = r#"{"status":"ok","all_models_loaded":[]}"#;
const ADMIN: &str = r#"{"error":{"message":"Admin authorization is required to change backend arguments or collection manifest sources","type":"invalid_request_error","code":"admin_required"}}"#;

fn profile(model: &str) -> LemonadeRuntimeProfile {
    LemonadeRuntimeProfile::new(model, false, Default::default())
        .with_backend_profile("llamacpp", None, None)
}

#[test]
fn device_requirement_is_the_whole_reported_set_not_one_worker_slot() {
    for (required, reported, matches) in [
        ("gpu|npu", "gpu|npu", true),
        ("gpu|npu", " npu  gpu ", true),
        ("gpu npu", "npu | gpu", true),
        ("gpu|npu", "gpu", false),
        ("gpu", "gpu|npu", false),
        ("gpu", "gpu npu", false),
        ("gpu", "gpu unknown", false),
        ("gpu", "gpu|", false),
        ("gpu", "gpu", true),
        ("cpu", "cpu", true),
        ("npu", "npu", true),
        ("npu", "", false),
        ("npu", "none", false),
        ("future", "future", false),
    ] {
        let requested = profile("A").with_backend_profile("llamacpp", None, Some(required.into()));
        let (key, _) = requested.loaded_key_and_options().unwrap();
        let mut row: LoadedModelEntry = serde_json::from_value(json!({
            "model_name":"A", "recipe":"llamacpp"
        }))
        .unwrap();
        assert!(!health_matches(std::slice::from_ref(&row), &key));
        row.device = reported.into();
        assert_eq!(
            health_matches(&[row], &key),
            matches,
            "{required} vs {reported}"
        );
    }
}

#[test]
fn effective_options_and_unambiguous_serving_evidence_are_required_for_reuse() {
    let mut requested = profile("A")
        .with_checkpoint("org/story:Q4")
        .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()));
    requested.load_options = ModelLoadOptions {
        ctx_size: Some(4096),
        batch_size: Some(512),
        ubatch_size: Some(256),
        llamacpp_args: Some("--flash-attn on".into()),
        ..Default::default()
    };
    let (key, options) = requested.loaded_key_and_options().unwrap();
    let request = serde_json::to_value(LoadRequest::for_recipe("A", "llamacpp", &options)).unwrap();
    assert_eq!(request["llamacpp_backend"], "cpu");
    assert_eq!(
        request["llamacpp_args"],
        "--flash-attn on --ubatch-size 256 --batch-size 512"
    );

    let row = json!({
        "model_name":"A", "recipe":"llamacpp", "checkpoint":"org/story:Q4", "device":"cpu",
        "status":"ready", "loaded":true, "backend_alive":true, "backend_health":"ready",
        "recipe_options":{"n_ctx":4096, "backend":"cpu","llamacpp_args":request["llamacpp_args"]}
    });
    let live: LoadedModelEntry = serde_json::from_value(row.clone()).unwrap();
    assert!(health_matches(std::slice::from_ref(&live), &key));
    assert!(!health_matches(&[live.clone(), live], &key));
    // A legacy spelling must not mask malformed or contradictory options.
    for (field, value) in [
        ("ctx_size", json!("4096")),
        ("context_size", json!(2048)),
        ("llamacpp_backend", json!(false)),
    ] {
        let mut ambiguous = row.clone();
        ambiguous["recipe_options"][field] = value;
        assert!(
            !health_matches(&[serde_json::from_value(ambiguous).unwrap()], &key),
            "{field}"
        );
    }
    for (field, stale) in [
        ("/model_name", json!("B")),
        ("/checkpoint", json!("org/story:Q8")),
        ("/recipe", json!("flm")),
        ("/status", json!("evicting")),
        ("/loaded", json!(false)),
        ("/backend_alive", json!(false)),
        ("/backend_health", json!("error")),
        ("/recipe_options/n_ctx", json!(2048)),
        ("/recipe_options/backend", json!("vulkan")),
        ("/recipe_options/llamacpp_args", json!("--flash-attn on")),
    ] {
        let mut changed = row.clone();
        *changed.pointer_mut(field).unwrap() = stale;
        assert!(
            !health_matches(&[serde_json::from_value(changed).unwrap()], &key),
            "{field}"
        );
    }
}

async fn fixture() -> (TcpListener, Arc<LemonadeRuntime>) {
    fixture_with_admin(None).await
}

async fn fixture_with_admin(admin: Option<&str>) -> (TcpListener, Arc<LemonadeRuntime>) {
    fixture_with_ownership(admin, LemonadeOwnership::External).await
}

async fn fixture_with_ownership(
    admin: Option<&str>,
    ownership: LemonadeOwnership,
) -> (TcpListener, Arc<LemonadeRuntime>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = LemonadeConnection::with_credentials(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        ownership,
        Some("ordinary".into()),
        admin.map(str::to_owned),
        Default::default(),
    )
    .unwrap();
    let mut runtime = LemonadeRuntime::from_connection(Arc::new(connection));
    runtime.serving = ServingAdmission::fixture(&runtime.connection, Default::default());
    (listener, Arc::new(runtime))
}

async fn reply(
    listener: &TcpListener,
    path: &str,
    status: &str,
    body: &str,
    missing: usize,
) -> Value {
    let admin = path == "/internal/aliases";
    reply_as(listener, path, status, body, missing, admin).await
}

async fn reply_as(
    listener: &TcpListener,
    path: &str,
    status: &str,
    body: &str,
    missing: usize,
    admin: bool,
) -> Value {
    use crate::lemonade::model_fixture;
    let mut socket = model_fixture::accept(listener, |request| {
        if path.starts_with("/v1/models/") {
            return None;
        }
        let id = request
            .strip_prefix("/v1/models/")?
            .trim_start_matches("user.");
        let (recipe, checkpoint) = match id {
            "model" => ("flm", "weights"),
            "combined" => ("gufo", "weights"),
            "Gemma-4-E4B-it-GGUF" => ("llamacpp", "org/Gemma-4-E4B-it-GGUF:Q4_K_M"),
            "gemma-4-E4B-it-Loom" => ("loom", "org/gemma-4-E4B-it-Loom"),
            "X" => ("llamacpp", "/models/X.gguf"),
            "A" | "Writer" => ("llamacpp", "org/story:Q4"),
            "B" | "gone" | "small" => ("llamacpp", "weights"),
            _ => panic!("unexpected registration: {id}"),
        };
        let mut row = model_fixture::row(id, recipe, "chat", checkpoint);
        if id == "small" {
            row["max_context_window"] = json!(32768);
        }
        Some(row)
    })
    .await;
    let mut bytes = Vec::new();
    let request = loop {
        assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        if let Some(end) = bytes.windows(4).position(|line| line == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]);
            assert_eq!(headers.split_whitespace().nth(1).unwrap(), path);
            let headers = headers.to_ascii_lowercase();
            let credential = if admin {
                "authorization: bearer admin"
            } else {
                "authorization: bearer ordinary"
            };
            assert!(headers.lines().any(|h| h == credential));
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map(|size| size.parse::<usize>().unwrap())
                .unwrap_or_default();
            if length == 0 {
                break Value::Null;
            }
            if bytes.len() >= end + 4 + length {
                break serde_json::from_slice(&bytes[end + 4..]).unwrap();
            }
        }
    };
    let content_type = if body.starts_with("data: ") {
        "text/event-stream"
    } else {
        "application/json"
    };
    socket.write_all(format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + missing
    ).as_bytes()).await.unwrap();
    request
}

async fn health(listener: &TcpListener, body: &str) {
    reply(listener, "/v1/health", "200 OK", body, 0).await;
}

const ALIASES: &str =
    r#"{"aliases":[{"alias":"story","target":"A","downloaded":true,"recipe":"llamacpp"}]}"#;
const ACK: &str =
    r#"{"status":"success","model_name":"A","recipe":"llamacpp","checkpoint":"org/story:Q4"}"#;
const WARM: &str = r#"{"status":"ok","all_models_loaded":[{"model_name":"A","recipe":"llamacpp","checkpoint":"org/story:Q4","device":"cpu","recipe_options":{"llamacpp_backend":"cpu"}}]}"#;

fn assistant_view(model: &str, recipe: &str, options: Value) -> String {
    json!({"status":"ok", "all_models_loaded":[{
        "model_name":model, "recipe":recipe, "recipe_options":options,
        // The maximum is not the loaded context, even when the latter is absent.
        "max_context_window":131_072
    }]})
    .to_string()
}

fn start_assistant(
    runtime: Arc<LemonadeRuntime>,
    profile: LemonadeRuntimeProfile,
) -> crate::lemonade::ChatRunHandle {
    crate::lemonade::ChatRunContext {
        profile: Some((runtime, profile)),
        cancellation: CancellationToken::new(),
    }
    .start_assistant(|sink| async move { Ok(sink.loaded_context().map(|n| n.to_string())) })
}

#[tokio::test]
async fn owned_parallel_load_preserves_context_and_external_load_leaves_capacity_alone() {
    timeout(WAIT, async {
        for (ownership, budget, expected) in [
            (LemonadeOwnership::Embedded, None, Some(3)),
            (LemonadeOwnership::Embedded, Some(20_000), Some(2)),
            (LemonadeOwnership::Embedded, Some(8_192), Some(1)),
            (LemonadeOwnership::External, None, None),
        ] {
            let (listener, runtime) = fixture_with_ownership(None, ownership).await;
            let profile = LemonadeRuntimeProfile::new(
                "combined",
                false,
                ModelLoadOptions {
                    ctx_size: Some(8192),
                    chat_context_budget: budget,
                    ..Default::default()
                },
            )
            .with_backend_profile("gufo", None, None);
            let (lease, body) = tokio::join!(runtime.acquire(&profile), async {
                health(&listener, COLD).await;
                let body = reply(
                    &listener,
                    "/v1/load",
                    "200 OK",
                    r#"{"status":"success","model_name":"combined"}"#,
                    0,
                )
                .await;
                health(
                    &listener,
                    &assistant_view("combined", "gufo", json!({"ctx_size":8192})),
                )
                .await;
                body
            });
            assert!(lease.unwrap().reload_performed);
            assert_eq!(body["ctx_size"], 8192);
            assert_eq!(
                body.get("parallel_requests"),
                expected.map(|n| json!(n)).as_ref()
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_warm_context_comes_from_matched_serving_options_not_the_ceiling() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        for (options, expected) in [
            (json!({"ctx_size":98_304}), Some("98304")),
            (json!({"ctx_size":0}), None),
            (json!({"ctx_size":-1}), None),
            (json!({"ctx_size":"4096"}), None),
            (json!({"n_ctx":4096}), None),
            (json!({}), None),
        ] {
            let run = start_assistant(runtime.clone(), profile("A"));
            let view = assistant_view("A", "llamacpp", options);
            health(&listener, &view).await;
            assert_eq!(run.completion.await.unwrap().as_deref(), expected);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_auto_only_raises_known_small_context_and_keeps_profile_options() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture_with_admin(Some("admin")).await;
        let mut requested = profile("A").with_backend_profile("llamacpp", Some("cpu".into()), None);
        requested.load_options = ModelLoadOptions {
            llamacpp_args: Some("--threads 4".into()),
            llamacpp_device: Some("device0".into()),
            batch_size: Some(512),
            ubatch_size: Some(256),
            ..Default::default()
        };
        let view = |context| {
            assistant_view(
                "A",
                "llamacpp",
                json!({
                    "ctx_size":context, "llamacpp_backend":"cpu", "llamacpp_device":"device0",
                    "llamacpp_args":"--threads 4 --ubatch-size 256 --batch-size 512 --parallel 1"
                }),
            )
        };
        let expected = json!({
            "model_name":"A", "llamacpp_backend":"cpu", "llamacpp_device":"device0",
            "llamacpp_args":"--threads 4 --ubatch-size 256 --batch-size 512"
        });
        let run = start_assistant(runtime.clone(), requested.clone());
        // Cold Auto first uses the server's defaults, then corrects what it read.
        health(&listener, COLD).await;
        assert_eq!(
            reply_as(&listener, "/v1/load", "200 OK", ACK, 0, true).await,
            expected
        );
        health(&listener, &view(4096)).await;
        let mut expected_floor = expected;
        expected_floor["ctx_size"] = json!(ASSISTANT_MIN_CONTEXT);
        assert_eq!(
            reply_as(&listener, "/v1/load", "200 OK", ACK, 0, true).await,
            expected_floor
        );
        health(&listener, &view(ASSISTANT_MIN_CONTEXT)).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("65536"));
        // Auto does not reload or rewrite a healthy warm window on the next run.
        let next = start_assistant(runtime, requested);
        health(&listener, &view(98_304)).await;
        assert_eq!(next.completion.await.unwrap().as_deref(), Some("98304"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_expert_small_context_reloads_without_generated_ubatch_or_admin() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let mut explicit = profile("A");
        explicit.load_options.ctx_size = Some(8192);
        let run = start_assistant(runtime, explicit);
        health(
            &listener,
            &assistant_view("A", "llamacpp", json!({"ctx_size":4096})),
        )
        .await;
        assert_eq!(
            reply(&listener, "/v1/load", "200 OK", ACK, 0).await,
            json!({"model_name":"A", "ctx_size":8192})
        );
        health(
            &listener,
            &assistant_view("A", "llamacpp", json!({"ctx_size":8192})),
        )
        .await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("8192"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_auto_reports_unsupported_recipe_and_model_ceiling_without_reload() {
    timeout(WAIT, async {
        use crate::lemonade::ChatRunError;
        let (listener, runtime) = fixture().await;
        for (model, recipe, detail) in [
            ("gemma-4-E4B-it-Loom", "loom", "recipe does not support"),
            ("small", "llamacpp", "32768"),
        ] {
            let run = start_assistant(
                runtime.clone(),
                profile(model).with_backend_profile(recipe, None, None),
            );
            health(
                &listener,
                &assistant_view(model, recipe, json!({"ctx_size":4096})),
            )
            .await;
            let Err(ChatRunError::Runtime(reason)) = run.completion.await else {
                panic!("expected actionable context error for {model}");
            };
            assert!(
                reason.contains(detail) && reason.contains("Backend Settings → Expert"),
                "{reason}"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn fixed_window_assistant_accepts_an_explicit_small_budget_without_loading_options() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let id = "gemma-4-E4B-it-Loom";
        let mut requested = profile(id).with_backend_profile("loom", None, None);
        requested.load_options.ctx_size = Some(4096);
        let run = start_assistant(runtime, requested);
        health(
            &listener,
            &assistant_view(id, "loom", json!({"ctx_size":8192})),
        )
        .await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("8192"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_auto_does_not_repeat_a_floor_reload_or_guess_missing_readback() {
    timeout(WAIT, async {
        use crate::lemonade::ChatRunError;
        let (listener, runtime) = fixture().await;
        for readback in [json!({"ctx_size":8192}), json!({})] {
            let run = start_assistant(runtime.clone(), profile("A"));
            health(
                &listener,
                &assistant_view("A", "llamacpp", json!({"ctx_size":4096})),
            )
            .await;
            assert_eq!(
                reply(&listener, "/v1/load", "200 OK", ACK, 0).await,
                json!({"model_name":"A", "ctx_size":ASSISTANT_MIN_CONTEXT})
            );
            health(
                &listener,
                &assistant_view("A", "llamacpp", readback.clone()),
            )
            .await;
            let outcome = run.completion.await;
            if readback.get("ctx_size").is_some() {
                let Err(ChatRunError::Runtime(reason)) = outcome else {
                    panic!("expected failed floor error: {outcome:?}");
                };
                assert!(
                    reason.contains("8192") && reason.contains("Backend Settings → Expert"),
                    "{reason}"
                );
            } else {
                assert_eq!(outcome.unwrap(), None);
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn assistant_continuation_does_not_reset_or_dispatch_into_a_smaller_context() {
    timeout(WAIT, async {
        use crate::lemonade::{ChatRunContext, ChatRunError};
        use futures::{StreamExt, TryStreamExt};
        let (listener, runtime) = fixture().await;
        let connection = runtime.connection().clone();
        let run = ChatRunContext {
            profile: Some((runtime, profile("A"))),
            cancellation: CancellationToken::new(),
        }
        .start_assistant(move |mut sink| async move {
            assert_eq!(sink.loaded_context(), Some(ASSISTANT_MIN_CONTEXT));
            let chat = sink.agent_chat(connection, "A").await.unwrap();
            let body = json!({"model":"A", "stream":true});
            assert!(
                !chat
                    .stream(body.clone())
                    .try_collect::<Vec<_>>()
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                !chat
                    .stream(body.clone())
                    .try_collect::<Vec<_>>()
                    .await
                    .unwrap()
                    .is_empty()
            );
            let err = chat.stream(body).boxed().next().await.unwrap().unwrap_err();
            Err(ChatRunError::Runtime(err.to_string()))
        });
        let view = |size| assistant_view("A", "llamacpp", json!({"ctx_size":size}));
        health(&listener, &view(4096)).await;
        assert_eq!(
            reply(&listener, "/v1/load", "200 OK", ACK, 0).await,
            json!({"model_name":"A", "ctx_size":ASSISTANT_MIN_CONTEXT})
        );
        health(&listener, &view(ASSISTANT_MIN_CONTEXT)).await;
        let response = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        reply(&listener, "/v1/chat/completions", "200 OK", response, 0).await;
        // Eviction between calls must restore the grant, not the tiny default.
        health(&listener, COLD).await;
        assert_eq!(
            reply(&listener, "/v1/load", "200 OK", ACK, 0).await,
            json!({"model_name":"A", "ctx_size":ASSISTANT_MIN_CONTEXT})
        );
        health(&listener, &view(ASSISTANT_MIN_CONTEXT)).await;
        reply(&listener, "/v1/chat/completions", "200 OK", response, 0).await;
        health(&listener, &view(4096)).await;
        let Err(ChatRunError::Runtime(reason)) = run.completion.await else {
            panic!("expected stale window error");
        };
        assert!(
            reason.contains("4096") && reason.contains("Retry the turn"),
            "{reason}"
        );
    })
    .await
    .unwrap();
}

async fn cold_then_warm(
    profile: &LemonadeRuntimeProfile,
    expected_load: Value,
    recipe_options: Value,
) -> LoadedProfileKey {
    timeout(WAIT, async {
        let (listener, runtime) = fixture_with_admin(Some("admin")).await;
        let ack = json!({
            "status":"success", "model_name":profile.model_id,
            "recipe":profile.recipe, "checkpoint":profile.checkpoint
        });
        let resident = json!({
            "status":"ok", "version":"2026.52.0", "all_models_loaded":[{
                "model_name":profile.model_id, "recipe":profile.recipe, "type":"llm",
                "device":profile.device, "checkpoint":profile.checkpoint,
                "status":"ready", "loaded":true, "backend_alive":true, "backend_health":"ready",
                "recipe_options":recipe_options
            }]
        })
        .to_string();
        let (cold, load) = tokio::join!(runtime.activate(profile), async {
            health(&listener, COLD).await;
            let admin = expected_load.get("llamacpp_args").is_some();
            let load = reply_as(&listener, "/v1/load", "200 OK", &ack.to_string(), 0, admin).await;
            health(&listener, &resident).await;
            load
        });
        assert!(cold.unwrap());
        assert_eq!(load, expected_load);
        // Only one more health read is served. A duplicate POST cannot succeed.
        let (warm, ()) = tokio::join!(runtime.activate(profile), health(&listener, &resident));
        assert!(!warm.unwrap());
        runtime.active_profile().unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn flm_chat_verifies_activation_before_inference_and_reports_the_failing_stage() {
    use crate::lemonade::{
        ChatEvent, ChatMessage, ChatRequest, ChatRunContext, ChatRunError, LemonadeChatProvider,
    };

    const LIVE: &str = r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"flm","device":"npu","recipe_options":{"ctx_size":2048}}]}"#;
    const STREAM: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let provider = LemonadeChatProvider::from_connection(runtime.connection.clone(), "model");
        let mut profile = profile("model").with_backend_profile("flm", None, Some("npu".into()));
        profile.load_options.ctx_size = Some(2048);
        let start = || provider.start_run(
            ChatRequest::new(vec![ChatMessage::user("fixture")]),
            ChatRunContext {
                profile: Some((runtime.clone(), profile.clone())),
                cancellation: Default::default(),
            },
        );
        for resident in [COLD, LIVE] {
            let mut run = start();
            health(&listener, COLD).await;
            let load = reply(&listener, "/v1/load", "200 OK",
                r#"{"status":"success","model_name":"model"}"#, 0).await;
            assert_eq!(load, json!({"model_name":"model","ctx_size":2048}));
            health(&listener, resident).await;
            if resident == COLD {
                assert!(matches!(run.completion.await, Err(ChatRunError::Runtime(e)) if e.contains("did not activate")));
                assert!(runtime.active_profile().is_none());
                continue;
            }
            let body = reply(&listener, "/v1/chat/completions", "200 OK", STREAM, 0).await;
            assert_eq!(body["model"], "model");
            assert_eq!(body["stream"], true);
            assert!(body.get("llamacpp_backend").is_none());
            assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("first".into())));
            assert!(matches!(run.completion.await, Ok(None)));
        }

        let run = start();
        health(&listener, LIVE).await;
        reply(&listener, "/v1/chat/completions", "503 Service Unavailable", "private response body", 0).await;
        let Err(ChatRunError::Provider(error)) = run.completion.await else {
            panic!("expected a provider failure after activation");
        };
        assert!(error.contains("503"));
        assert!(!error.contains("private") && !error.contains("http://"));
    }).await.unwrap();
}

#[tokio::test]
async fn pinned_cpu_gguf_reuses_generated_and_explicit_engine_options() {
    let mut cpu = profile("Gemma-4-E4B-it-GGUF")
        .with_checkpoint("org/Gemma-4-E4B-it-GGUF:Q4_K_M")
        .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()));
    cpu.load_options.ctx_size = Some(4096);
    let reasoning =
        cpu.clone()
            .with_reasoning(ReasoningPolicy::Enabled, ReasoningControl::Reload, true);
    let mut explicit = cpu.clone();
    explicit.load_options.llamacpp_args = Some("--threads 4 --parallel 2".into());
    for (requested, sent, effective) in [
        (cpu, "--ubatch-size 4096", "--ubatch-size 4096 --parallel 1"),
        (
            reasoning,
            r#"--chat-template-kwargs '{"enable_thinking":true}' --ubatch-size 4096"#,
            r#"--chat-template-kwargs '{"enable_thinking":true}' --ubatch-size 4096 --parallel 1"#,
        ),
        (
            explicit,
            "--threads 4 --parallel 2 --ubatch-size 4096",
            "--threads 4 --parallel 2 --ubatch-size 4096",
        ),
    ] {
        cold_then_warm(
            &requested,
            json!({
                "model_name":requested.model_id, "ctx_size":4096,
                "llamacpp_backend":"cpu", "llamacpp_args":sent
            }),
            json!({
                "ctx_size":4096, "llamacpp_backend":"cpu",
                "merge_args":true, "llamacpp_args":effective
            }),
        )
        .await;
    }
}

#[test]
fn pinned_parallel_default_cannot_mask_conflicting_or_missing_options() {
    let mut requested = profile("A");
    requested.load_options.ctx_size = Some(4096);
    let matches = |profile: &LemonadeRuntimeProfile, args: &str, merge: bool| {
        let (key, _) = profile.loaded_key_and_options().unwrap();
        let row = serde_json::from_value(json!({
            "model_name":"A", "recipe":"llamacpp",
            "recipe_options":{"ctx_size":4096, "merge_args":merge, "llamacpp_args":args}
        }))
        .unwrap();
        health_matches(&[row], &key)
    };
    for stale in [
        "--ubatch-size 4096",
        "--ubatch-size 4096 --parallel 2",
        "--ubatch-size 4096 --parallel 1 -np 2",
        "--ubatch-size 2048 --parallel 1",
        "--parallel 1",
        "--ubatch-size 4096 --threads 8 --parallel 1",
    ] {
        assert!(!matches(&requested, stale, true), "{stale}");
    }
    assert!(matches(&requested, "--ubatch-size 4096", false));
    assert!(!matches(
        &requested,
        "--ubatch-size 4096 --parallel 1",
        false
    ));
    let reasoning =
        requested
            .clone()
            .with_reasoning(ReasoningPolicy::Enabled, ReasoningControl::Reload, true);
    assert!(!matches(
        &reasoning,
        r#"--chat-template-kwargs '{"enable_thinking":false}' --ubatch-size 4096 --parallel 1"#,
        true
    ));
    for explicit in [
        "--parallel 2",
        "--parallel=2",
        "-np 2",
        "-np=2",
        "'-np' 2",
        "--threads 4 --parallel 1",
    ] {
        requested.load_options.llamacpp_args = Some(explicit.into());
        let exact = format!("{explicit} --ubatch-size 4096");
        assert!(matches(&requested, &exact, true));
        assert!(!matches(&requested, &format!("{exact} --parallel 1"), true));
    }
    requested.load_options.ctx_size = None;
    requested.load_options.llamacpp_args = Some(String::new());
    assert!(matches(&requested, "--parallel 1", true));
    assert!(!matches(&requested, "--parallel 2", true));
}

#[tokio::test]
async fn pinned_loom_reuses_fixed_context_without_losing_the_application_budget() {
    let mut loom = profile("gemma-4-E4B-it-Loom")
        .with_checkpoint("org/gemma-4-E4B-it-Loom")
        .with_backend_profile("loom", None, Some("gpu".into()));
    loom.load_options.ctx_size = Some(4096);
    let key = cold_then_warm(
        &loom,
        json!({"model_name":loom.model_id}),
        json!({"loom_args":"", "merge_args":true}),
    )
    .await;
    assert_eq!(key.load_options.ctx_size, None);
    assert_eq!(loom.load_options.ctx_size, Some(4096));
}

#[test]
fn configurable_recipes_still_require_context_evidence() {
    for recipe in ["gufo", "flm", "llamacpp"] {
        let mut configurable = profile("A").with_backend_profile(recipe, None, None);
        configurable.load_options.ctx_size = Some(4096);
        let (key, _) = configurable.loaded_key_and_options().unwrap();
        let mut row = LoadedModelEntry {
            model_name: "A".into(),
            recipe: recipe.into(),
            recipe_options: json!({"ctx_size":4096}),
            ..Default::default()
        };
        if recipe == "llamacpp" {
            row.recipe_options["llamacpp_args"] = json!("--ubatch-size 4096 --parallel 1");
        }
        assert!(health_matches(std::slice::from_ref(&row), &key), "{recipe}");
        row.recipe_options
            .as_object_mut()
            .unwrap()
            .remove("ctx_size");
        assert!(!health_matches(&[row], &key), "{recipe}");
    }
}

#[tokio::test]
async fn combined_profile_reuses_only_complete_live_evidence() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let requested =
            profile("combined").with_backend_profile("gufo", None, Some("gpu|npu".into()));
        let row = |status: &str, device: &str| {
            json!({
                "status": status, "all_models_loaded": [{
                    "model_name":"combined", "recipe":"gufo", "device":device
                }]
            })
            .to_string()
        };
        for (status, device, load) in [
            ("ok", "gpu|npu", false),
            ("ok", "gpu", true),
            ("degraded", "gpu|npu", true),
            ("ok", "npu gpu", false),
        ] {
            let (attempt, ()) = tokio::join!(runtime.acquire(&requested), async {
                health(&listener, &row(status, device)).await;
                if load {
                    let body = reply(
                        &listener,
                        "/v1/load",
                        "200 OK",
                        r#"{"status":"success","model_name":"combined","recipe":"gufo"}"#,
                        0,
                    )
                    .await;
                    assert_eq!(body, json!({"model_name":"combined"}));
                    health(&listener, &row("ok", "npu|gpu")).await;
                }
            });
            let lease = attempt.unwrap();
            assert_eq!(lease.reload_performed, load);
            assert_eq!(lease.degraded_authority.is_some(), status == "degraded");
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn exact_gemma_candidates_send_and_revalidate_the_selected_backend_and_device() {
    // Candidate execution, not ranking: AMD Vendor (Loom) is covered above.
    for (backend, selector) in [
        ("cuda", Some("GPU-12345678-1234-1234-1234-123456789abc")),
        ("vulkan", Some("Vulkan0")), // AMD
        ("vulkan", Some("Vulkan1")), // NVIDIA
        ("cpu", None),
    ] {
        let mut candidate = profile("Gemma-4-E4B-it-GGUF")
            .with_checkpoint("org/Gemma-4-E4B-it-GGUF:Q4_K_M")
            .with_backend_profile(
                "llamacpp",
                Some(backend.into()),
                Some(if backend == "cpu" { "cpu" } else { "gpu" }.into()),
            );
        candidate.load_options.llamacpp_device = selector.map(str::to_owned);
        let mut effective = json!({"llamacpp_backend":backend});
        if let Some(device) = selector {
            effective["llamacpp_device"] = json!(device);
        }
        let mut load = effective.clone();
        load["model_name"] = json!(candidate.model_id);
        let key = cold_then_warm(&candidate, load, effective).await;
        if selector.is_some() {
            let wrong = serde_json::from_value(json!({
                "model_name":candidate.model_id,"checkpoint":candidate.checkpoint,
                "recipe":"llamacpp","device":"gpu",
                "recipe_options":{"llamacpp_backend":backend,"llamacpp_device":"other"}
            }))
            .unwrap();
            assert!(!health_matches(&[wrong], &key));
        }
    }
}

#[tokio::test]
async fn same_gemma_registration_replaces_only_after_drain() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let id = "Gemma-4-E4B-it-GGUF";
        let checkpoint = "org/Gemma-4-E4B-it-GGUF:Q4_K_M";
        let request = |backend: &str| {
            profile(id)
                .with_checkpoint(checkpoint)
                .with_backend_profile(
                    "llamacpp",
                    Some(backend.into()),
                    Some(if backend == "cpu" { "cpu" } else { "gpu" }.into()),
                )
        };
        let live = |backend: &str| {
            json!({"status":"ok","all_models_loaded":[{
                "model_name":id,"recipe":"llamacpp","checkpoint":checkpoint,
                "device":request(backend).device,"recipe_options":{"llamacpp_backend":backend}
            }]})
            .to_string()
        };
        let ack =
            json!({"status":"success","model_name":id,"recipe":"llamacpp","checkpoint":checkpoint})
                .to_string();
        let mut prior = "cpu";
        for backend in ["cuda", "vulkan", "cpu"] {
            let active = request(prior);
            let current = live(prior);
            let (lease, ()) = tokio::join!(runtime.acquire(&active), health(&listener, &current));
            let lease = lease.unwrap();
            assert!(!lease.reload_performed);
            let next = request(backend);
            let mut switch = Box::pin(runtime.acquire(&next));
            assert!(futures::poll!(&mut switch).is_pending());
            assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
            drop(lease);
            let (new, ()) = tokio::join!(switch, async {
                health(&listener, &current).await;
                let sent = reply(&listener, "/v1/load", "200 OK", &ack, 0).await;
                assert_eq!(sent, json!({"model_name":id,"llamacpp_backend":backend}));
                health(&listener, &live(backend)).await;
            });
            assert!(new.unwrap().reload_performed);
            prior = backend;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn acknowledgement_is_not_proof_of_replacement() {
    timeout(WAIT, async {
        let requested = profile("A").with_backend_profile(
            "llamacpp",
            Some("vulkan".into()),
            Some("gpu".into()),
        );
        let gpu = WARM
            .replace(r#""device":"cpu""#, r#""device":"gpu""#)
            .replace(
                r#""llamacpp_backend":"cpu""#,
                r#""llamacpp_backend":"vulkan""#,
            );
        for after in [
            WARM,
            B,
            r#"{"status":"ok"}"#,
            &gpu.replace("ok", "degraded"),
        ] {
            let (listener, runtime) = fixture().await;
            let (attempt, ()) = tokio::join!(runtime.acquire(&requested), async {
                health(&listener, WARM).await;
                let load = reply(&listener, "/v1/load", "200 OK", ACK, 0).await;
                assert_eq!(load, json!({"model_name":"A","llamacpp_backend":"vulkan"}));
                health(&listener, after).await;
            });
            assert!(attempt.is_err(), "{after}");
            assert!(runtime.active_profile().is_none());
            // The POST settled. A subsequent caller can use new evidence;
            // neither an extra POST nor a fresh serving owner is required.
            let (warm, ()) = tokio::join!(runtime.activate(&requested), health(&listener, &gpu));
            assert!(!warm.unwrap());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelling_post_load_verification_never_publishes_or_loads_twice() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let target =
            profile("A").with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()));
        let cancellation = CancellationToken::new();
        let (attempt, ()) = tokio::join!(
            runtime.acquire_with_cancellation(&target, &cancellation),
            async {
                health(&listener, COLD).await;
                reply(&listener, "/v1/load", "200 OK", ACK, 0).await;
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 15];
                socket.read_exact(&mut request).await.unwrap();
                assert_eq!(&request, b"GET /v1/health ");
                assert!(runtime.active_profile().is_none());
                cancellation.cancel();
            }
        );
        assert!(matches!(attempt, Err(InferenceError::Cancelled)));
        assert!(runtime.active_profile().is_none());
        let (warm, ()) = tokio::join!(runtime.activate(&target), health(&listener, WARM));
        assert!(!warm.unwrap());
    })
    .await
    .unwrap();
}

async fn aliases(listener: &TcpListener, body: &str) {
    no_registration(listener, "story").await;
    let checkpoint = if body.contains("builtin.X") {
        "org/X:Q4"
    } else {
        "org/story:Q4"
    };
    let row = crate::lemonade::model_fixture::row("story", "llamacpp", "chat", checkpoint);
    reply(listener, "/v1/models/story", "200 OK", &row.to_string(), 0).await;
    reply(listener, "/internal/aliases", "200 OK", body, 0).await;
}

fn picker_profile(runtime: &LemonadeRuntime, name: &str, public: &str) -> LemonadeRuntimeProfile {
    use crate::lemonade::{LemonadeServerCatalog, ModelSelector, ProviderFactory, QualityTier};
    // The pin lists the alias as a copy. An unrelated registration can
    // share its checkpoint too, so that field alone cannot prove a name.
    let mut catalog = LemonadeServerCatalog::default();
    for id in ["story", public, "other"] {
        catalog.models.push(crate::lemonade::CatalogModel {
            id: id.into(),
            downloaded: true,
            recipe: "llamacpp".into(),
            checkpoint: "org/story:Q4".into(),
            labels: ["chat".into()].into(),
            ..Default::default()
        });
    }
    let selected = ModelSelector::new(&catalog, &Default::default(), &Default::default())
        .model_by_id(name, QualityTier::Standard)
        .unwrap();
    ProviderFactory::prepare_llm(runtime.connection(), &selected).profile
}

#[tokio::test]
async fn repeated_picker_alias_shares_only_its_verified_slot() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture_with_admin(Some("admin")).await;
        let alias = picker_profile(&runtime, "story", "A");
        let mut warm: Value = serde_json::from_str(WARM).unwrap();
        warm["all_models_loaded"][0]["parallel"] =
            json!({"requests":3,"kv":"per_request","context_tokens":8192});
        let warm = warm.to_string();
        let serve = async || {
            aliases(&listener, ALIASES).await;
            builtin_a(&listener).await;
            health(&listener, &warm).await;
        };
        let (first, ()) = tokio::join!(runtime.acquire(&alias), serve());
        let held = first.unwrap();
        let mut repeat = Box::pin(runtime.acquire(&alias));
        assert!(futures::poll!(&mut repeat).is_pending());
        assert_eq!(runtime.serving.owner().pending_count(), 0);
        let (second, ()) = tokio::join!(repeat, serve());
        assert!(!second.unwrap().reload_performed);

        // A remapped alias can still have the same checkpoint. It must not
        // move the slot to another resident while the first turn is open.
        let (remapped, ()) = tokio::join!(runtime.activate(&alias), async {
            writer_metadata(&listener, "story").await;
            health(&listener, &warm.replace("\"A\"", "\"Writer\"")).await;
        });
        assert!(matches!(
            remapped.unwrap_err().downcast_ref::<InferenceError>(),
            Some(InferenceError::FabricBusy)
        ));
        assert_eq!(runtime.active_profile().unwrap().model_id, "builtin.A");
        drop(held);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cold_picker_alias_reuses_and_releases_only_the_canonical_slot() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture_with_admin(Some("admin")).await;
        let alias = picker_profile(&runtime, "story", "A");
        let (cold, ()) = tokio::join!(runtime.activate(&alias), async {
            aliases(&listener, ALIASES).await;
            builtin_a(&listener).await;
            health(&listener, COLD).await;
            let request = reply(&listener, "/v1/load", "200 OK", ACK, 0).await;
            assert_eq!(request["model_name"], "story");
            health(&listener, WARM).await;
        });
        assert!(cold.unwrap());
        assert_eq!(runtime.active_profile().unwrap().model_id, "builtin.A");
        assert_eq!(alias.model_id, "story");

        let (warm, ()) = tokio::join!(runtime.activate(&alias), async {
            aliases(&listener, ALIASES).await;
            builtin_a(&listener).await;
            health(&listener, WARM).await;
        });
        assert!(!warm.unwrap());
        let canonical = profile("A").with_checkpoint("org/story:Q4");
        let (warm, ()) = tokio::join!(runtime.activate(&canonical), health(&listener, WARM));
        assert!(!warm.unwrap());
        let next = profile("B");
        let (switched, ()) = tokio::join!(runtime.activate(&next), async {
            health(&listener, WARM).await;
            let request = reply(
                &listener,
                "/v1/unload",
                "200 OK",
                r#"{"status":"success","model_name":"builtin.A"}"#,
                0,
            )
            .await;
            assert_eq!(request, json!({"model_name":"builtin.A"}));
            reply(
                &listener,
                "/v1/load",
                "200 OK",
                r#"{"status":"success","model_name":"B"}"#,
                0,
            )
            .await;
            health(&listener, B).await;
        });
        assert!(switched.unwrap());
        assert_eq!(runtime.active_profile().unwrap().model_id, "B");
    })
    .await
    .unwrap();
}

const WRITER: &str = r#"{"id":"Writer","labels":["chat"],"object":"model","owned_by":"lemonade","checkpoint":"org/story:Q4","recipe":"llamacpp","downloaded":true,"source":"huggingface"}"#;
const STORY: &str =
    r#"{"aliases":[{"alias":"story","target":"Writer","downloaded":true,"recipe":"llamacpp"}]}"#;

async fn builtin_a(listener: &TcpListener) {
    for prefix in ["user", "extra"] {
        reply(
            listener,
            &format!("/v1/models/{prefix}.A"),
            "404 Not Found",
            "{}",
            0,
        )
        .await;
    }
    reply(
        listener,
        "/v1/models/builtin.A",
        "200 OK",
        &WRITER.replace("Writer", "A"),
        0,
    )
    .await;
}

async fn writer_metadata(listener: &TcpListener, name: &str) {
    if name == "story" {
        aliases(listener, STORY).await;
    }
    reply(listener, "/v1/models/user.Writer", "200 OK", WRITER, 0).await;
    if name == "Writer" {
        reply(listener, "/v1/models/Writer", "200 OK", WRITER, 0).await;
    }
}

async fn no_registration(listener: &TcpListener, name: &str) {
    for namespace in ["user", "extra", "builtin"] {
        reply(
            listener,
            &format!("/v1/models/{namespace}.{name}"),
            "404 Not Found",
            "{}",
            0,
        )
        .await;
    }
}

#[tokio::test]
async fn registered_picker_reuses_public_health_and_releases_the_canonical_slot() {
    timeout(WAIT, async {
        // canonical_for_request rewrites only aliases. Health always uses
        // the winning public id, including after loading via an alias.
        let warm = WARM.replace("\"A\"", "\"Writer\"");
        for (selected, reply_name) in [("story", "user.Writer"), ("Writer", "Writer")] {
            let (listener, runtime) = fixture_with_admin(Some("admin")).await;
            let requested = picker_profile(&runtime, selected, "Writer");
            let (cold, ()) = tokio::join!(runtime.activate(&requested), async {
                writer_metadata(&listener, selected).await;
                health(&listener, COLD).await;
                let ack = ACK.replace("\"A\"", &format!("\"{reply_name}\""));
                let request = reply(&listener, "/v1/load", "200 OK", &ack, 0).await;
                assert_eq!(request["model_name"], selected);
                health(&listener, &warm).await;
            });
            assert!(cold.unwrap());
            assert_eq!(runtime.active_profile().unwrap().model_id, "user.Writer");

            for name in ["story", "user.Writer", "Writer"] {
                let target = profile(name).with_checkpoint("org/story:Q4");
                let (reused, ()) = tokio::join!(runtime.activate(&target), async {
                    writer_metadata(&listener, name).await;
                    health(&listener, &warm).await;
                });
                assert!(!reused.unwrap(), "{name}");
                assert_eq!(runtime.active_profile().unwrap().model_id, "user.Writer");
            }
            let next = profile("B");
            let (switched, ()) = tokio::join!(runtime.activate(&next), async {
                health(&listener, &warm).await;
                let unload = reply(
                    &listener,
                    "/v1/unload",
                    "200 OK",
                    r#"{"status":"success","model_name":"user.Writer"}"#,
                    0,
                )
                .await;
                assert_eq!(unload, json!({"model_name":"user.Writer"}));
                reply(
                    &listener,
                    "/v1/load",
                    "200 OK",
                    r#"{"status":"success","model_name":"B"}"#,
                    0,
                )
                .await;
                health(&listener, B).await;
            });
            assert!(switched.unwrap());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn shadowed_builtin_alias_cannot_reuse_or_displace_the_active_chat_slot() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture_with_admin(Some("admin")).await;
        let winner = json!({
            "model_name":"X", "recipe":"llamacpp", "checkpoint":"/models/X.gguf"
        });
        let builtin = json!({
            "model_name":"builtin.X", "recipe":"llamacpp", "checkpoint":"org/X:Q4"
        });
        let warm = json!({"status":"ok","max_models":{"llm":2},
            "all_models_loaded":[winner]})
        .to_string();
        let both = json!({"status":"ok","max_models":{"llm":2},
            "all_models_loaded":[winner,builtin]})
        .to_string();
        let metadata = async |alias: bool| {
            if alias {
                aliases(&listener, &ALIASES.replace("\"A\"", "\"builtin.X\"")).await;
            }
            let row = json!({"id":"builtin.X","labels":["chat"],"recipe":"llamacpp","checkpoint":"org/X:Q4",
                "downloaded":true,"source":"huggingface"});
            reply(
                &listener,
                "/v1/models/builtin.X",
                "200 OK",
                &row.to_string(),
                0,
            )
            .await;
        };
        let reject_alias = async |health_body: &str, active: &str| {
            let alias = profile("story").with_checkpoint("org/X:Q4");
            let (result, ()) = tokio::join!(runtime.activate(&alias), async {
                metadata(true).await;                let _ = health_body;
            });
            assert!(matches!(
                result.unwrap_err().downcast_ref::<InferenceError>(),
                Some(InferenceError::CapabilityUnavailable { .. })
            ));
            assert_eq!(runtime.active_profile().unwrap().model_id, active);
        };

        // Direct qualification survives loading, unlike the alias rewrite.
        let selected = profile("builtin.X").with_checkpoint("org/X:Q4");
        let (cold, ()) = tokio::join!(runtime.activate(&selected), async {
            metadata(false).await;            health(&listener, &warm).await;
            let ack = json!({"status":"success","model_name":"builtin.X","recipe":"llamacpp",
                "checkpoint":"org/X:Q4"});
            let load = reply(&listener, "/v1/load", "200 OK", &ack.to_string(), 0).await;
            assert_eq!(load["model_name"], "builtin.X");
            health(&listener, &both).await;
        });
        assert!(cold.unwrap());
        reject_alias(&both, "builtin.X").await;

        let imported = profile("X").with_checkpoint("/models/X.gguf");
        let (reused, ()) = tokio::join!(runtime.activate(&imported), async {
            health(&listener, &both).await;
            let ack = r#"{"status":"success","model_name":"builtin.X"}"#;
            let unload = reply(&listener, "/v1/unload", "200 OK", ack, 0).await;
            assert_eq!(unload, json!({"model_name":"builtin.X"}));
            health(&listener, &warm).await;
        });
        assert!(!reused.unwrap());
        reject_alias(&warm, "X").await;
        let (again, ()) = tokio::join!(runtime.activate(&imported), health(&listener, &warm));
        assert!(!again.unwrap());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn registered_picker_refusal_settles_only_the_pinned_wire_name() {
    timeout(WAIT, async {
        let pinned = r#"{"status":"ok","all_models_loaded":[{"model_name":"B","recipe":"llamacpp","pinned":true}]}"#;
        for (selected, refused, trusted) in [
            ("story", "user.Writer", true),
            ("Writer", "Writer", true),
            ("Writer", "user.Writer", false),
            ("story", "Writer", false),
        ] {
            let (listener, runtime) = fixture_with_admin(Some("admin")).await;
            let target = picker_profile(&runtime, selected, "Writer");
            let (result, ()) = tokio::join!(runtime.activate(&target), async {
                writer_metadata(&listener, selected).await;                health(&listener, pinned).await;
                let body = model_refusal(refused, "slots_pinned_error", PINNED);
                let request = reply(&listener, "/v1/load", "409 Conflict", &body, 0).await;
                assert_eq!(request["model_name"], selected);
            });
            assert!(runtime.active_profile().is_none());
            let error = format!("{:#}", result.unwrap_err());
            assert_eq!(error.contains("409 slots_pinned_error"), trusted, "{error}");
            let b = profile("B");
            let (warm, ()) = tokio::join!(runtime.activate(&b), health(&listener, pinned));
            assert!(!warm.unwrap());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn registered_picker_requires_verified_mapping_for_both_outcomes() {
    timeout(WAIT, async {
        for (row, reply_id) in [
            (WRITER.replace("\"Writer\"", "\"other\""), "user.Writer"),
            (
                WRITER.replace("\"Writer\"", "\"user.Writer\""),
                "user.Writer",
            ),
            (
                WRITER.replace("org/story:Q4", "org/other:Q4"),
                "user.Writer",
            ),
            (WRITER.replace("llamacpp", "flm"), "user.Writer"),
            (WRITER.replace("true", "false"), "user.Writer"),
            ("{}".to_owned(), "user.Writer"),
            (WRITER.to_owned(), "user.other"),
            (WRITER.to_owned(), "extra.Writer"),
        ] {
            for (status, body) in [
                ("200 OK", ACK.replace("\"A\"", &format!("\"{reply_id}\""))),
                (
                    "409 Conflict",
                    model_refusal(reply_id, "slots_pinned_error", PINNED),
                ),
            ] {
                let (listener, runtime) = fixture_with_admin(Some("admin")).await;
                let target = profile("story").with_checkpoint("org/story:Q4");
                let (result, ()) = tokio::join!(runtime.activate(&target), async {
                    aliases(&listener, STORY).await;
                    reply(&listener, "/v1/models/user.Writer", "200 OK", &row, 0).await;
                    if row == WRITER {
                        health(&listener, COLD).await;
                        reply(&listener, "/v1/load", status, &body, 0).await;
                    }
                });
                assert!(result.is_err(), "{row} / {body}");
                assert!(runtime.active_profile().is_none());
                if row == WRITER {
                    assert_warm_recovery(&listener, &runtime).await;
                } else {
                    assert!(matches!(
                        result.unwrap_err().downcast_ref::<InferenceError>(),
                        Some(InferenceError::CapabilityUnavailable { .. })
                    ));
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn alias_chain_refusal_must_name_the_resolved_model() {
    timeout(WAIT, async {
        let mapping = json!({"aliases":[
            {"alias":"story","target":"writer","downloaded":false,"recipe":"llamacpp"},
            {"alias":"writer","target":"A","downloaded":true,"recipe":"llamacpp"}
        ]})
        .to_string();
        for requested in ["A", "writer", "other"] {
            let (listener, runtime) = fixture_with_admin(Some("admin")).await;
            let alias = profile("story").with_checkpoint("org/story:Q4");
            let (result, ()) = tokio::join!(runtime.activate(&alias), async {
                aliases(&listener, &mapping).await;
                builtin_a(&listener).await;
                health(&listener, B).await;
                let body = model_refusal(requested, "slots_pinned_error", PINNED);
                reply(&listener, "/v1/load", "409 Conflict", &body, 0).await;
            });
            assert!(result.is_err());
            assert!(runtime.active_profile().is_none());
            let error = format!("{:#}", result.unwrap_err());
            assert_eq!(
                error.contains("409 slots_pinned_error"),
                requested == "A",
                "{error}"
            );
            assert_warm_recovery(&listener, &runtime).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unrelated_or_unverified_alias_acknowledgements_do_not_activate() {
    timeout(WAIT, async {
        for (mapping, ack) in [
            (ALIASES.to_owned(), ACK.replace("\"A\"", "\"other\"")),
            (
                ALIASES.to_owned(),
                ACK.replace(
                    "\"model_name\":",
                    "\"model_name\":\"other\",\"model_name\":",
                ),
            ),
            (ALIASES.to_owned(), ACK.replace("org/story:Q4", "other:Q4")),
            (ALIASES.to_owned(), ACK.replace("llamacpp", "flm")),
            (
                ALIASES.to_owned(),
                r#"{"status":"success","model_name":"A"}"#.to_owned(),
            ),
            (r#"{"aliases":[]}"#.to_owned(), ACK.to_owned()),
            (
                r#"{"aliases":[]}"#.to_owned(),
                ACK.replace("\"A\"", "\"user.Writer\""),
            ),
            (
                r#"{"aliases":[]}"#.to_owned(),
                r#"{"status":"success"}"#.to_owned(),
            ),
            (
                ALIASES.replacen('{', r#"{"error":"bad","#, 1),
                ACK.to_owned(),
            ),
            (ALIASES.replace("\"A\"", "\"story\""), ACK.to_owned()),
            (ALIASES.replace("true", "false"), ACK.to_owned()),
            (ALIASES.replace("llamacpp", "flm"), ACK.to_owned()),
        ] {
            let (listener, runtime) = fixture_with_admin(Some("admin")).await;
            let alias = profile("story").with_checkpoint("org/story:Q4");
            let (result, ()) = tokio::join!(runtime.activate(&alias), async {
                aliases(&listener, &mapping).await;
                if mapping == ALIASES {
                    builtin_a(&listener).await;
                    health(&listener, COLD).await;
                    reply(&listener, "/v1/load", "200 OK", &ack, 0).await;
                }
            });
            assert!(result.is_err(), "{mapping} / {ack}");
            assert!(runtime.active_profile().is_none());
            if mapping == ALIASES {
                assert_warm_recovery(&listener, &runtime).await;
            } else {
                assert!(matches!(
                    result.unwrap_err().downcast_ref::<InferenceError>(),
                    Some(InferenceError::CapabilityUnavailable { .. })
                ));
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn external_eviction_skips_unload_and_reuses_the_warm_replacement() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        for (model, snapshot) in [("A", A), ("B", B)] {
            let target = profile(model);
            let (result, ()) = tokio::join!(runtime.activate(&target), health(&listener, snapshot));
            assert!(!result.unwrap());
            assert_eq!(runtime.active_profile().unwrap().model_id, model);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn raced_eviction_only_retires_the_correlated_slot() {
    timeout(WAIT, async {
        for name in ["A", "unrelated"] {
            let (listener, runtime) = fixture().await;
            let a = profile("A");
            let b = profile("B");
            let (first, ()) = tokio::join!(runtime.activate(&a), health(&listener, A));
            assert!(!first.unwrap());
            let (result, ()) = tokio::join!(runtime.activate(&b), async {
                health(&listener, A).await;
                let body = json!({"error":format!("Model not loaded: {name}")});
                let request = reply(
                    &listener,
                    "/v1/unload",
                    "404 Not Found",
                    &body.to_string(),
                    0,
                )
                .await;
                assert_eq!(request, json!({"model_name":"A"}));
                if name == "A" {
                    let load = reply(
                        &listener,
                        "/v1/load",
                        "200 OK",
                        r#"{"status":"success","model_name":"B"}"#,
                        0,
                    )
                    .await;
                    assert_eq!(load["model_name"], "B");
                    health(&listener, B).await;
                }
            });
            if name == "A" {
                assert!(result.unwrap());
                assert_eq!(runtime.active_profile().unwrap().model_id, "B");
            } else {
                assert!(result.is_err());
                assert_eq!(runtime.active_profile().unwrap().model_id, "A");
                assert_warm_recovery(&listener, &runtime).await;
            }
        }
    })
    .await
    .unwrap();
}

async fn assert_warm_recovery(listener: &TcpListener, runtime: &Arc<LemonadeRuntime>) {
    let b = profile("B");
    let (warm, ()) = tokio::join!(runtime.activate(&b), health(listener, B));
    assert!(!warm.unwrap());
    assert_eq!(runtime.active_profile().unwrap().model_id, "B");
}

#[tokio::test]
async fn complete_backend_argument_refusal_allows_a_permitted_load() {
    timeout(WAIT, async {
        let (listener, runtime) = fixture().await;
        let mut restricted = profile("A");
        restricted.load_options.ctx_size = Some(4096); // adds llama.cpp arguments
        let (refused, ()) = tokio::join!(runtime.activate(&restricted), async {
            health(&listener, COLD).await;
            let request = reply(&listener, "/v1/load", "403 Forbidden", ADMIN, 0).await;
            assert_eq!(request["llamacpp_args"], "--ubatch-size 4096");
        });
        assert!(format!("{:#}", refused.unwrap_err()).contains("admin_required"));
        assert!(runtime.active_profile().is_none());
        let permitted = profile("B");
        let (result, ()) = tokio::join!(runtime.activate(&permitted), async {
            health(&listener, COLD).await;
            let request = reply(
                &listener,
                "/v1/load",
                "200 OK",
                r#"{"status":"success","model_name":"B"}"#,
                0,
            )
            .await;
            assert_eq!(request, json!({"model_name":"B"}));
            health(&listener, B).await;
        });
        assert!(result.unwrap());
        assert_eq!(runtime.active_profile().unwrap().model_id, "B");
    })
    .await
    .unwrap();
}

const PINNED: &str = "All loaded models of type llm are pinned. Unload a model first.";

fn model_refusal(model: &str, code: &str, message: &str) -> String {
    json!({"error": {
        "type": code, "code": code, "param": "model", "requested_model": model, "message": message
    }})
    .to_string()
}

#[tokio::test]
async fn settled_model_refusals_preserve_the_warm_pinned_slot() {
    timeout(WAIT, async {
        let pinned = r#"{"status":"ok","all_models_loaded":[{"model_name":"A","recipe":"llamacpp","pinned":true}]}"#;
        for (status, model, code, message) in [
            ("409 Conflict", "B", "slots_pinned_error", PINNED),
            ("404 Not Found", "user.gone", "model_not_found", "Model 'user.gone' was not found. Available models include: 'A'. Use 'lemonade list' or GET /api/v1/models?show_all=true to see all available models."),
            ("404 Not Found", "B", "model_not_supported", "Model 'B' is not available on this system. No NPU."),
            ("409 Conflict", "B", "router_residency_conflict", "Routing residency conflict: cannot evict A"),
            ("400 Bad Request", "B", "model_load_refused", "Model load refused: unsupported GGUF type"),
        ] {
            let (listener, runtime) = fixture().await;
            let target = profile(model);
            let (refused, ()) = tokio::join!(runtime.activate(&target), async {
                health(&listener, pinned).await;
                let body = model_refusal(model, code, message);
                let request = reply(&listener, "/v1/load", status, &body, 0).await;
                assert_eq!(request, json!({"model_name":model}));
            });
            assert!(format!("{:#}", refused.unwrap_err()).contains(code));
            assert!(runtime.active_profile().is_none());
            let a = profile("A");
            let (result, ()) = tokio::join!(runtime.activate(&a), health(&listener, pinned));
            assert!(!result.unwrap());
            assert_eq!(runtime.active_profile().unwrap().model_id, "A");
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ambiguous_load_errors_fail_only_the_current_activation() {
    timeout(WAIT, async {
        let gone = model_refusal("A", "model_not_found", "Model 'A' was not found.");
        let pinned = model_refusal("A", "slots_pinned_error", PINNED);
        for (status, body, missing, args) in [
            ("404 Not Found", gone.clone(), 1, false),
            ("409 Conflict", pinned.clone(), 1, false),
            ("409 Conflict", pinned.replace("\"A\"", "\"B\""), 0, false),
            ("404 Not Found", gone.replace("\"A\"", "\"B\""), 0, false),
            ("409 Conflict", gone.clone(), 0, false),
            ("500 Internal Server Error", pinned.clone(), 0, false),
            (
                "404 Not Found",
                gone.replacen("model_not_found", "model_load_error", 1),
                0,
                false,
            ),
            (
                "409 Conflict",
                pinned.replace("\"model\"", "\"backend\""),
                0,
                false,
            ),
            ("409 Conflict", pinned.replace(PINNED, ""), 0, false),
            (
                "409 Conflict",
                pinned.replace(
                    PINNED,
                    &"x".repeat(crate::lemonade::client::MAX_ERROR_BODY_BYTES),
                ),
                0,
                false,
            ),
            (
                "404 Not Found",
                gone.replacen('{', r#"{"status":"success","#, 1),
                0,
                false,
            ),
            (
                "500 Internal Server Error",
                model_refusal("A", "model_load_error", "Failed to load model 'A'"),
                0,
                false,
            ),
            ("403 Forbidden", ADMIN.to_owned(), 1, true), // valid JSON, incomplete HTTP
            ("500 Internal Server Error", ADMIN.to_owned(), 0, true),
            ("403 Forbidden", ADMIN.to_owned(), 0, false),
            (
                "403 Forbidden",
                ADMIN.replace("Admin authorization", "Unexpected failure"),
                0,
                true,
            ),
            (
                "403 Forbidden",
                ADMIN.replace("invalid_request_error", "server_error"),
                0,
                true,
            ),
            (
                "403 Forbidden",
                ADMIN.replace(r#""code":"#, r#""code":"bad","code":"#),
                0,
                true,
            ),
            (
                "403 Forbidden",
                ADMIN.replace("admin_required", "backend_failed"),
                0,
                true,
            ),
            (
                "403 Forbidden",
                ADMIN.replacen('{', r#"{"status":"success","#, 1),
                0,
                true,
            ),
        ] {
            let (listener, runtime) = fixture().await;
            let mut requested = profile("A");
            requested.load_options.llamacpp_args = args.then(|| "--batch-size 256".into());
            let (result, ()) = tokio::join!(runtime.activate(&requested), async {
                health(&listener, COLD).await;
                reply(&listener, "/v1/load", status, &body, missing).await;
            });
            assert!(result.is_err());
            assert!(runtime.active_profile().is_none());
            assert_warm_recovery(&listener, &runtime).await;
        }
    })
    .await
    .unwrap();
}
