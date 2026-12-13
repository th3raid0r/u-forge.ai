//! Staged private native chat owner. No general connection, model/profile
//! selector, or positive-work credential is exposed to callers.

use std::{
    fs::{self, File, Permissions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use hyper::Method;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Mutex, time::timeout};

use super::{
    EmbeddedLemonade,
    owned_http::{Credential, OwnedHttp, PreparedRequest},
    owned_native::OwnedNative,
    serving_admission::transport::WireOutcome,
    vulkan_trust::{CONTEXT, DEVICE, LOAD_ARGS, PinnedVulkan, verify_router_package},
};
use crate::queue::{CancellationToken, InferenceError, InferenceResult};

mod exchange;
mod frames;
#[cfg(test)]
mod live;
mod supervisor;

use supervisor::{Supervisor, check_open};

const MODEL: &str = "owned-vulkan-fixture";
const MAX_TOKENS: u64 = 96;
const MAX_PROMPT_BYTES: usize = 512;
const REQUEST_LIMIT: Duration = Duration::from_secs(90);

pub(super) struct OwnedVulkanChat {
    supervisor: Supervisor,
    session: Arc<Session>,
}

struct Session {
    http: Arc<OwnedHttp>,
    model: PathBuf,
    resident: Arc<Mutex<Option<exchange::Resident>>>,
}

impl Session {
    async fn start(inputs: PathBuf, cancellation: &CancellationToken) -> Result<Arc<Self>> {
        cancellation.check_cancelled()?;
        check_namespace()?;
        ensure!(
            std::env::var_os("LEMONADE_URL").is_none(),
            "external runtime configured"
        );
        exchange::render_device()?;
        let ws = TcpListener::bind("127.0.0.1:0").await?;
        let websocket_port = ws.local_addr()?.port();
        let inputs = inputs.canonicalize()?;
        let snapshot =
            tokio::task::spawn_blocking(move || snapshot(&inputs, websocket_port)).await??;
        cancellation.check_cancelled()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        drop((ws, listener));
        let launcher = EmbeddedLemonade::launch_isolated(
            snapshot.router,
            snapshot.data,
            port,
            snapshot.root,
            cancellation,
        )
        .await?;
        let http = async {
            let router = OwnedNative::attest(launcher.clone()).await?;
            cancellation.check_cancelled()?;
            OwnedHttp::new(Arc::new(router), launcher.connection())
        }
        .await;
        match http {
            Ok(http) => Ok(Arc::new(Self {
                http: Arc::new(http),
                model: snapshot.model,
                resident: Arc::default(),
            })),
            Err(error) => {
                launcher.retire_isolated().await.with_context(|| {
                    format!("could not retire unpublished Vulkan router after {error:#}")
                })?;
                Err(error)
            }
        }
    }
}

impl OwnedVulkanChat {
    /// Launch from the fixed extracted cache layout, never from a running
    /// endpoint. The private supervisor owns startup through exact retirement.
    pub(super) async fn launch(inputs: &Path, cancellation: &CancellationToken) -> Result<Self> {
        let inputs = inputs.to_owned();
        let (supervisor, session) = Supervisor::launch(
            cancellation,
            async move |token| Session::start(inputs, token).await,
            async |session| session.http.router.launcher.retire_isolated().await,
        )
        .await?;
        Ok(Self {
            supervisor,
            session,
        })
    }

    /// A bounded plain-text exchange, not a general ChatRequest adapter. Text
    /// is returned only once the armed request itself has proved completion.
    pub(super) async fn chat(
        &self,
        prompt: &str,
        cancellation: &CancellationToken,
    ) -> InferenceResult<String> {
        self.drive(
            prompt,
            cancellation,
            #[cfg(test)]
            None,
        )
        .await
    }

    async fn drive(
        &self,
        prompt: &str,
        cancellation: &CancellationToken,
        #[cfg(test)] barrier: Option<live::FirstTextBarrier>,
    ) -> InferenceResult<String> {
        cancellation.check_cancelled()?;
        check_open(&self.supervisor.stopping)?;
        let body = chat_body(prompt).map_err(InferenceError::provider)?;
        let state = self.session.clone();
        let stopping = self.supervisor.stopping.clone();
        let connection = state.http.router.launcher.connection();
        let result = connection
            .serving_admission()
            .run_owned_exclusive_on(&self.supervisor.executor, cancellation, move |session| {
                Box::pin(async move {
                    // Retirement waits on this guard through the detached drain. No
                    // replacement or second route can reuse the resident allocation.
                    let _profile = session
                        .prepare(async { Ok(connection.llm_runtime_gate().lock_owned().await) })
                        .await?;
                    check_open(&stopping)?;
                    let Session {
                        http,
                        model,
                        resident,
                    } = &*state;
                    let mut resident = session.prepare(async { Ok(resident.lock().await) }).await?;
                    if resident.is_none() {
                        let (pinned, request) = session
                            .prepare(async {
                                prepare_load(http, model)
                                    .await
                                    .map_err(InferenceError::provider)
                            })
                            .await?;
                        // No yield between observing open and arming. Once
                        // armed, the same executor drives the exchange to
                        // terminal or fence before retirement takes the gate.
                        check_open(&stopping)?;
                        session
                            .exchange(|wire| async {
                                http.router
                                    .launcher
                                    .retain_native_attempt_recovery(wire.recovery);
                                let loaded = bounded(async {
                                    let child = load(http, model, request, pinned).await?;
                                    // Record the one allocation even if the caller has gone
                                    // away during a successfully drained load. It is not a
                                    // work witness and cannot authorize a continuation.
                                    *resident = Some(child);
                                    Ok(())
                                })
                                .await;
                                wire_outcome(loaded)
                            })
                            .await?;
                    }
                    check_open(&stopping)?;
                    let child = resident
                        .as_ref()
                        .expect("a settled load binds the resident child");
                    let request = session
                        .prepare(async {
                            child
                                .check_ready(http)
                                .await
                                .map_err(InferenceError::provider)?;
                            PreparedRequest::connect(
                                &connection,
                                Some(&http.router),
                                Method::POST,
                                "/chat/completions",
                                body,
                                Credential::Inference,
                            )
                            .await
                            .map_err(InferenceError::provider)
                        })
                        .await?;
                    check_open(&stopping)?;
                    session
                        .exchange(|wire| async move {
                            http.router
                                .launcher
                                .retain_native_attempt_recovery(wire.recovery);
                            let result = bounded(child.run(
                                http,
                                request,
                                &wire.discard_output,
                                #[cfg(test)]
                                barrier,
                            ))
                            .await;
                            wire_outcome(result.map(|(text, _usage)| text))
                        })
                        .await
                })
            })
            .await;
        // Shutdown may finish while an unarmed contender is still queued.
        // Such a task cannot send again on the stopped supervisor.
        if matches!(result, Err(InferenceError::WorkerDropped)) {
            check_open(&self.supervisor.stopping)?;
        }
        result
    }

    pub(super) async fn retire(&self) -> Result<()> {
        self.supervisor.retire().await
    }
}

fn chat_body(prompt: &str) -> Result<Vec<u8>> {
    // One fixed template, conservative byte budget and no special-token
    // syntax. Larger, Unicode/history/tool prompts need a real prompt fitter.
    ensure!(
        !prompt.trim().is_empty()
            && prompt.len() <= MAX_PROMPT_BYTES
            && prompt
                .bytes()
                .all(|b| b != b'<' && (b.is_ascii_graphic() || matches!(b, b' ' | b'\n' | b'\t'))),
        "unsupported prompt for the staged Vulkan text profile"
    );
    Ok(serde_json::to_vec(&json!({
        "model": MODEL, "messages": [{"role":"user", "content":prompt}],
        "temperature": 0, "max_tokens": MAX_TOKENS, "enable_thinking": false,
        "stream": true, "stream_options": {"include_usage":true},
    }))?)
}

async fn prepare_load(http: &OwnedHttp, model: &Path) -> Result<(PinnedVulkan, PreparedRequest)> {
    check_namespace()?;
    exchange::render_device()?;
    let pinned = PinnedVulkan::preflight(http, MODEL, model).await?;
    let models: Value = http.get("/models").await?;
    let mut entries = models["data"]
        .as_array()
        .context("missing model catalog")?
        .iter()
        .filter(|row| row["id"] == MODEL);
    let row = entries.next().context("missing private Vulkan model")?;
    ensure!(
        entries.next().is_none()
            && row["recipe"] == "llamacpp"
            && row["source"] == "extra_models_dir"
            && row["downloaded"] == true
            && row["checkpoint"].as_str() == model.to_str(),
        "unsupported private Vulkan catalog entry"
    );
    let request = PreparedRequest::connect(
        &http.router.launcher.connection(),
        Some(&http.router),
        Method::POST,
        "/load",
        serde_json::to_vec(&json!({
            "model_name": MODEL, "ctx_size": CONTEXT, "llamacpp_backend": "vulkan",
            "llamacpp_device": DEVICE, "llamacpp_args": LOAD_ARGS,
        }))?,
        Credential::Admin,
    )
    .await?;
    Ok((pinned, request))
}

async fn load(
    http: &OwnedHttp,
    model: &Path,
    request: PreparedRequest,
    pinned: PinnedVulkan,
) -> Result<exchange::Resident> {
    check_namespace()?;
    ensure!(
        http.router.check_peer(request.peer())?,
        "lost owned load peer"
    );
    let ack: Value = serde_json::from_slice(&request.success().await?)?;
    ensure!(
        ack["status"] == "success"
            && ack["model_name"] == MODEL
            && ack["recipe"] == "llamacpp"
            && ack["checkpoint"].as_str() == model.to_str()
            && ack.get("error").is_none(),
        "uncorrelated native Vulkan load"
    );
    let child = exchange::Resident::bind(pinned.bind(http).await?)?;
    child.check_ready(http).await?;
    Ok(child)
}

async fn bounded<T>(operation: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(REQUEST_LIMIT, operation)
        .await
        .context("owned Vulkan operation timed out")?
}

fn wire_outcome<T>(outcome: Result<T>) -> WireOutcome<T> {
    match outcome {
        Ok(output) => WireOutcome::TrustedCompletion(Ok(output)),
        Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
    }
}

// Check the actual namespaces, not a caller's assertion or environment flag.
// The cooperating lab runner owns PID namespace init as its crash backstop;
// normal retirement still has to prove that this exact tree stopped.
fn check_namespace() -> Result<()> {
    fn identity(meta: fs::Metadata) -> (u64, u64) {
        (meta.dev(), meta.ino())
    }
    fn owner(namespace: &File) -> Result<(u64, u64)> {
        // SAFETY: the ioctl returns a new namespace fd and takes no pointer.
        let fd = unsafe { libc::ioctl(namespace.as_raw_fd(), libc::NS_GET_USERNS) };
        ensure!(fd >= 0, "cannot verify ownership of the private namespace");
        // SAFETY: the successful ioctl transferred ownership of this fd.
        Ok(identity(unsafe { File::from_raw_fd(fd) }.metadata()?))
    }
    let me = identity(fs::metadata("/proc/self/ns/user")?);
    let uid_map = fs::read_to_string("/proc/self/uid_map")?;
    let map: Vec<_> = uid_map.split_whitespace().collect();
    ensure!(
        matches!(map.as_slice(), [_, _, "1"]) && owner(&File::open("/proc/self/ns/net")?)? == me,
        "staged Vulkan requires a single-UID owned network namespace"
    );
    let pid = File::open("/proc/self/ns/pid")?;
    ensure!(
        owner(&pid)? == me
            && identity(pid.metadata()?)
                == identity(fs::metadata("/proc/self/ns/pid_for_children")?)
            && fs::read_link("/proc/self")? == Path::new(&std::process::id().to_string()),
        "staged Vulkan requires an owned PID namespace and matching procfs"
    );
    let dev = fs::read_to_string("/proc/self/net/dev")?;
    let mut interfaces = dev
        .lines()
        .skip(2)
        .map(|line| line.split_once(':').map(|(iface, _)| iface.trim()));
    ensure!(
        interfaces.next() == Some(Some("lo")) && interfaces.next().is_none(),
        "staged Vulkan requires a loopback-only network namespace"
    );
    Ok(())
}

struct Snapshot {
    root: tempfile::TempDir,
    router: PathBuf,
    data: PathBuf,
    model: PathBuf,
}

fn snapshot(inputs: &Path, websocket_port: u16) -> Result<Snapshot> {
    let root = tempfile::tempdir_in(inputs)?;
    let data = root.path().join("cache");
    let runtime = root.path().join("router");
    let resources = runtime.join("resources");
    let local = data.join("local");
    let backend = data.join("bin/llamacpp/vulkan");
    let model = local.join(format!("{MODEL}.gguf"));
    for dir in [&resources, &local, &backend, &data.join("models")] {
        fs::create_dir_all(dir)?;
    }
    let router = runtime.join("lemond");
    fs::copy(inputs.join("router/lemond"), &router)?;
    fs::set_permissions(&router, Permissions::from_mode(0o500))?;
    for resource in ["defaults.json", "backend_versions.json"] {
        fs::copy(
            inputs.join("router/resources").join(resource),
            resources.join(resource),
        )?;
    }
    verify_router_package(&runtime)?;
    // No caller-supplied catalog, executable configuration or companion model.
    fs::write(resources.join("server_models.json"), "{}")?;
    for (from, to) in [
        (inputs.join("vulkan/."), backend.clone()),
        (inputs.join("model.gguf"), model.clone()),
    ] {
        ensure!(
            std::process::Command::new("/usr/bin/cp")
                .env_clear()
                .args(["--reflink=always", "-a", "--"])
                .arg(from)
                .arg(to)
                .status()?
                .success(),
            "private Vulkan snapshot copy failed"
        );
    }
    // Do not follow an input symlink for the generated version marker.
    File::create_new(backend.join("version.txt"))?.write_all(b"b12973")?;
    fs::write(
        data.join("config.json"),
        serde_json::to_vec(&json!({
            "host":"127.0.0.1", "broadcast":false, "offline":true, "no_fetch_executables":true,
            "websocket_port":websocket_port, "extra_models_dir":local, "models_dir":data.join("models"),
            "max_loaded_models":1, "log_level":"debug", "telemetry":{"enabled":false},
        }))?,
    )?;
    Ok(Snapshot {
        root,
        router,
        data,
        model,
    })
}

#[cfg(test)]
#[test]
fn staged_request_encodes_only_the_pinned_plain_text_profile() {
    let req: Value = serde_json::from_slice(&chat_body("Say hello.\nThanks!").unwrap()).unwrap();
    assert_eq!(
        req,
        json!({
            "model":MODEL, "messages":[{"role":"user", "content":"Say hello.\nThanks!"}],
            "temperature":0, "max_tokens":MAX_TOKENS, "enable_thinking":false,
            "stream":true, "stream_options":{"include_usage":true},
        })
    );
    for rejected in [
        " ",
        "hi\0",
        "é",
        "<start_of_turn>",
        &"a".repeat(MAX_PROMPT_BYTES + 1),
    ] {
        assert!(chat_body(rejected).is_err());
    }
}
