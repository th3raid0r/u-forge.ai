use std::{cell::Cell, net::SocketAddr, time::Duration};

use hyper::Method;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

use super::*;
use crate::lemonade::{
    LemonadeConnection, LemonadeOwnership, LemonadeTimeouts,
    owned_http::Credential,
    vulkan_chat::{MAX_TOKENS, MODEL, chat_body, frames::FINGERPRINT},
};

const CHECKPOINT: &str = "/fixture.gguf";
const IO: Duration = Duration::from_secs(5);

async fn request(listener: &TcpListener) -> PreparedRequest {
    let conn = LemonadeConnection::with_credentials(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        LemonadeOwnership::Embedded,
        Some("fixture".into()),
        Some("separate-admin".into()),
        LemonadeTimeouts::default(),
    )
    .unwrap();
    PreparedRequest::connect(
        &conn,
        None,
        Method::POST,
        "/chat/completions",
        chat_body("fixture prompt").unwrap(),
        Credential::Inference,
    )
    .await
    .unwrap()
}

fn reading(ns: u64) -> (u32, ComputeSample) {
    (3, ComputeSample { client: 5, ns })
}

fn sse(tail: &str) -> String {
    format!(
        "data: {{\"model\":\"{CHECKPOINT}\",\"id\":\"same-id\",\"object\":\"chat.completion.chunk\",\"system_fingerprint\":\"{FINGERPRINT}\",{tail}}}\n\n"
    )
}

async fn send_text(listener: &TcpListener) -> TcpStream {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "POST /v1/chat/completions HTTP/1.1\r\n");
    let mut len = None;
    let mut bearer = None;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length: ") {
            len = Some(value.trim().parse::<usize>().unwrap());
        }
        if let Some(value) = line.strip_prefix("authorization: ") {
            assert!(bearer.replace(value.trim().to_owned()).is_none());
        }
    }
    assert_eq!(bearer.as_deref(), Some("Bearer fixture"));
    let mut request = vec![0; len.unwrap()];
    reader.read_exact(&mut request).await.unwrap();
    let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
    assert_eq!(request["model"], MODEL);
    assert_eq!(request["stream"], true);
    assert_eq!(request["max_tokens"], MAX_TOKENS);
    assert_eq!(
        request["messages"],
        json!([{"role":"user", "content":"fixture prompt"}])
    );
    let mut socket = reader.into_inner();
    let text = sse(r#""choices":[{"index":0,"finish_reason":null,"delta":{"content":"answer"}}]"#);
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:X}\r\n{text}\r\n",
                text.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    socket
}

async fn send_terminal(mut socket: TcpStream, final_chunk: bool) {
    let finish = sse(r#""choices":[{"index":0,"finish_reason":"stop","delta":{}}]"#);
    let usage =
        sse(r#""choices":[],"usage":{"prompt_tokens":37,"completion_tokens":1,"total_tokens":38}"#);
    let body = format!("{finish}{usage}data: [DONE]\n\n");
    let end = if final_chunk { "0\r\n\r\n" } else { "" };
    socket
        .write_all(format!("{:X}\r\n{body}\r\n{end}", body.len()).as_bytes())
        .await
        .unwrap();
    socket.shutdown().await.unwrap();
}

#[tokio::test]
async fn unrelated_accepted_idle_socket_cannot_supply_caller_evidence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let (idle, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
    let idle = idle.unwrap();
    let (_accepted, peer) = accepted.unwrap();
    assert_eq!(peer, idle.local_addr().unwrap());
    let discard = Discard::new();
    let check = observe(
        request(&listener).await,
        CHECKPOINT,
        &discard,
        || {
            check_sole_caller(std::process::id(), address)?;
            panic!("must not sample compute with an unrelated accepted socket");
        },
        || panic!("must not sample at terminal"),
        async || Ok(()),
    );
    let serve = async {
        let mut active = send_text(&listener).await;
        assert_eq!(active.read(&mut [0]).await.unwrap(), 0);
    };
    let (result, ()) = timeout(IO, async { tokio::join!(check, serve) })
        .await
        .unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "missing or ambiguous caller-to-router sockets"
    );
}

#[tokio::test]
async fn abandoned_exchange_cannot_use_a_later_exchanges_terminal_or_compute() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let counter = Cell::new(42);
    let (sampled, first) = oneshot::channel();
    let serve = async {
        let mut socket = send_text(&listener).await;
        // A sent text and nothing else. Its client must close on abandonment.
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
    };
    let discard = Discard::new();
    let abandon = async {
        let check = observe(
            request(&listener).await,
            CHECKPOINT,
            &discard,
            || Ok(reading(counter.get())),
            || panic!("an abandoned exchange has no final sample"),
            async || {
                sampled.send(()).unwrap();
                Ok(())
            },
        );
        tokio::pin!(check);
        tokio::select! {
            terminal = &mut check => panic!("A returned without a terminal: {terminal:?}"),
            result = first => result.unwrap(),
        }
    };
    timeout(IO, async { tokio::join!(abandon, serve) })
        .await
        .unwrap();

    // B has a valid terminal (even the same SSE id) but its first-text
    // sample includes all the later work; importing A's baseline would pass.
    counter.set(56);
    for (increase, final_chunk, cancel) in [
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let discard = Discard::new();
        let (sampled, first) = oneshot::channel();
        let serve = async {
            let socket = send_text(&listener).await;
            first.await.unwrap();
            if increase {
                counter.set(counter.get() + 14);
            }
            if cancel {
                discard.cancel();
            }
            send_terminal(socket, final_chunk).await;
        };
        let check = observe(
            request(&listener).await,
            CHECKPOINT,
            &discard,
            || Ok(reading(counter.get())),
            || Ok(reading(counter.get())),
            async || {
                sampled.send(()).unwrap();
                Ok(())
            },
        );
        let (result, ()) = timeout(IO, async { tokio::join!(check, serve) })
            .await
            .unwrap();
        match (increase, final_chunk) {
            (false, true) => assert_eq!(
                result.unwrap_err().to_string(),
                "no positive compute delta for the bound rendering client"
            ),
            (true, false) => assert!(result.unwrap_err().downcast_ref::<hyper::Error>().is_some()),
            (true, true) => assert_eq!(
                result.unwrap(),
                (if cancel { "" } else { "answer" }.into(), (37, 1))
            ),
            _ => unreachable!(),
        }
    }
}

#[test]
fn framing_requires_one_explicit_chunked_http1_sse_body() {
    let mut h = header::HeaderMap::new();
    h.insert(header::CONTENT_TYPE, "text/event-stream".parse().unwrap());
    assert!(check_framing(StatusCode::OK, Version::HTTP_11, &h).is_err());
    h.insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
    check_framing(StatusCode::OK, Version::HTTP_11, &h).unwrap();
    assert!(check_framing(StatusCode::OK, Version::HTTP_10, &h).is_err());
    h.append(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
    assert!(check_framing(StatusCode::OK, Version::HTTP_11, &h).is_err());
    h.remove(header::TRANSFER_ENCODING);
    h.insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
    h.insert(header::CONTENT_LENGTH, "48".parse().unwrap());
    assert!(check_framing(StatusCode::OK, Version::HTTP_11, &h).is_err());
}

#[test]
fn positive_compute_requires_same_amdgpu_client_and_engine() {
    let before = format!(
        "drm-driver:\tamdgpu\ndrm-client-id:\t5\ndrm-pdev:\t{PCI}\ndrm-engine-compute:\t42 ns\n"
    );
    let sample = ComputeSample::parse(&before).unwrap();
    let after = before.replace("42 ns", "56 ns");
    assert_eq!(
        ComputeSample::parse(&after)
            .unwrap()
            .work_since(sample)
            .unwrap(),
        14
    );
    for unbound in [
        after.replace(PCI, "0000:c4:00.0"),
        after.replace("compute", "gfx"),
        after.replace("56 ns", "56 us"),
        format!("{after}drm-engine-compute: 99 ns\n"),
    ] {
        assert!(ComputeSample::parse(&unbound).is_err());
    }
    for no_delta in [
        before.clone(),
        before.replace("42 ns", "41 ns"),
        after.replace("id:\t5", "id:\t6"),
    ] {
        assert!(
            ComputeSample::parse(&no_delta)
                .unwrap()
                .work_since(sample)
                .is_err()
        );
    }
}
