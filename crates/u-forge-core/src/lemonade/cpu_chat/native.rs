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

use super::*;
use crate::lemonade::{
    EmbeddedLemonade, ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel,
    chat::direct_admission::routing::OwnedChatRouting,
    embedded::private_cache_root,
    owned_native::cpu_members,
    process_artifact::{LEMOND_2026_50_10_SHA256, digest_file},
};

const GGUF: &str = "gemma-4-E4B-it-Q4_K_M.gguf";
const MODEL_SHA: &str = "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87";

pub(super) struct Session {
    launcher: Arc<EmbeddedLemonade>,
    routing: Mutex<Option<Arc<OwnedChatRouting>>>,
    executor: tokio::runtime::Handle,
}

impl Session {
    pub(super) async fn launch(mode: RoutingMode, cancellation: CancellationToken) -> Result<Self> {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "Native CPU chat requires x86-64 Linux"
        );
        ensure!(
            std::env::var_os("LEMONADE_URL").is_none(),
            "Native CPU chat cannot use an external Lemonade server"
        );
        let cache = private_cache_root()?;
        let inputs = cache.with_file_name("cpu-routing-inputs");
        let ws = TcpListener::bind("127.0.0.1:0").await?;
        let websocket_port = ws.local_addr()?.port();
        let (root, router, data, checkpoint) =
            tokio::task::spawn_blocking(move || snapshot_inputs(&inputs, websocket_port)).await??;
        cancellation.check_cancelled()?;
        let http = TcpListener::bind("127.0.0.1:0").await?;
        let port = http.local_addr()?.port();
        drop((ws, http));
        let launcher = EmbeddedLemonade::launch_isolated(router, data, port, root).await?;
        let selected = SelectedModel {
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
        };
        let session = Self {
            launcher,
            routing: Mutex::new(None),
            executor: tokio::runtime::Handle::current(),
        };
        let activation = async {
            let route =
                ProviderFactory::prepare_llm(&session.launcher.connection(), &selected, None)
                    .staged_direct(session.launcher.clone())
                    .await?;
            let routing = OwnedChatRouting::activate(route, mode, &cancellation).await?;
            cancellation.check_cancelled()?;
            Ok(routing)
        }
        .await;
        match activation {
            Ok(routing) => {
                *session.routing.lock() = Some(routing);
                Ok(session)
            }
            Err(error) => {
                session
                    .shutdown()
                    .await
                    .context("could not retire failed native CPU launch")?;
                Err(error)
            }
        }
    }

    pub(super) fn control(&self) -> Option<RoutingControl> {
        Some(self.routing.lock().as_ref()?.control())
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

    pub(super) async fn shutdown(&self) -> Result<()> {
        self.routing.lock().take();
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
        self.routing.get_mut().take();
        let launcher = self.launcher.clone();
        self.executor.spawn(async move {
            if let Err(error) = launcher.retire_isolated().await {
                tracing::error!(%error, "Unconfirmed native CPU chat teardown");
            }
        });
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
    let resources = data.join("resources");
    let cpu = data.join("bin/llamacpp/cpu");
    for dir in [
        &runtime,
        &resources,
        &cpu,
        &data.join("local"),
        &data.join("models"),
    ] {
        fs::create_dir_all(dir)?;
    }
    let router = runtime.join("lemond");
    copy_verified(
        &inputs.join("lemond"),
        &router,
        LEMOND_2026_50_10_SHA256,
        true,
    )?;
    for (name, hash) in [
        (
            "defaults.json",
            "1236054202becfe5df61c7b6675a4e7138943a72c6370a20b1a50538a659b69a",
        ),
        (
            "backend_versions.json",
            "c334ff5fe959f0715c3ac81ebb8b76400ab43152b6afea29e98274549c17dcf0",
        ),
    ] {
        copy_verified(
            &inputs.join("resources").join(name),
            &resources.join(name),
            hash,
            false,
        )?;
    }
    // No built-in or user catalog is copied. The isolated router discovers
    // only this exact local file; it has no other weights to activate.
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
            "telemetry": {"enabled": false},
        })
        .to_string(),
    )?;
    Ok((root, router, data, checkpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lemonade::{ChatEvent, ChatMessage};

    #[tokio::test]
    #[ignore = "run make test-desktop-cpu-chat with verified cached artifacts"]
    async fn desktop_native_cpu_chat() {
        let token = CancellationToken::new();
        let chat = CpuChat::launch(RoutingMode::Performance, token.clone())
            .await
            .unwrap();
        let control = chat.control().unwrap();
        assert_eq!(
            control.status().effective().unwrap().mode,
            RoutingMode::Performance
        );
        let mut run = chat
            .start_run(
                ChatRequest::new(vec![ChatMessage::user("Say hello.")]).with_max_tokens(16),
                token,
            )
            .unwrap();
        let mut text = false;
        while let Some(event) = run.events.recv().await {
            text |= matches!(event, ChatEvent::TextDelta(delta) if !delta.trim().is_empty());
        }
        let terminal = run.completion.await;
        chat.shutdown().await.unwrap();
        assert!(matches!(terminal, Ok(None)), "{terminal:?}");
        assert!(text);
        assert_eq!(
            control.status().phase,
            crate::routing_activation::RoutingPhase::Detached
        );
    }
}

fn copy_verified(source: &Path, target: &Path, hash: &str, executable: bool) -> Result<()> {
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
