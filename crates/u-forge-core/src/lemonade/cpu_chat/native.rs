use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, ensure};
use parking_lot::Mutex;
use serde_json::json;
use tokio::net::TcpListener;

use super::{standard, *};
use crate::lemonade::{
    EmbeddedLemonade, ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel,
    chat::direct_admission::routing::OwnedChatRouting,
    embedded::{private_cache_root, private_telemetry},
    owned_native::cpu_members,
    process_artifact::{LEMOND_2026_51_5_SHA256, digest_file},
};
use crate::routing_activation::RoutingControl;

const GGUF: &str = "gemma-4-E4B-it-Q4_K_M.gguf";
const MODEL_SHA: &str = "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87";

pub(super) struct Session {
    launcher: Arc<EmbeddedLemonade>,
    routing: Mutex<Option<Arc<OwnedChatRouting>>>,
    executor: tokio::runtime::Handle,
    pub(super) standard: Result<Option<InferenceQueue>, String>,
}

impl Session {
    pub(super) async fn launch(
        mode: RoutingMode,
        config: AppConfig,
        graph: Option<Arc<KnowledgeGraph>>,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "Native CPU chat requires x86-64 Linux"
        );
        ensure!(
            std::env::var_os("LEMONADE_URL").is_none(),
            "Native CPU chat cannot use an external Lemonade server"
        );
        let queue_builder = crate::queue::InferenceQueueBuilder::new().with_config(config.clone());
        let cache = private_cache_root()?;
        let inputs = cache.with_file_name("cpu-routing-inputs");
        let ws = TcpListener::bind("127.0.0.1:0").await?;
        let websocket_port = ws.local_addr()?.port();
        let (mut preference, (root, router, data, checkpoint), embedding) =
            tokio::task::spawn_blocking(move || {
                let preference = super::preference::PreferenceFile::open(&config)?;
                let snapshot = snapshot_inputs(&inputs, websocket_port)?;
                let embedding = (|| {
                    ensure!(
                        preference.standard_unchanged,
                        "the standard embedding request changed on disk; restart to qualify it"
                    );
                    standard::select(&config)?
                        .map(|options| {
                            let graph =
                                graph.context("no graph available to verify the standard lane")?;
                            let selected = standard::stage(&inputs, &snapshot.2, options, &graph)?;
                            Ok((graph, selected))
                        })
                        .transpose()
                })();
                Ok::<_, anyhow::Error>((preference, snapshot, embedding))
            })
            .await??;
        cancellation.check_cancelled()?;
        let http = TcpListener::bind("127.0.0.1:0").await?;
        let port = http.local_addr()?.port();
        drop((ws, http));
        let selected = selected_chat(&checkpoint)?;
        let mut session = Self {
            launcher: EmbeddedLemonade::launch_isolated(router, data, port, root, &cancellation)
                .await?,
            routing: Mutex::new(None),
            executor: tokio::runtime::Handle::current(),
            standard: Ok(None),
        };
        let activation = async {
            let route = ProviderFactory::prepare_llm(&session.launcher.connection(), &selected)
                .staged_direct(session.launcher.clone())
                .await?;
            let routing = OwnedChatRouting::activate_with_commit(
                route,
                mode,
                &cancellation,
                Some(Box::new(move |requested, before_rename| {
                    preference.commit(requested, before_rename)
                })),
            )
            .await?;
            let standard = match embedding {
                Ok(Some((graph, selected))) => standard::activate(
                    session.launcher.clone(),
                    &routing,
                    &graph,
                    &selected,
                    queue_builder,
                    &cancellation,
                )
                .await
                .map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            cancellation.check_cancelled()?;
            ensure!(
                !session.launcher.has_fenced_native_attempt(),
                "standard embedding qualification could not confirm backend completion: {}",
                standard
                    .as_ref()
                    .err()
                    .map_or_else(|| "unknown attempt".into(), |error| format!("{error:#}"))
            );
            Ok((routing, standard.map_err(|error| format!("{error:#}"))))
        }
        .await;
        match activation {
            Ok((routing, standard)) => {
                *session.routing.lock() = Some(routing);
                session.standard = standard;
                Ok(session)
            }
            Err(error) => {
                session
                    .shutdown()
                    .await
                    .map_err(CpuChatLaunchError::retirement_unconfirmed)?;
                Err(error)
            }
        }
    }

    pub(super) fn control(&self) -> Option<RoutingControl> {
        Some(self.routing.lock().as_ref()?.control())
    }

    pub(super) fn request_mode(&self, mode: RoutingMode) {
        if let Some(routing) = self.routing.lock().as_ref() {
            routing.request_mode(mode);
        }
    }

    pub(super) fn start_run(
        &self,
        mut request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<ChatRunHandle> {
        if request.enable_thinking == Some(true) {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "native CPU chat reasoning",
            });
        }
        request.enable_thinking = Some(false);
        let _enter = self.executor.enter();
        self.routing
            .lock()
            .as_ref()
            .ok_or(InferenceError::CapabilityUnavailable {
                capability: "native CPU chat",
            })?
            .start_run(request, cancellation)
    }

    pub(super) fn prepare_native_search(
        &self,
    ) -> InferenceResult<crate::lemonade::StagedNativeSearch> {
        self.routing
            .lock()
            .as_ref()
            .ok_or(InferenceError::CapabilityUnavailable {
                capability: "staged native CPU graph search on a retired session",
            })?
            .prepare_native_search()
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        if let Some(routing) = self.routing.lock().take() {
            routing.detach();
        }
        let launcher = self.launcher.clone();
        // The router profile guard is held by the driver through physical
        // drain, even when the UI run was already logically cancelled.
        self.executor
            .spawn(async move { launcher.retire_isolated().await })
            .await?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(routing) = self.routing.get_mut().take() {
            routing.detach();
        }
        let launcher = self.launcher.clone();
        self.executor.spawn(async move {
            if let Err(error) = launcher.retire_isolated().await {
                tracing::error!(%error, "Unconfirmed native CPU chat teardown");
            }
        });
    }
}

fn selected_chat(checkpoint: &Path) -> Result<SelectedModel> {
    Ok(SelectedModel {
        model_id: MODEL.into(),
        recipe: "llamacpp".into(),
        backend: Some("cpu".into()),
        load_opts: ModelLoadOptions {
            ctx_size: Some(CONTEXT),
            ubatch_size: Some(128),
            llamacpp_args: Some("--threads 4 --parallel 1".into()),
            ..Default::default()
        },
        quality_tier: QualityTier::NotApplicable,
        checkpoint: checkpoint
            .to_str()
            .context("invalid native checkpoint path")?
            .into(),
        max_context_window: Some(CONTEXT),
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: Vec::new(),
    })
}

#[cfg(feature = "native-search-fixture")]
pub(in crate::lemonade) async fn launch_rig_fixture()
-> Result<(crate::lemonade::StagedNativeSearch, Arc<EmbeddedLemonade>)> {
    ensure!(
        cfg!(target_arch = "x86_64") && std::env::var_os("LEMONADE_URL").is_none(),
        "Rig proof requires private x86-64 Linux inputs"
    );
    let inputs = private_cache_root()?.with_file_name("cpu-routing-inputs");
    let ws = TcpListener::bind("127.0.0.1:0").await?;
    let port = ws.local_addr()?.port();
    let (root, router, data, checkpoint) =
        tokio::task::spawn_blocking(move || snapshot_inputs(&inputs, port)).await??;
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let port = http.local_addr()?.port();
    drop((ws, http));
    let selected = selected_chat(&checkpoint)?;
    let launcher =
        EmbeddedLemonade::launch_isolated(router, data, port, root, &CancellationToken::new())
            .await?;
    match crate::lemonade::StagedNativeSearch::prepare(launcher.clone(), &selected).await {
        Ok(stage) => Ok((stage, launcher)),
        Err(error) => {
            launcher.retire_isolated().await?;
            Err(error)
        }
    }
}

fn snapshot_inputs(
    inputs: &Path,
    websocket_port: u16,
) -> Result<(tempfile::TempDir, PathBuf, PathBuf, PathBuf)> {
    ensure!(
        inputs.is_dir(),
        "Native CPU chat requires cached inputs in {}",
        inputs.display()
    );
    let root = tempfile::Builder::new()
        .prefix("u-forge-cpu-chat-")
        .tempdir_in(inputs.parent().context("missing cache parent")?)?;
    let path = root.path().canonicalize()?;
    let runtime = path.join("runtime");
    let data = path.join("cache");
    // lemond resolves packaged resources beside the executable, not under
    // its portable data root. Keep the isolated launch independent of /usr/share.
    let resources = runtime.join("resources");
    let cpu = data.join("bin/llamacpp/cpu");
    for dir in [&resources, &cpu, &data.join("local"), &data.join("models")] {
        fs::create_dir_all(dir)?;
    }
    let router = runtime.join("lemond");
    copy_verified(
        &inputs.join("lemond"),
        &router,
        LEMOND_2026_51_5_SHA256,
        true,
    )?;
    for (name, hash) in [
        (
            "defaults.json",
            "711d134c018ff193af14473caa293f51dd045ae47a5a7a5af7ce4cd1928c4640",
        ),
        (
            "backend_versions.json",
            "44aa102a0fa47a6c0968888f4ebc9e7eb766cc474d7eedbd750507d0c4647142",
        ),
    ] {
        copy_verified(
            &inputs.join("resources").join(name),
            &resources.join(name),
            hash,
            false,
        )?;
    }
    // Do not copy either catalog. The router may still advertise built-in
    // definitions from the executable, but only explicitly staged weights
    // exist in its isolated offline model roots.
    fs::write(resources.join("server_models.json"), "{}")?;
    for (hash, name) in cpu_members() {
        copy_verified(
            &inputs.join("cpu").join(name),
            &cpu.join(name),
            hash,
            name == "llama-server",
        )?;
    }
    for (name, actual) in [
        ("libggml-base.so.1", "libggml-base.so.1.1.1"),
        ("libggml.so.1", "libggml.so.1.1.1"),
        ("libllama-common.so.1", "libllama-common.so.1.1.0"),
        ("libllama.so.1", "libllama.so.1.1.0"),
        ("libmtmd.so.1", "libmtmd.so.1.1.0"),
    ] {
        symlink(actual, cpu.join(name))?;
    }
    fs::write(cpu.join("version.txt"), "b12973")?;
    let checkpoint = data.join("local").join(format!("{MODEL}.gguf"));
    copy_verified(&inputs.join(GGUF), &checkpoint, MODEL_SHA, false)?;
    fs::write(
        data.join("config.json"),
        json!({
            "host": "127.0.0.1", "broadcast": false, "offline": true,
            "no_fetch_executables": true, "websocket_port": websocket_port,
            "extra_models_dir": data.join("local"), "models_dir": data.join("models"),
            "telemetry": private_telemetry(),
        })
        .to_string(),
    )?;
    Ok((root, router, data, checkpoint))
}

pub(super) fn copy_verified(
    source: &Path,
    target: &Path,
    hash: &str,
    executable: bool,
) -> Result<()> {
    // Verify the independent private copy, never the mutable source path.
    ensure!(
        source.is_file(),
        "Missing cached input {}",
        source.display()
    );
    fs::copy(source, target).with_context(|| format!("Could not snapshot {}", source.display()))?;
    fs::set_permissions(
        target,
        fs::Permissions::from_mode(if executable { 0o500 } else { 0o400 }),
    )?;
    ensure!(
        digest_file(target)? == hash,
        "Unexpected checksum for cached input {}",
        source.display()
    );
    Ok(())
}

#[cfg(test)]
#[path = "standard_live.rs"]
mod standard_live;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lemonade::{
            ChatEvent, ChatMessage, LemonadeHttpClient, owned_native::test_fixture::Paused,
        },
        routing_activation::RoutingPhase,
    };
    use std::time::Duration;
    use tokio::time::timeout;

    fn request() -> ChatRequest {
        ChatRequest::new(vec![ChatMessage::user("Say hello.")]).with_max_tokens(16)
    }

    async fn complete(mut run: ChatRunHandle) {
        let mut text = false;
        while let Some(event) = run.events.recv().await {
            text |= matches!(event, ChatEvent::TextDelta(delta) if !delta.trim().is_empty());
        }
        let terminal = run.completion.await;
        assert!(matches!(terminal, Ok(None)), "{terminal:?}");
        assert!(text);
    }

    async fn backend(chat: &CpuChat) -> (u32, u16) {
        // White-box evidence only; there is no equivalent escape in the app.
        let health = LemonadeHttpClient::fresh_direct_hop(chat.inner.launcher.connection())
            .unwrap()
            .get_json::<serde_json::Value>("/health")
            .await
            .unwrap();
        let row = health["all_models_loaded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["model_name"] == MODEL)
            .unwrap();
        (
            row["pid"].as_u64().unwrap() as u32,
            reqwest::Url::parse(row["backend_url"].as_str().unwrap())
                .unwrap()
                .port()
                .unwrap(),
        )
    }

    #[tokio::test]
    #[ignore = "run make test-desktop-cpu-chat with verified cached artifacts"]
    async fn desktop_native_cpu_chat() {
        let token = CancellationToken::new();
        let root = tempfile::tempdir().unwrap();
        let config_path = root.path().join("u-forge.toml");
        let profile = format!(
            "manual_routing_preference = 'performance' # keep this on switch\n[chat]\npreferred_device = 'cpu'\n[chat.cpu]\nmodel = '{MODEL}'\n[chat.gpu]\nmodel = 'Qwen4-35B-A3B-Gufo'\n[embedding]\ngpu_weight = 123\nhigh_quality_embedding = true\n"
        );
        fs::write(&config_path, &profile).unwrap();
        let config = AppConfig::load(&config_path).unwrap();
        let chat = CpuChat::launch(&config, token.clone()).await.unwrap();
        let snapshot = chat.inner.launcher.data_root().parent().unwrap();
        // An installed Lemonade can otherwise mask a missing private package.
        let resources = snapshot.join("runtime/resources");
        for name in ["defaults.json", "backend_versions.json"] {
            let metadata = fs::symlink_metadata(resources.join(name)).unwrap();
            assert!(metadata.is_file());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o400);
        }
        assert_eq!(
            fs::read(resources.join("server_models.json")).unwrap(),
            b"{}"
        );
        let mut status = chat.changes().unwrap();
        assert_eq!(
            status.borrow().effective().unwrap().mode,
            RoutingMode::Performance
        );
        assert!(
            chat.start_run(request().with_model("Qwen4-35B-A3B-Gufo"), token.clone())
                .is_err()
        );
        assert!(
            chat.start_run(request().with_thinking(true), token.clone())
                .is_err()
        );

        let (pid, port) = backend(&chat).await;
        let router = chat.inner.launcher.owned_router_pid().unwrap();
        let pause = Paused::new(pid, router);
        pause.wait_stopped(pid).await;
        let run = chat.start_run(request(), token.clone()).unwrap();
        timeout(
            Duration::from_secs(10),
            pause.wait_for_queued_request(pid, port),
        )
        .await
        .unwrap();
        chat.request_mode(RoutingMode::Legacy);
        chat.request_mode(RoutingMode::PowerSaver);
        assert_eq!(status.borrow().phase, RoutingPhase::Draining);
        assert_eq!(status.borrow().requested, RoutingMode::PowerSaver);
        assert_eq!(fs::read_to_string(&config_path).unwrap(), profile);
        assert!(matches!(
            chat.start_run(request(), token.clone()),
            Err(InferenceError::FabricBusy)
        ));
        drop(pause);
        timeout(Duration::from_secs(90), complete(run))
            .await
            .unwrap();
        timeout(
            Duration::from_secs(10),
            status.wait_for(|s| {
                s.effective()
                    .is_some_and(|e| e.mode == RoutingMode::PowerSaver)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            backend(&chat).await.0,
            pid,
            "must reuse same resident child"
        );
        complete(chat.start_run(request(), token.clone()).unwrap()).await;
        let saved = fs::read_to_string(&config_path).unwrap();
        let without_key = |text: &str| {
            let mut table = toml::from_str::<toml::Table>(text).unwrap();
            table.remove("manual_routing_preference");
            table
        };
        assert_eq!(without_key(&saved), without_key(&profile));
        // A concurrent edit makes the persistence attempt fail, not silently
        // overwrite the file or leave dispatch on the uncommitted mode.
        let edited = format!("{saved}\n# concurrent edit\n");
        fs::write(&config_path, &edited).unwrap();
        chat.request_mode(RoutingMode::Performance);
        timeout(
            Duration::from_secs(10),
            status.wait_for(|s| s.save_error.is_some()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            status.borrow().effective().unwrap().mode,
            RoutingMode::PowerSaver
        );
        assert_eq!(fs::read_to_string(&config_path).unwrap(), edited);
        complete(chat.start_run(request(), token.clone()).unwrap()).await;

        // A cooperating writer can hold the sidecar indefinitely. Report
        // contention and retire the exact tree without waiting for unlock.
        let sidecar = crate::config::lock_profile(&config_path).unwrap();
        chat.request_mode(RoutingMode::Performance);
        let busy = timeout(
            Duration::from_secs(3),
            status.wait_for(|s| s.save_error.is_some()),
        )
        .await
        .unwrap()
        .unwrap()
        .clone();
        assert!(
            busy.save_error
                .as_deref()
                .unwrap()
                .contains("profile is busy")
        );
        assert_eq!(busy.saved_mode(), Some(RoutingMode::PowerSaver));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), edited);
        timeout(Duration::from_secs(15), chat.shutdown())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.borrow().phase, RoutingPhase::Detached);
        assert!(!Path::new(&format!("/proc/{router}")).exists());
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
        assert!(chat.start_run(request(), token.clone()).is_err());
        drop(sidecar);
        drop(chat);
        let restarted = CpuChat::launch(&AppConfig::load(&config_path).unwrap(), token.clone())
            .await
            .unwrap();
        let mut status = restarted.changes().unwrap();
        assert_eq!(
            status.borrow().effective().unwrap().mode,
            RoutingMode::PowerSaver
        );
        restarted.request_mode(RoutingMode::Legacy);
        timeout(
            Duration::from_secs(10),
            status.wait_for(|s| s.effective().is_some_and(|e| e.mode == RoutingMode::Legacy)),
        )
        .await
        .unwrap()
        .unwrap();
        let rolled_back = fs::read_to_string(&config_path).unwrap();
        assert!(!rolled_back.contains("manual_routing_preference"));
        assert_eq!(without_key(&rolled_back), without_key(&profile));
        // Removing opt-in doesn't create a legacy connection in this launch.
        // Exercise shutdown while the child still owns a real wire attempt.
        let router = restarted.inner.launcher.owned_router_pid().unwrap();
        let (pid, port) = backend(&restarted).await;
        let pause = Paused::new(pid, router);
        pause.wait_stopped(pid).await;
        let run = restarted.start_run(request(), token.clone()).unwrap();
        timeout(
            Duration::from_secs(10),
            pause.wait_for_queued_request(pid, port),
        )
        .await
        .unwrap();
        let mut shutdown = Box::pin(restarted.shutdown());
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        assert_eq!(status.borrow().phase, RoutingPhase::Detached);
        assert!(
            restarted
                .start_run(request(), CancellationToken::new())
                .is_err()
        );
        run.cancellation.cancel();
        assert!(matches!(
            timeout(Duration::from_secs(2), run.completion)
                .await
                .unwrap(),
            Err(crate::lemonade::ChatRunError::Interrupted(
                InferenceError::Cancelled
            ))
        ));
        assert!(
            futures::poll!(shutdown.as_mut()).is_pending(),
            "logical cancellation must not complete exact retirement"
        );
        assert!(Path::new(&format!("/proc/{pid}")).exists());
        drop(pause);
        timeout(Duration::from_secs(30), shutdown)
            .await
            .unwrap()
            .unwrap();
        assert!(!Path::new(&format!("/proc/{router}")).exists());
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }
}
