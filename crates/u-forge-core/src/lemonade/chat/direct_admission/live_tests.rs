//! Only run through `make test-owned-chat`: two checksum-pinned archives and
//! a cached, reflinked GGUF, with no endpoint from the ambient environment.
use std::{
    fs,
    io::Write,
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

use super::{routing::OwnedChatRouting, *};
use crate::routing_activation::{RoutingMode, RoutingPhase};

use crate::lemonade::{
    ChatEvent, ChatMessage, LemonadeConnection, LemonadeOwnership, LemonadeTimeouts,
    ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel, load::load_chat_acknowledged,
    unload::unload_chat_acknowledged,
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
    route.start_run(chat_request(tokens), None, CancellationToken::new())
}

fn chat_request(tokens: u32) -> ChatRequest {
    ChatRequest::new(vec![ChatMessage::user(
        "Write a numbered list of one hundred distinct common animals. Put each animal on its own line. Start at one.",
    )]).with_max_tokens(tokens).with_temperature(0.0).with_thinking(false)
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

async fn backend_health(client: &LemonadeHttpClient) -> Value {
    let live = client.get_json::<Value>("/health").await.unwrap();
    live["all_models_loaded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["model_name"] == MODEL)
        .expect("private CPU child is not resident")
        .clone()
}

fn backend_pid(row: &Value) -> u32 {
    u32::try_from(row["pid"].as_u64().unwrap()).unwrap()
}

async fn clean_cancel_before_terminal(
    stage: &StagedDirectChat,
    launcher: &EmbeddedLemonade,
    routing: &OwnedChatRouting,
) {
    let row = backend_health(&stage.client).await;
    let pid = backend_pid(&row);
    let port = reqwest::Url::parse(row["backend_url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    let pause = Paused::new(pid, launcher.owned_router_pid().unwrap());
    timeout(Duration::from_secs(3), async {
        loop {
            let stopped = fs::read_dir(format!("/proc/{pid}/task"))
                .unwrap()
                .all(|entry| {
                    fs::read_to_string(entry.unwrap().path().join("status"))
                        .unwrap()
                        .lines()
                        .any(|line| line.starts_with("State:\tT"))
                });
            if stopped {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the private CPU child never stopped");

    // Warm profile, no concurrent traffic and the fixture watchdog disabled:
    // new bytes queued to the stopped native server are its chat request.
    // Observe them before cancellation; no backend thread could have already
    // generated a terminal for this request.
    let run = routing
        .start_run(chat_request(20), CancellationToken::new())
        .unwrap();
    let queued_request = async {
        let local = format!("0100007F:{port:04X}");
        loop {
            let tcp = fs::read_to_string(format!("/proc/{pid}/net/tcp")).unwrap();
            if tcp.lines().skip(1).any(|line| {
                let mut fields = line.split_whitespace().skip(1);
                let address = fields.next();
                fields.next(); // remote address
                address == Some(&local)
                    && fields.next() == Some("01") // ESTABLISHED
                    && fields.next().and_then(|queues| queues.split_once(':'))
                        .is_some_and(|(_, rx)| u32::from_str_radix(rx, 16).unwrap() > 0)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        result = run.completion.clone() => panic!("chat ended before the terminal barrier: {result:?}"),
        observed = timeout(Duration::from_secs(10), queued_request) => {
            observed.expect("no chat request queued to the paused CPU child");
        }
    }

    let control = routing.control();
    let mut statuses = control.changes();
    control.request(RoutingMode::PowerSaver);
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    assert!(matches!(
        routing.start_run(chat_request(20), CancellationToken::new()),
        Err(InferenceError::FabricBusy)
    ));

    // Register the same contender before logical cancellation and keep it
    // pending through cancellation with the child still paused.
    let token = CancellationToken::new();
    let owner = stage.serving.owner();
    let mut contender = Box::pin(owner.admit_exclusive(stage.serving.claim(), &token));
    assert!(futures::poll!(contender.as_mut()).is_pending());
    assert_eq!(owner.pending_count(), 1);
    cancel(run).await;
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    assert!(futures::poll!(contender.as_mut()).is_pending());
    assert_eq!(owner.pending_count(), 1);
    drop(pause);
    let admitted = timeout(WATCHDOG, contender)
        .await
        .expect("contender did not finish")
        .expect("resuming the real HTTP stream must drain without a fence");
    drop(admitted);
    timeout(
        WATCHDOG,
        statuses.wait_for(|status| {
            status
                .effective()
                .is_some_and(|route| route.mode == RoutingMode::PowerSaver)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    completed(
        routing
            .start_run(chat_request(24), CancellationToken::new())
            .unwrap(),
    )
    .await;
    assert!(!stage.teardown_and_recover().await.unwrap());
    assert_eq!(backend_pid(&backend_health(&stage.client).await), pid);
    eprintln!(
        "cancelled with a real HTTP terminal outstanding; contender admitted after same-child drain"
    );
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
    let original_len = fs::metadata(&exe).unwrap().len();
    fs::OpenOptions::new()
        .append(true)
        .open(&exe)
        .unwrap()
        .write_all(&[0])
        .unwrap();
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
    // Fault injection: bypass only the cache preflight, deliberately loading
    // the runnable ELF with an extra byte under the same version and path.
    // Exercise the real post-activation binding while it is still executing;
    // restoring the cache first could test only pathname replacement.
    assert_eq!(
        fs::read_to_string(exe.with_file_name("version.txt")).unwrap(),
        "b12973"
    );
    let mut options = model.load_opts.clone();
    options.llamacpp_backend = Some("cpu".into());
    stage.trust.check_router().unwrap();
    load_chat_acknowledged(&stage.client, MODEL, &model.checkpoint, &options)
        .await
        .unwrap();
    let row = backend_health(&stage.client).await;
    assert_eq!(
        fs::read_link(format!("/proc/{}/exe", backend_pid(&row))).unwrap(),
        exe
    );
    let rejected = stage
        .trust
        .bind_backend(&stage.client, stage.profile.key())
        .await
        .err()
        .expect("a same-version wrong executing CPU child was accepted");
    assert!(
        rejected
            .to_string()
            .contains("executing artifact checksum mismatch"),
        "{rejected}"
    );
    stage.trust.check_router().unwrap();
    unload_chat_acknowledged(&stage.client, MODEL)
        .await
        .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&exe)
        .unwrap()
        .set_len(original_len)
        .unwrap();

    let routing = OwnedChatRouting::activate(
        stage.clone(),
        RoutingMode::Legacy,
        &CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|error| {
        let recent = launcher
            .diagnostics()
            .into_iter()
            .rev()
            .take(12)
            .collect::<Vec<_>>();
        panic!("routed cold activation: {error}\n{}", recent.join("\n"));
    });
    assert_eq!(
        routing.control().status().effective().unwrap().mode,
        RoutingMode::Legacy
    );
    assert!(stage.runtime.active_profile().is_some());
    completed(
        routing
            .start_run(chat_request(24), CancellationToken::new())
            .unwrap(),
    )
    .await;
    clean_cancel_before_terminal(&stage, &launcher, &routing).await;
    // Roll back the preference, not the admission boundary or profile.
    let before = backend_pid(&backend_health(&client).await);
    let control = routing.control();
    let mut statuses = control.changes();
    control.request(RoutingMode::Legacy);
    timeout(
        WATCHDOG,
        statuses.wait_for(|status| {
            status
                .effective()
                .is_some_and(|route| route.mode == RoutingMode::Legacy)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    completed(
        routing
            .start_run(chat_request(24), CancellationToken::new())
            .unwrap(),
    )
    .await;
    assert_eq!(backend_pid(&backend_health(&client).await), before);

    let independent = launch(&binary, &root.join("independent")).await;
    let other_route = route(&independent, &model).await;
    let mut long = routing
        .start_run(chat_request(512), CancellationToken::new())
        .unwrap();
    first_text(&mut long).await;
    let pid = backend_pid(&backend_health(&client).await);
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
    assert_eq!(
        routing.control().status().phase,
        RoutingPhase::RecoveryRequired
    );
    assert!(matches!(
        routing.start_run(chat_request(20), CancellationToken::new()),
        Err(InferenceError::FabricUncertain)
    ));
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
