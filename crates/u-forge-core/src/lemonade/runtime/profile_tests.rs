//! Ordinary management requests under a real generation grant. Isolate each
//! owner so intentional uncertainty cannot fence other tests.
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

async fn fixture() -> (TcpListener, Arc<LemonadeRuntime>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = LemonadeConnection::with_credentials(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        LemonadeOwnership::External,
        Some("ordinary".into()),
        None,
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
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut bytes = Vec::new();
    let request = loop {
        assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        if let Some(end) = bytes.windows(4).position(|line| line == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            assert_eq!(headers.split_whitespace().nth(1).unwrap(), path);
            assert!(
                headers
                    .lines()
                    .any(|h| h == "authorization: bearer ordinary")
            );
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
    socket.write_all(format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + missing
    ).as_bytes()).await.unwrap();
    request
}

async fn health(listener: &TcpListener, body: &str) {
    reply(listener, "/v1/health", "200 OK", body, 0).await;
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
                }
            });
            if name == "A" {
                assert!(result.unwrap());
                assert_eq!(runtime.active_profile().unwrap().model_id, "B");
            } else {
                assert!(result.is_err());
                assert_eq!(runtime.active_profile().unwrap().model_id, "A");
                assert_fenced(&runtime).await;
            }
        }
    })
    .await
    .unwrap();
}

async fn assert_fenced(runtime: &Arc<LemonadeRuntime>) {
    assert!(matches!(
        runtime
            .acquire_with_cancellation(&profile("B"), &CancellationToken::new())
            .await,
        Err(InferenceError::FabricUncertain)
    ));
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
        });
        assert!(result.unwrap());
        assert_eq!(runtime.active_profile().unwrap().model_id, "B");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ambiguous_load_errors_still_fence() {
    timeout(WAIT, async {
        for (status, body, missing, args) in [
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
            assert_fenced(&runtime).await;
        }
    })
    .await
    .unwrap();
}
