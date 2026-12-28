//! Test fixtures for the owned runner and ordinary HTTP tests. Keep the scripted
//! admission, load and response exchanges on the very same listener.
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// Use the runner's authenticated connection, not an external service.
#[cfg(target_os = "linux")]
pub async fn owned_connection() -> Option<std::sync::Arc<super::LemonadeConnection>> {
    use super::{LemonadeConnection, LemonadeOwnership};
    use std::env::var;

    let url = crate::test_helpers::require_integration_url!(None);
    if var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
        eprintln!("SKIP: proof requires the owned Make fixture");
        return None;
    }
    let pid = var("UFORGE_TEST_OWNED_LEMOND_PID")
        .unwrap()
        .parse()
        .unwrap();
    let connection = LemonadeConnection::with_credentials(
        &url,
        LemonadeOwnership::Embedded,
        var("LEMONADE_API_KEY").ok(),
        var("LEMONADE_ADMIN_API_KEY").ok(),
        Default::default(),
    )
    .unwrap()
    .with_owned_router_pid(Some(pid));
    Some(std::sync::Arc::new(connection))
}

/// Ordinary Standard route for the owned graph and document evidence tests.
/// Trace the concrete provider after activation, without changing dispatch.
#[cfg(target_os = "linux")]
pub async fn standard_embeddings(
    connection: std::sync::Arc<super::LemonadeConnection>,
) -> anyhow::Result<
    Option<(
        String,
        crate::queue::InferenceQueue,
        super::embedding::EmbeddingTrace,
    )>,
> {
    use super::{
        Capability, LemonadeServerCatalog, ModelSelector, ProviderFactory, ProviderSlot,
        QualityTier, embedding::EmbeddingTrace,
    };
    use crate::{AppConfig, queue::InferenceQueueBuilder};
    use std::sync::Arc;

    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    let config = AppConfig::default();
    let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
    let Some(model) = selector.select_embedding_models().into_iter().find(|m| {
        m.quality_tier == QualityTier::Standard
            && m.checkpoint == "ggml-org/embeddinggemma-300M-GGUF:Q8_0"
            && m.backend.as_deref() == Some("cpu")
            && catalog.has_installed_backend("llamacpp", "cpu")
    }) else {
        return Ok(None);
    };
    let mut built =
        ProviderFactory::build_with_connection(&model, Capability::Embedding, connection, 1, &[])
            .await?;
    let ProviderSlot::Embedding(provider) = &built.provider else {
        anyhow::bail!("expected an embedding provider");
    };
    let trace = EmbeddingTrace::default();
    let provider = provider
        .as_lemonade()
        .unwrap()
        .clone()
        .with_trace(trace.clone());
    built.provider = ProviderSlot::Embedding(Arc::new(provider));
    let queue = InferenceQueueBuilder::new().with_provider(built).build();
    Ok(Some((model.model_id, queue, trace)))
}

pub fn row(id: &str, recipe: &str, label: &str, checkpoint: &str) -> Value {
    json!({"id": id, "recipe": recipe, "labels":[label], "checkpoint": checkpoint,
        "source":"huggingface", "downloaded":true, "components":[]})
}

/// Serve fixture metadata until the next explicitly scripted request.
pub async fn accept(listener: &TcpListener, metadata: impl Fn(&str) -> Option<Value>) -> TcpStream {
    loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = [0; 4096];
        let path = loop {
            let n = socket.peek(&mut bytes).await.unwrap();
            assert!(n > 0);
            if bytes[..n].contains(&b'\n') {
                let line = std::str::from_utf8(&bytes[..n]).unwrap_or_default();
                let Some(path) = line
                    .strip_prefix("GET ")
                    .and_then(|s| s.split_whitespace().next())
                else {
                    return socket;
                };
                break path.to_string();
            }
            assert!(n < bytes.len());
            tokio::task::yield_now().await;
        };
        let Some(body) = metadata(&path) else {
            return socket;
        };
        let mut headers = Vec::new();
        while !headers.windows(4).any(|w| w == b"\r\n\r\n") {
            assert_ne!(socket.read_buf(&mut headers).await.unwrap(), 0);
        }
        let status = if body.is_null() {
            "404 Not Found"
        } else {
            "200 OK"
        };
        let body = body.to_string();
        socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    }
}

pub async fn read_request(mut socket: TcpStream, path: &str) -> (TcpStream, Value) {
    let mut bytes = Vec::new();
    loop {
        assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        if let Some(end) = bytes.windows(4).position(|line| line == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            assert_eq!(headers.split_whitespace().nth(1).unwrap(), path);
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map(|size| size.parse::<usize>().unwrap())
                .unwrap_or_default();
            if length == 0 {
                return (socket, Value::Null);
            }
            if bytes.len() >= end + 4 + length {
                return (socket, serde_json::from_slice(&bytes[end + 4..]).unwrap());
            }
        }
    }
}

pub fn direct(path: &str, recipe: &str, label: &str) -> Option<Value> {
    let id = path.strip_prefix("/v1/models/")?;
    Some(row(
        id.strip_prefix("user.").unwrap_or(id),
        recipe,
        label,
        "weights",
    ))
}
