use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use http_body_util::Full;
use hyper::{Method, Request, StatusCode, Version, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_util::task::AbortOnDropHandle;

use super::*;
use crate::{
    lemonade::{
        EmbeddedLemonade,
        listener::{loopback_listener, owns_accepted_socket},
        owned_http::{Credential, OwnedHttp, PreparedRequest},
        owned_native::{OwnedNative, test_fixture::Paused},
        process_artifact::{FileStamp, ProcessSnapshot, digest_file, process_snapshot},
        serving_admission::{ServingAdmission, transport::WireOutcome},
    },
    queue::{CancellationToken, InferenceError},
};

const MODEL: &str = "owned-vulkan-fixture";
const LOAD_ARGS: &str = "--gpu-layers all --fit off --load-mode mmap --parallel 1 --threads 4 --ubatch-size 128 --slots";
const LIB: &str = "libggml-vulkan.so";
const LIB_HASH: &str = "64dc7f84321948fd919bc4b32e8bfbed3bdf15d09d472af8eebca63910513d5b";
const RENDER: &str = "/dev/dri/renderD128";
const IO: Duration = Duration::from_secs(5);
const REQUEST: Duration = Duration::from_secs(90);

struct Pid(OwnedFd);

impl Pid {
    fn open(pid: u32) -> Result<Self> {
        // SAFETY: pidfd_open returns a new owned fd on success.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        ensure!(fd >= 0, "missing exact PID handle for the owned process");
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
    }

    fn exited(&self) -> Result<bool> {
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll has one valid writable pollfd and does not take ownership.
        let n = unsafe { libc::poll(&mut fd, 1, 0) };
        ensure!(
            n >= 0 && fd.revents & (libc::POLLNVAL | libc::POLLERR) == 0,
            "pidfd poll failed"
        );
        Ok(fd.revents & libc::POLLIN != 0)
    }
}

struct Child {
    pid: u32,
    handle: Pid,
    address: SocketAddrV4,
    listener: u64,
    snapshot: ProcessSnapshot,
    argv: Vec<String>,
    model: PathBuf,
}

impl Child {
    fn bind(
        owned: &OwnedNative,
        archive_members: &Path,
        model: PathBuf,
        row: &Value,
    ) -> Result<Self> {
        let pid = u32::try_from(row["pid"].as_u64().context("missing native child PID")?)?;
        let snapshot = process_snapshot(pid)?;
        let handle = Pid::open(pid)?;
        let url = row["backend_url"]
            .as_str()
            .context("missing native child URL")?;
        let port: u16 = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.strip_suffix("/v1"))
            .context("not the exact IPv4 loopback backend URL")?
            .parse()?;
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        ensure!(url == format!("http://{address}/v1") && address != owned.address());
        let listener = loopback_listener(pid, port)?;
        let dir = owned.launcher.data_root().join("bin/llamacpp/vulkan");
        let exe = dir.join("llama-server");
        let argv: Vec<String> = [
            exe.to_str().context("invalid executable path")?,
            "-m",
            model.to_str().context("invalid model path")?,
            "--ctx-size",
            &CONTEXT.to_string(),
            "--device",
            DEVICE,
            "--port",
            &port.to_string(),
            "--jinja",
            "--metrics",
            "-lv",
            "4",
        ]
        .into_iter()
        .chain(LOAD_ARGS.split_whitespace())
        .map(str::to_owned)
        .collect();
        ensure!(
            row["launch_command"] == json!(argv),
            "unexpected native child launch profile"
        );
        ensure!(
            fs::read_link(format!("/proc/{pid}/exe"))? == exe && snapshot.files.contains_key(&exe)
        );
        for required in [
            "libllama-server-impl.so",
            "libllama-common.so.1.1.0",
            "libllama.so.1.1.0",
            "libggml.so.1.1.1",
            "libggml-base.so.1.1.1",
            LIB,
        ] {
            ensure!(
                snapshot.files.contains_key(&dir.join(required)),
                "missing mapped backend member {required}"
            );
        }
        let mut loader = false;
        let mut icd = false;
        for path in snapshot.files.keys() {
            if path == &model {
                continue;
            }
            ensure!(
                path.extension().is_none_or(|ext| ext != "gguf"),
                "unexpected second GGUF mapped"
            );
            if let Ok(member) = path.strip_prefix(&dir) {
                ensure!(member.components().count() == 1 && path.canonicalize()? == *path);
                let source = archive_members.join(member);
                ensure!(
                    source.canonicalize()? == source,
                    "not a regular archive member"
                );
                let hash = digest_file(&source)?;
                ensure!(
                    digest_file(path)? == hash,
                    "mapped backend member disagrees with verified Vulkan archive"
                );
                if member == Path::new(LIB) {
                    ensure!(hash == LIB_HASH, "wrong pinned Vulkan library");
                }
            } else {
                // Host platform libraries are part of the local trust base.
                // Require the actual system Vulkan loader and RADV ICD; do
                // not mistake a packaged plug-in for a usable Vulkan binding.
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("invalid mapped library")?;
                ensure!(
                    ["/usr/lib", "/usr/lib64", "/lib", "/lib64"]
                        .iter()
                        .any(|root| path.starts_with(root))
                        && !name.starts_with("libggml")
                        && !name.starts_with("libllama"),
                    "unexpected mapping in native Vulkan child: {}",
                    path.display()
                );
                if name.starts_with("libvulkan.so.") {
                    ensure!(!loader, "ambiguous mapped Vulkan loader");
                    loader = true;
                } else if name == "libvulkan_radeon.so" {
                    ensure!(!icd, "ambiguous mapped RADV ICD");
                    icd = true;
                } else {
                    ensure!(
                        !name.starts_with("libvulkan"),
                        "unexpected additional Vulkan implementation"
                    );
                }
            }
        }
        ensure!(loader && icd, "missing mapped Vulkan loader or RADV ICD");
        ensure!(
            snapshot.files.contains_key(&model),
            "missing mapped GGUF checkpoint"
        );
        let child = Self {
            pid,
            handle,
            address,
            listener,
            snapshot,
            argv,
            model,
        };
        child.check(owned)?;
        Ok(child)
    }

    fn check(&self, owned: &OwnedNative) -> Result<()> {
        owned.check_router()?;
        ensure!(
            !self.handle.exited()? && process_snapshot(self.pid)? == self.snapshot,
            "native Vulkan child identity or mapped artifacts changed"
        );
        let pid = self.pid as libc::pid_t;
        let router = owned.pid() as libc::pid_t;
        ensure!(
            self.snapshot.parent_pid == owned.pid()
                && unsafe { libc::getpgid(pid) } == router
                && unsafe { libc::getsid(pid) } == router
                && fs::read_link(format!("/proc/{pid}/ns/net"))?
                    == fs::read_link("/proc/self/ns/net")?
                && loopback_listener(self.pid, self.address.port())? == self.listener,
            "backend escaped the exact owned session or listener"
        );
        let argv = fs::read(format!("/proc/{pid}/cmdline"))?;
        ensure!(
            argv.strip_suffix(&[0]).is_some_and(|data| data
                .split(|b| *b == 0)
                .eq(self.argv.iter().map(|s| s.as_bytes()))),
            "live child argv changed"
        );
        let env = fs::read(format!("/proc/{pid}/environ"))?;
        ensure!(
            !env.split(|&b| b == 0).any(|var| {
                let name = var.split(|&b| b == b'=').next().unwrap_or_default();
                [
                    b"VK_".as_slice(),
                    b"MESA_",
                    b"AMD_",
                    b"RADV_",
                    b"DRI_",
                    b"GGML_",
                    b"LLAMA_ARG_",
                    b"LD_",
                ]
                .iter()
                .any(|p| name.starts_with(p))
            }),
            "unverified Vulkan override in child environment"
        );
        Ok(())
    }

    fn compute(&self) -> Result<(u32, ComputeSample)> {
        let render = fs::metadata(RENDER)?;
        ensure!(render.file_type().is_char_device());
        let dev = fs::canonicalize(format!(
            "/sys/dev/char/{}:{}/device",
            libc::major(render.rdev()),
            libc::minor(render.rdev())
        ))?;
        ensure!(
            dev.file_name().is_some_and(|name| name == PCI),
            "render node does not resolve to the selected PCI device"
        );
        let mut compute = None;
        for entry in fs::read_dir(format!("/proc/{}/fd", self.pid))? {
            let entry = entry?;
            if fs::read_link(entry.path()).as_deref().ok() != Some(Path::new(RENDER)) {
                continue;
            }
            let fd_file = fs::metadata(entry.path())?;
            ensure!(fd_file.file_type().is_char_device() && fd_file.rdev() == render.rdev());
            let fd: u32 = entry.file_name().to_str().context("invalid fd")?.parse()?;
            let fdinfo = fs::read_to_string(format!("/proc/{}/fdinfo/{fd}", self.pid))?;
            if fdinfo
                .lines()
                .any(|line| line.starts_with("drm-engine-compute:"))
            {
                ensure!(
                    compute
                        .replace((fd, ComputeSample::parse(&fdinfo)?))
                        .is_none(),
                    "ambiguous executing compute FD"
                );
            }
        }
        compute.context("no per-child AMD compute engine on the exact render node")
    }

    fn check_forwarding(&self, owned: &OwnedNative) -> Result<()> {
        // The model is producing this private router's only in-flight
        // request. Require the actual established/accepted endpoints, not
        // merely a SYN handshake against the expected child listener.
        let prefix = format!("0100007F:{:04X}", self.address.port());
        let mut matches = 0;
        for line in fs::read_to_string(format!("/proc/{}/net/tcp", self.pid))?
            .lines()
            .skip(1)
        {
            let mut f = line.split_whitespace().skip(1);
            let (Some(local), Some(remote), Some(state)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            if local != prefix || state != "01" {
                continue;
            }
            let remote = remote
                .strip_prefix("0100007F:")
                .context("not an IPv4 loopback router peer")?;
            let peer = SocketAddrV4::new(Ipv4Addr::LOCALHOST, u16::from_str_radix(remote, 16)?);
            ensure!(
                owns_accepted_socket(self.pid, self.address, peer)?
                    && owns_accepted_socket(owned.pid(), peer, self.address)?,
                "forwarding socket does not join the exact owned processes"
            );
            matches += 1;
        }
        ensure!(
            matches == 1,
            "missing or ambiguous router-to-Vulkan forwarding"
        );
        Ok(())
    }
}

fn load_row(health: &Value, model: &Path) -> Result<Value> {
    let rows = health["all_models_loaded"]
        .as_array()
        .context("missing health rows")?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("expected exactly one loaded model");
    };
    ensure!(
        health["version"] == "2026.50.10"
            && row["model_name"] == MODEL
            && row["checkpoint"] == model.to_str().context("invalid model path")?
            && row["recipe"] == "llamacpp"
            && row["device"] == "gpu"
            && row["type"] == "llm"
            && row["loaded"] == true
            && row["status"] == "ready"
            && row["backend_alive"] == true
            && row["is_busy"] == false
            && row["is_streaming"] == false
            && row["recipe_options"]
                == json!({"ctx_size": CONTEXT, "llamacpp_backend":"vulkan", "llamacpp_device":DEVICE, "llamacpp_args":LOAD_ARGS}),
        "health does not confirm the exact idle Vulkan load profile"
    );
    Ok(row.clone())
}

async fn load(http: &OwnedHttp, model: PathBuf, source: &Path) -> Result<Child> {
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
    let request = PreparedRequest::connect(&http.router.launcher.connection(), Some(&http.router), Method::POST, "/load", serde_json::to_vec(&json!({
        "model_name": MODEL, "ctx_size": CONTEXT, "llamacpp_backend":"vulkan", "llamacpp_device":DEVICE,
        "llamacpp_args": LOAD_ARGS,
    }))?, Credential::Admin).await?;
    let response: Value = serde_json::from_slice(&request.success().await?)?;
    ensure!(response["status"] == "success" && response["model_name"] == MODEL);
    let row = load_row(&http.get("/health").await?, &model)?;
    let child = Child::bind(&http.router, source, model, &row)?;
    let deadline = tokio::time::Instant::now() + IO;
    while let Err(error) = loaded_offload(&http.router.launcher.diagnostics()) {
        if tokio::time::Instant::now() >= deadline {
            return Err(error);
        }
        sleep(Duration::from_millis(5)).await;
    }
    Ok(child)
}

struct Stream {
    sender: http1::SendRequest<Full<Bytes>>,
    _driver: AbortOnDropHandle<()>,
    request: Request<Full<Bytes>>,
}

impl Stream {
    async fn prepare(owned: &OwnedNative, child: &Child) -> Result<Self> {
        child.check(owned)?;
        let socket = TcpStream::connect(owned.address()).await?;
        let SocketAddr::V4(peer) = socket.local_addr()? else {
            anyhow::bail!("not an IPv4 client socket");
        };
        while !owned.check_peer(peer)? {
            sleep(Duration::from_millis(5)).await;
        }
        let (sender, driver) = http1::handshake(TokioIo::new(socket)).await?;
        let driver = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = driver.await;
        }));
        let connection = owned.launcher.connection();
        let mut key = header::HeaderValue::from_str(&format!(
            "Bearer {}",
            Credential::Inference.key(&connection)?
        ))?;
        key.set_sensitive(true);
        let request = Request::post("/v1/chat/completions")
            .header(header::HOST, owned.address().to_string()).header(header::CONNECTION, "close")
            .header(header::AUTHORIZATION, key).header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT_ENCODING, "identity")
            .body(Full::new(Bytes::from(serde_json::to_vec(&json!({
                "model": MODEL, "messages":[{"role":"user","content":"Write a numbered list of one hundred distinct common animals. Put each animal on its own line. Start at one."}],
                "temperature":0, "max_tokens":MAX_TOKENS, "enable_thinking":false,
                "stream":true, "stream_options":{"include_usage":true},
            }))?)))?;
        Ok(Self {
            sender,
            _driver: driver,
            request,
        })
    }
}

fn check_framing(status: StatusCode, version: Version, headers: &header::HeaderMap) -> Result<()> {
    let mut transfer = headers.get_all(header::TRANSFER_ENCODING).iter();
    let mut content_type = headers.get_all(header::CONTENT_TYPE).iter();
    ensure!(
        status == StatusCode::OK
            && version == Version::HTTP_11
            && transfer.next().is_some_and(|value| value == "chunked")
            && transfer.next().is_none()
            && !headers.contains_key(header::CONTENT_LENGTH)
            && !headers.contains_key(header::CONTENT_ENCODING)
            && content_type
                .next()
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.split(';').next())
                == Some("text/event-stream")
            && content_type.next().is_none(),
        "unverified HTTP/SSE framing"
    );
    Ok(())
}

async fn exchange(
    mut stream: Stream,
    http: &OwnedHttp,
    child: &Child,
    paused: tokio::sync::oneshot::Sender<Paused>,
    resume: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    use http_body_util::BodyExt;
    let response = stream.sender.send_request(stream.request).await?;
    check_framing(response.status(), response.version(), response.headers())?;
    let mut body = response.into_body();
    let mut frames = ChatFrames::default();
    let mut barrier = Some((paused, resume));
    let mut first_compute = None;
    while let Some(frame) = body.frame().await {
        let frame = frame?
            .into_data()
            .map_err(|_| anyhow::anyhow!("unexpected HTTP trailers"))?;
        frames.push(&frame, child.model.to_str().context("invalid model path")?)?;
        if frames.text_frames > 0
            && let Some((paused, resume)) = barrier.take()
        {
            ensure!(!frames.finish, "no live generation before terminal");
            child.check(&http.router)?;
            let pause = Paused::new(child.pid, http.router.pid());
            pause.wait_stopped(child.pid).await;
            child.check_forwarding(&http.router)?;
            first_compute = Some(child.compute()?);
            paused
                .send(pause)
                .map_err(|_| anyhow::anyhow!("proof coordinator disappeared"))?;
            resume.await?;
        }
    }
    let (prompt, generated) = frames.complete()?;
    child.check(&http.router)?;
    let (fd, first) = first_compute.context("no compute sample during streamed generation")?;
    let (end_fd, end) = child.compute()?;
    ensure!(fd == end_fd, "render descriptor changed during generation");
    end.work_since(first)?;
    let row = load_row(&http.get("/health").await?, &child.model)?;
    ensure!(
        row["pid"] == child.pid
            && row["launch_command"] == json!(child.argv)
            && row["backend_url"] == format!("http://{}/v1", child.address),
        "chat fell back or replaced its Vulkan child"
    );
    child.check(&http.router)?;
    eprintln!(
        "Vulkan framed usage fits qualified context: {prompt} prompt + {generated} completion / {CONTEXT} tokens"
    );
    Ok(())
}

async fn chat(http: Arc<OwnedHttp>, child: Arc<Child>, cancel: bool) -> Result<()> {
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
            let request = session
                .prepare(async {
                    timeout(IO, Stream::prepare(&warm.router, &child))
                        .await
                        .map_err(InferenceError::provider)?
                        .map_err(InferenceError::provider)
                })
                .await?;
            session
                .exchange(move |wire| async move {
                    warm.router
                        .launcher
                        .retain_direct_chat_recovery(wire.recovery);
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
                    match timeout(REQUEST, exchange(request, &warm, &child, paused_tx, resume))
                        .await
                    {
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
    let pause = tokio::select! {
        result = &mut run => anyhow::bail!("Vulkan chat returned before reaching the backend hop: {result:?}"),
        forwarded = timeout(REQUEST, paused_rx) => forwarded?.context("no live forwarding barrier")?,
    };
    let candidate = CancellationToken::new();
    let mut contender = Box::pin(owner.owner().admit_exclusive(owner.claim(), &candidate));
    ensure!(
        futures::poll!(&mut contender).is_pending() && owner.owner().pending_count() == 1,
        "competing admission was not held by the armed Vulkan request"
    );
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
    Ok(())
}

struct Receipt {
    router: Pid,
    child: Pid,
    router_listener: u64,
    child_listener: u64,
    child_address: SocketAddrV4,
}

async fn generation(root: &Path, port: u16, cancel: bool) -> Result<Receipt> {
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
    let model_stamp = FileStamp::from(fs::metadata(&model)?);
    let router_snapshot_source = root.join("vulkan");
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
        let child =
            Arc::new(timeout(REQUEST, load(&http, model.clone(), &router_snapshot_source)).await??);
        ensure!(
            child
                .snapshot
                .files
                .get(&model)
                .is_some_and(|(_, stamp)| stamp == &model_stamp),
            "not the staged GGUF snapshot"
        );
        chat(http, child.clone(), cancel).await?;
        let child = Arc::try_unwrap(child)
            .map_err(|_| anyhow::anyhow!("active Vulkan child proof escaped drain"))?;
        Ok::<_, anyhow::Error>(Receipt {
            router,
            child: child.handle,
            router_listener,
            child_listener: child.listener,
            child_address: child.address,
        })
    }
    .await;
    launcher
        .retire_isolated()
        .await
        .context("exact isolated tree retirement failed")?;
    let receipt = result?;
    ensure!(
        receipt.router.exited()? && receipt.child.exited()? && !stage_path.exists(),
        "old processes or private snapshot survived confirmed retirement"
    );
    for address in [
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        receipt.child_address,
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
    let first = generation(&root, port, true)
        .await
        .context("cancel/drain generation")?;
    eprintln!(
        "Vulkan: exact child/hop, 43/43 offload at ctx 2048 and same-client compute during cancelled stream; trusted terminal, claim drain and exact tree retirement"
    );
    // The retired listener is gone, but HTTP close can leave TIME_WAIT at
    // the old port. Replacement is not conditional on port recycling.
    drop(next);
    let second = generation(&root, next_port, false)
        .await
        .context("replacement generation")?;
    ensure!(
        first.router.exited()?
            && first.child.exited()?
            && first.router_listener != second.router_listener
            && first.child_listener != second.child_listener,
        "replacement did not use distinct owned listeners"
    );
    eprintln!(
        "Vulkan: distinct replacement listeners and process tree, same exact model/device, positive compute, framed usage and terminal, exact tree retirement"
    );
    Ok(())
}

#[test]
fn loaded_profile_rejects_model_backend_or_device_fallback() {
    let model = Path::new("/fixture.gguf");
    let row = json!({
        "model_name": MODEL, "checkpoint": model,
        "recipe":"llamacpp", "device":"gpu", "type":"llm", "loaded":true, "status":"ready",
        "backend_alive":true, "is_busy":false, "is_streaming":false,
        "recipe_options":{"ctx_size":CONTEXT, "llamacpp_backend":"vulkan", "llamacpp_device":DEVICE, "llamacpp_args":LOAD_ARGS},
    });
    let health = json!({"version":"2026.50.10", "all_models_loaded":[row]});
    load_row(&health, model).unwrap();
    for (ptr, value) in [
        ("/model_name", json!("other")),
        ("/checkpoint", json!("/different.gguf")),
        ("/recipe_options/llamacpp_backend", json!("cpu")),
        ("/recipe_options/llamacpp_device", json!("Vulkan1")),
        ("/recipe_options/ctx_size", json!(1024)),
        ("/is_streaming", json!(true)),
    ] {
        let mut wrong = health.clone();
        *wrong["all_models_loaded"][0].pointer_mut(ptr).unwrap() = value;
        assert!(load_row(&wrong, model).is_err(), "accepted drift in {ptr}");
    }
    assert!(
        load_row(
            &json!({"version":"2026.50.10", "all_models_loaded":[row, row]}),
            model
        )
        .is_err()
    );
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
