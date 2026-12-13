//! Only run through `make test-owned-chat`: two checksum-pinned archives and
//! a cached, reflinked GGUF, with no endpoint from the ambient environment.
use std::{
    fs,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

use super::*;
use crate::lemonade::{
    ChatEvent, ChatMessage, LemonadeConnection, LemonadeOwnership, LemonadeTimeouts,
    ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel,
};

const MODEL: &str = "owned-chat-fixture";
const WATCHDOG: Duration = Duration::from_secs(90);

async fn launch(binary: &Path, cache: &Path) -> Arc<EmbeddedLemonade> {
    fs::create_dir_all(cache).unwrap();
    let websocket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let websocket_port = websocket.local_addr().unwrap().port();
    fs::write(
        cache.join("config.json"),
        json!({
            "host":"127.0.0.1", "broadcast":false, "offline":true,
            "no_fetch_executables":true, "websocket_port":websocket_port,
            "extra_models_dir":cache.join("local"),
            "models_dir":cache.join("models"),
            "telemetry":{"enabled":false},
        })
        .to_string(),
    )
    .unwrap();
    // Pick an ephemeral candidate. The launcher still verifies the real
    // listener; do not adopt an instance that wins a bind race.
    let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop((reservation, websocket));
    EmbeddedLemonade::launch_from(
        binary.into(),
        cache.into(),
        [port],
        LemonadeTimeouts {
            metadata: Duration::from_secs(5),
            readiness_load: Duration::from_secs(60),
            first_token: Duration::from_secs(30),
            stream_idle: Duration::from_secs(20),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn selected(cache: &Path) -> SelectedModel {
    SelectedModel {
        model_id: MODEL.into(),
        recipe: "llamacpp".into(),
        backend: Some("cpu".into()),
        load_opts: ModelLoadOptions {
            ctx_size: Some(2048),
            ubatch_size: Some(128),
            llamacpp_args: Some("--threads 4 --parallel 1".into()),
            ..Default::default()
        },
        quality_tier: QualityTier::NotApplicable,
        checkpoint: cache
            .join("local/owned-chat-fixture.gguf")
            .to_str()
            .unwrap()
            .into(),
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: Vec::new(),
    }
}

async fn route(launcher: &Arc<EmbeddedLemonade>, model: &SelectedModel) -> StagedDirectChat {
    ProviderFactory::prepare_llm(&launcher.connection(), model, None)
        .staged_direct(launcher.clone())
        .await
        .unwrap_or_else(|e| panic!("owned route: {e:#}"))
}

fn chat(route: &StagedDirectChat, tokens: u32) -> ChatRunHandle {
    route.start_run(ChatRequest::new(vec![ChatMessage::user(
        "Write a numbered list of one hundred distinct common animals. Put each animal on its own line. Start at one.",
    )]).with_max_tokens(tokens).with_temperature(0.0).with_thinking(false), None, CancellationToken::new())
}

async fn completed(mut run: ChatRunHandle) {
    timeout(WATCHDOG, async {
        let mut deltas = 0;
        while let Some(e) = run.events.recv().await {
            deltas += usize::from(is_text(e));
        }
        let terminal = run.completion.await;
        assert!(
            matches!(&terminal, Ok(None)),
            "staged CPU chat did not complete: {terminal:?}"
        );
        assert!(deltas > 0, "staged CPU chat did not emit content");
    })
    .await
    .unwrap();
}

fn is_text(event: ChatEvent) -> bool {
    matches!(event, ChatEvent::TextDelta(s) if !s.trim().is_empty())
}

async fn first_text(run: &mut ChatRunHandle) {
    timeout(WATCHDOG, async {
        while let Some(event) = run.events.recv().await {
            if is_text(event) {
                return;
            }
        }
        panic!(
            "stream ended before first real text: {:?}",
            run.completion.clone().await
        );
    })
    .await
    .unwrap();
}

async fn cancel(run: ChatRunHandle) {
    run.cancellation.cancel();
    assert!(matches!(
        timeout(Duration::from_secs(2), run.completion)
            .await
            .unwrap(),
        Err(ChatRunError::Interrupted(InferenceError::Cancelled))
    ));
}

struct Paused(OwnedFd);
impl Paused {
    fn new(pid: u32, router: u32) -> Self {
        // A pidfd keeps signals tied to this exact private Linux process, not
        // a pathname, the occupant of a recycled PID, or a host server.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        assert!(fd >= 0, "cannot open private backend pidfd");
        let pause = Self(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        assert_eq!(unsafe { libc::getpgid(pid as i32) }, router as i32);
        assert!(pause.signal(libc::SIGSTOP), "cannot pause private backend");
        pause
    }

    fn signal(&self, signal: i32) -> bool {
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0_u32,
            ) == 0
        }
    }
}
impl Drop for Paused {
    fn drop(&mut self) {
        self.signal(libc::SIGCONT);
    }
}

async fn reject_counterfeit(launcher: &Arc<EmbeddedLemonade>, model: &SelectedModel) {
    let fake = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/v1", fake.local_addr().unwrap());
    let claim = |ownership| {
        Arc::new(
            LemonadeConnection::with_credentials(
                &address,
                ownership,
                None,
                None,
                LemonadeTimeouts::default(),
            )
            .unwrap()
            .with_owned_router_pid(launcher.owned_router_pid()),
        )
    };
    let fake_client = LemonadeHttpClient::from_connection(claim(LemonadeOwnership::Embedded));
    // Demonstrate that the endpoint can report healthy, idle and the right
    // version; only this explicit test probe should ever touch its socket.
    let respond = async {
        let (socket, _) = fake.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), "GET /v1/health HTTP/1.1");
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        let body =
            json!({"status":"ok", "version":"2026.50.10", "all_models_loaded":[]}).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    };
    let (reply, ()) = timeout(WATCHDOG, async {
        tokio::join!(fake_client.get_json::<Value>("/health"), respond)
    })
    .await
    .unwrap();
    assert_eq!(reply.unwrap()["status"], "ok");
    for ownership in [LemonadeOwnership::External, LemonadeOwnership::Embedded] {
        let counterfeit = claim(ownership);
        let rejection = ProviderFactory::prepare_llm(&counterfeit, model, None)
            .staged_direct(launcher.clone())
            .await
            .err()
            .unwrap();
        assert!(rejection.to_string().contains("exact connection"));
    }
    assert!(
        futures::poll!(Box::pin(fake.accept())).is_pending(),
        "counterfeit endpoint received staged traffic"
    );
}

#[tokio::test]
#[ignore = "requires make test-owned-chat with cached pinned artifacts"]
async fn private_pinned_owned_chat_proof() {
    let root = PathBuf::from(
        std::env::var_os("UFORGE_CHAT_PROOF_ROOT").expect("use make test-owned-chat"),
    );
    let binary = root.join("router/lemond");
    let cache = root.join("cache");
    let model = selected(&cache);
    let launcher = launch(&binary, &cache).await;
    let stage = route(&launcher, &model).await;
    let client = LemonadeHttpClient::from_connection(launcher.connection());

    // The real pinned router must reject an unsupported route before a load.
    let mut unsupported = selected(&cache);
    unsupported.recipe = "gufo".into();
    assert!(
        ProviderFactory::prepare_llm(&launcher.connection(), &unsupported, None)
            .staged_direct(launcher.clone())
            .await
            .is_err()
    );

    // Even an exact copy of endpoint, credentials and PID is not the
    // connection capability issued by the launcher.
    let copied = Arc::new(launcher.connection().as_ref().clone());
    let rejection = ProviderFactory::prepare_llm(&copied, &model, None)
        .staged_direct(launcher.clone())
        .await
        .err()
        .unwrap();
    assert!(rejection.to_string().contains("exact connection"));
    reject_counterfeit(&launcher, &model).await;

    let other = launch(&root.join("wrong/lemond"), &root.join("wrong-cache")).await;
    let wrong = LemonadeHttpClient::from_connection(other.connection());
    assert_eq!(
        wrong.get_json::<Value>("/health").await.unwrap()["version"],
        "2026.50.10"
    );
    let rejection = ProviderFactory::prepare_llm(&other.connection(), &model, None)
        .staged_direct(other.clone())
        .await
        .err()
        .unwrap();
    assert!(format!("{rejection:#}").contains("executing artifact checksum mismatch"));
    other.shutdown().await;

    // Check the cached CPU artifact before any load, rejecting the same
    // version.txt with different bytes. Restore only this private copy.
    let exe = cache.join("bin/llamacpp/cpu/llama-server");
    let original = fs::read(&exe).unwrap();
    let mut wrong = original.clone();
    wrong.push(0);
    fs::write(&exe, wrong).unwrap();
    let rejection = stage.activate(&CancellationToken::new()).await.unwrap_err();
    assert!(
        rejection
            .to_string()
            .contains("unverified cached CPU chat artifact"),
        "{rejection:#}"
    );
    assert_eq!(
        client.get_json::<Value>("/health").await.unwrap()["all_models_loaded"],
        json!([])
    );
    fs::write(&exe, original).unwrap();

    let loaded = stage.activate(&CancellationToken::new()).await;
    if !matches!(loaded, Ok(true)) {
        let recent = launcher
            .diagnostics()
            .into_iter()
            .rev()
            .take(12)
            .collect::<Vec<_>>();
        panic!("activation: {loaded:?}\n{}", recent.join("\n"));
    }
    completed(chat(&stage, 24)).await;
    let mut short = chat(&stage, 20);
    first_text(&mut short).await;
    cancel(short).await;
    // No retry or clock-based release: this replacement needs the previous
    // transport to attest and drain the actual framed terminal.
    completed(chat(&stage, 24)).await;
    assert!(
        !stage.teardown_and_recover().await.unwrap(),
        "clean drain left a fence"
    );
    eprintln!("attested owned CPU chat completed; cancellation drained to a completed replacement");

    let independent = launch(&binary, &root.join("independent")).await;
    let other_route = route(&independent, &model).await;
    let mut long = chat(&stage, 512);
    first_text(&mut long).await;
    let live = client.get_json::<Value>("/health").await.unwrap();
    let row = live["all_models_loaded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == MODEL)
        .unwrap();
    let pid = row["pid"].as_u64().unwrap() as u32;
    let pause = Paused::new(pid, launcher.owned_router_pid().unwrap());
    cancel(long).await;
    assert!(matches!(
        timeout(WATCHDOG, other_route.activate(&CancellationToken::new()))
            .await
            .unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    let idle_client = LemonadeHttpClient::from_connection(independent.connection());
    assert_eq!(
        idle_client.get_json::<Value>("/health").await.unwrap()["all_models_loaded"],
        json!([])
    );
    assert!(
        !other_route.teardown_and_recover().await.unwrap(),
        "a different owned launch cleared the fence"
    );
    assert!(matches!(
        stage.activate(&CancellationToken::new()).await,
        Err(InferenceError::FabricUncertain)
    ));
    drop(pause);
    assert!(
        stage.teardown_and_recover().await.unwrap(),
        "the affected process group did not discharge its exact fence"
    );
    assert!(
        !stage.teardown_and_recover().await.unwrap(),
        "replayed a retired receipt"
    );
    assert!(stage.runtime.active_profile().is_none());
    let after_retire = stage.activate(&CancellationToken::new()).await.unwrap_err();
    assert!(
        after_retire
            .to_string()
            .contains("runtime is shutting down")
    );
    assert_eq!(
        idle_client.get_json::<Value>("/health").await.unwrap()["status"],
        "ok"
    );
    independent.shutdown().await;
    let replacement = launch(&binary, &cache).await;
    let new_route = route(&replacement, &model).await;
    completed(chat(&new_route, 24)).await;
    replacement.shutdown().await;
    eprintln!(
        "cancelled paused backend fenced; only its owned teardown admitted a fresh completed stream"
    );
}
