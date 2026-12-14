//! Disposable model endpoint for ordinary HTTP fixtures. Keep the scripted
//! admission, load and response exchanges on the very same listener.
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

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

pub fn direct(path: &str, recipe: &str, label: &str) -> Option<Value> {
    let id = path.strip_prefix("/v1/models/")?;
    Some(row(
        id.strip_prefix("user.").unwrap_or(id),
        recipe,
        label,
        "weights",
    ))
}
