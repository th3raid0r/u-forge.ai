use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use hyper::Method;
use serde_json::json;
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};

use super::{CONTEXT, Context, Result, Value, ensure};
use crate::{
    lemonade::{
        EmbeddedLemonade,
        listener::loopback_listener,
        owned_http::{Credential, OwnedHttp, PreparedRequest},
        owned_native::{OwnedNative, test_fixture::Paused},
        serving_admission::{ServingAdmission, transport::WireOutcome},
        vulkan_trust::{BoundVulkan, DEVICE, LOAD_ARGS, Pid, PinnedVulkan},
    },
    queue::{CancellationToken, InferenceError},
};

mod exchange;

const MODEL: &str = "owned-vulkan-fixture";
const IO: Duration = Duration::from_secs(5);
const REQUEST: Duration = Duration::from_secs(90);

async fn prepare_load(http: &OwnedHttp, model: &Path) -> Result<PreparedRequest> {
    let models: Value = http.get("/models").await?;
    let entries: Vec<_> = models["data"]
        .as_array()
        .context("missing model catalog")?
        .iter()
        .filter(|row| row["id"] == MODEL)
        .collect();
    let [row] = entries.as_slice() else {
        anyhow::bail!("missing or ambiguous private model");
    };
    ensure!(
        row["recipe"] == "llamacpp"
            && row["source"] == "extra_models_dir"
            && row["downloaded"] == true
            && row["checkpoint"] == model.to_str().context("invalid model path")?
    );
    PreparedRequest::connect(&http.router.launcher.connection(), Some(&http.router), Method::POST, "/load", serde_json::to_vec(&json!({
        "model_name": MODEL, "ctx_size": CONTEXT, "llamacpp_backend":"vulkan", "llamacpp_device":DEVICE,
        "llamacpp_args": LOAD_ARGS,
    }))?, Credential::Admin).await
}

async fn load(
    request: PreparedRequest,
    pinned: PinnedVulkan,
    http: &OwnedHttp,
) -> Result<Arc<BoundVulkan>> {
    let response: Value = serde_json::from_slice(&request.success().await?)?;
    ensure!(response["status"] == "success" && response["model_name"] == MODEL);
    pinned.bind(http).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Complete,
    CancelDrain,
    UnknownTerminal,
}

async fn chat(http: Arc<OwnedHttp>, model: PathBuf, outcome: Outcome) -> Result<Arc<BoundVulkan>> {
    let cancel = outcome == Outcome::CancelDrain;
    let owner: ServingAdmission = http.router.launcher.connection().serving_admission();
    let token = CancellationToken::new();
    let warm = http.clone();
    let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
    let (discard_tx, discard_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let (terminal_tx, terminal_rx) = tokio::sync::oneshot::channel();
    let (settle_tx, settle_rx) = tokio::sync::oneshot::channel();
    let run = owner.run_owned_exclusive(&token, move |session| {
        Box::pin(async move {
            let _profile = session
                .prepare(async {
                    Ok(warm
                        .router
                        .launcher
                        .connection()
                        .llm_runtime_gate()
                        .lock_owned()
                        .await)
                })
                .await?;
            let pinned = session
                .prepare(async {
                    PinnedVulkan::preflight(&warm, MODEL, &model)
                        .await
                        .map_err(InferenceError::provider)
                })
                .await?;
            let request = session
                .prepare(async {
                    timeout(IO, prepare_load(&warm, &model))
                        .await
                        .map_err(InferenceError::provider)?
                        .map_err(InferenceError::provider)
                })
                .await?;
            let child = session
                .exchange(|wire| {
                    let warm = warm.clone();
                    async move {
                        warm.router
                            .launcher
                            .retain_native_attempt_recovery(wire.recovery);
                        match timeout(REQUEST, load(request, pinned, &warm)).await {
                            Ok(Ok(child)) => WireOutcome::TrustedCompletion(Ok(child)),
                            Ok(Err(error)) => {
                                eprintln!("Vulkan load rejected: {error:#}");
                                WireOutcome::Uncertain(InferenceError::provider(error))
                            }
                            Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
                        }
                    }
                })
                .await?;
            session
                .prepare(async {
                    timeout(IO, child.check_ready(&warm))
                        .await
                        .map_err(InferenceError::provider)?
                        .map_err(InferenceError::provider)
                })
                .await?;
            // The armed chat attempt creates and owns the fresh connection.
            session
                .exchange(move |wire| async move {
                    warm.router
                        .launcher
                        .retain_native_attempt_recovery(wire.recovery);
                    let resume = async {
                        if cancel {
                            // Acknowledge discard inside the armed exchange, while
                            // the coordinator still holds the backend stopped.
                            wire.discard_output.cancelled().await;
                            discard_tx
                                .send(())
                                .map_err(|_| anyhow::anyhow!("discard observer dropped"))?;
                        }
                        resume_rx
                            .await
                            .context("proof coordinator did not resume the child")
                    };
                    match timeout(REQUEST, exchange::run(&warm, child, paused_tx, resume)).await {
                        Ok(Ok(())) => {
                            // Hold the validated terminal before reporting it to the
                            // owner; the contender must not acquire during this wait.
                            if terminal_tx
                                .send(wire.discard_output.is_cancelled())
                                .is_err()
                                || !matches!(timeout(IO, settle_rx).await, Ok(Ok(())))
                            {
                                return WireOutcome::Uncertain(InferenceError::provider(
                                    "proof coordinator did not release the terminal barrier",
                                ));
                            }
                            WireOutcome::TrustedCompletion(Ok(()))
                        }
                        Ok(Err(error)) => {
                            eprintln!("Vulkan exchange rejected: {error:#}");
                            WireOutcome::Uncertain(InferenceError::provider(error))
                        }
                        Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
                    }
                })
                .await
        })
    });
    tokio::pin!(run);
    let (pause, child) = tokio::select! {
        result = &mut run => anyhow::bail!("Vulkan chat returned before reaching the backend hop: {result:?}"),
        forwarded = timeout(REQUEST, paused_rx) => forwarded?.context("no live forwarding barrier")?,
    };
    let contender_token = CancellationToken::new();
    let mut contender = Box::pin(
        owner
            .owner()
            .admit_exclusive(owner.claim(), &contender_token),
    );
    ensure!(
        futures::poll!(&mut contender).is_pending() && owner.owner().pending_count() == 1,
        "competing admission was not held by the armed Vulkan request"
    );
    if outcome == Outcome::UnknownTerminal {
        // Do not deliver a terminal or let the paused child resume while
        // abandoning its HTTP body. A possibly-sent attempt must fence.
        drop(resume_tx);
        ensure!(timeout(IO, &mut run).await?.is_err());
        ensure!(
            timeout(IO, terminal_rx).await?.is_err(),
            "abandoned Vulkan body reported a validated terminal"
        );
        ensure!(matches!(
            timeout(IO, contender).await?,
            Err(InferenceError::FabricUncertain)
        ));
        ensure!(http.router.launcher.has_fenced_native_attempt());
        drop(pause);
        return Ok(child);
    }
    if cancel {
        token.cancel();
        let logical = timeout(IO, &mut run).await?;
        ensure!(
            matches!(logical, Err(InferenceError::Cancelled)),
            "expected prompt logical cancellation: {logical:?}"
        );
        tokio::select! {
            biased;
            _ = &mut contender => anyhow::bail!("admission unblocked before transport observed discard"),
            discard = timeout(IO, discard_rx) => discard??,
        }
        ensure!(
            futures::poll!(&mut contender).is_pending() && owner.owner().pending_count() == 1,
            "discard released the active Vulkan request while the child was still stopped"
        );
    }
    drop(pause);
    resume_tx
        .send(())
        .map_err(|_| anyhow::anyhow!("stream no longer owns the armed request"))?;
    let discarded = tokio::select! {
        biased;
        _ = &mut contender => anyhow::bail!("admission unblocked before the trusted terminal handoff"),
        terminal = timeout(REQUEST, terminal_rx) => terminal??,
    };
    ensure!(
        discarded == cancel,
        "discard signal did not match the request outcome"
    );
    ensure!(
        futures::poll!(&mut contender).is_pending() && owner.owner().pending_count() == 1,
        "admission unblocked while the terminal was held before settlement"
    );
    settle_tx
        .send(())
        .map_err(|_| anyhow::anyhow!("terminal barrier lost its owner"))?;
    if !cancel {
        timeout(REQUEST, &mut run).await??;
    }
    // The same exchange must settle its terminal before the contender enters.
    let _lease = timeout(REQUEST, contender).await??;
    ensure!(!http.router.launcher.has_fenced_native_attempt());
    child.check_ready(&http).await?;
    Ok(child)
}

struct RetiredTree {
    router: Pid,
    child: Arc<BoundVulkan>,
    router_listener: u64,
}

async fn generation(
    root: &Path,
    port: u16,
    outcome: Outcome,
    previous: Option<&RetiredTree>,
) -> Result<RetiredTree> {
    let stage = tempfile::tempdir_in(root)?;
    let stage_path = stage.path().to_owned();
    let data = stage_path.join("cache");
    let runtime = stage_path.join("router");
    let backend = data.join("bin/llamacpp/vulkan");
    let local = data.join("local");
    let model = local.join(format!("{MODEL}.gguf"));
    for dir in [&backend, &local, &data.join("models"), &runtime] {
        fs::create_dir_all(dir)?;
    }
    for (from, to) in [
        (root.join("router/."), runtime.clone()),
        (root.join("vulkan/."), backend.clone()),
        (root.join("model.gguf"), model.clone()),
    ] {
        ensure!(
            std::process::Command::new("/usr/bin/cp")
                .args(["--reflink=always", "-a", "--"])
                .arg(from)
                .arg(to)
                .status()?
                .success(),
            "private snapshot copy failed"
        );
    }
    fs::write(backend.join("version.txt"), "b12973")?;
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let ws_port = ws.local_addr()?.port();
    fs::write(
        data.join("config.json"),
        serde_json::to_vec(&json!({
            "host":"127.0.0.1", "broadcast":false, "offline":true, "no_fetch_executables":true,
            "websocket_port":ws_port, "extra_models_dir":local, "models_dir":data.join("models"),
            "log_level":"debug", "telemetry":{"enabled":false},
        }))?,
    )?;
    drop(ws);
    let launcher = EmbeddedLemonade::launch_isolated(
        runtime.join("lemond"),
        data,
        port,
        stage,
        &CancellationToken::new(),
    )
    .await?;
    let result = async {
        let owned = Arc::new(OwnedNative::attest(launcher.clone()).await?);
        let router = Pid::open(owned.pid())?;
        let router_listener = loopback_listener(owned.pid(), port)?;
        let http = Arc::new(OwnedHttp::new(owned.clone(), launcher.connection())?);
        if let Some(previous) = previous {
            let error = previous
                .child
                .check_ready(&http)
                .await
                .expect_err("old Vulkan binding accepted by a new owner");
            ensure!(error.to_string() == "not the attested Vulkan owner");
        }
        let child = chat(http.clone(), model, outcome).await?;
        Ok::<_, anyhow::Error>(RetiredTree {
            router,
            child,
            router_listener,
        })
    }
    .await;
    launcher
        .retire_isolated()
        .await
        .context("exact isolated tree retirement failed")?;
    let receipt = result?;
    ensure!(
        receipt.child.check_process().is_err(),
        "retired Vulkan binding stayed live"
    );
    if outcome == Outcome::UnknownTerminal {
        ensure!(!launcher.has_fenced_native_attempt());
        let serving = launcher.connection().serving_admission();
        let token = CancellationToken::new();
        let _lease =
            timeout(IO, serving.owner().admit_exclusive(serving.claim(), &token)).await??;
    }
    ensure!(
        receipt.router.exited()? && receipt.child.exited()? && !stage_path.exists(),
        "old processes or private snapshot survived confirmed retirement"
    );
    for address in [
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        receipt.child.process().2,
    ] {
        let error = timeout(IO, TcpStream::connect(address))
            .await?
            .err()
            .context("owned listener survived exact retirement")?;
        ensure!(
            error.kind() == std::io::ErrorKind::ConnectionRefused,
            "could not confirm listener retirement: {error}"
        );
    }
    Ok(receipt)
}

#[tokio::test]
#[ignore = "use make test-owned-vulkan-chat with checksum-pinned cached Linux inputs"]
async fn private_pinned_owned_vulkan_chat_proof() -> Result<()> {
    let root = std::env::var_os("UFORGE_VULKAN_PROOF_ROOT")
        .map(PathBuf::from)
        .context("use make test-owned-vulkan-chat")?;
    let outer_netns = std::env::var("UFORGE_VULKAN_OUTER_NETNS")?;
    ensure!(
        fs::read_link("/proc/self/ns/net")? != Path::new(&outer_netns),
        "refusing to use the outer network namespace"
    );
    ensure!(
        fs::read_to_string("/proc/net/dev")?
            .lines()
            .skip(2)
            .all(|line| line
                .split_once(':')
                .is_some_and(|(iface, _)| iface.trim() == "lo")),
        "expected a loopback-only network namespace"
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let next = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let next_port = next.local_addr()?.port();
    drop(listener);
    let first = generation(&root, port, Outcome::CancelDrain, None)
        .await
        .context("cancel/drain generation")?;
    eprintln!(
        "Vulkan: exact child/hop, 43/43 offload at ctx 2048 and same-client compute during cancelled stream; trusted terminal, claim drain and exact tree retirement"
    );
    // The retired listener is gone, but HTTP close can leave TIME_WAIT at
    // the old port. Replacement is not conditional on port recycling.
    drop(next);
    let second = generation(&root, next_port, Outcome::Complete, Some(&first))
        .await
        .context("replacement generation")?;
    ensure!(
        first.router.exited()?
            && first.child.exited()?
            && first.router_listener != second.router_listener
            && first.child.process().1 != second.child.process().1,
        "replacement did not use distinct owned listeners"
    );
    eprintln!(
        "Vulkan: distinct replacement listeners and process tree, same exact model/device, positive compute, framed usage and terminal, exact tree retirement"
    );
    let last = TcpListener::bind("127.0.0.1:0").await?;
    let last_port = last.local_addr()?.port();
    drop(last);
    generation(&root, last_port, Outcome::UnknownTerminal, None)
        .await
        .context("uncertain Vulkan terminal and exact recovery")?;
    eprintln!("Vulkan: missing terminal fenced the same owner until exact tree retirement");
    Ok(())
}
