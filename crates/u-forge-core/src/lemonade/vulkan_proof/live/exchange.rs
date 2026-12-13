//! The lab harness owns the socket, exact request, observations and terminal
//! inside one armed attempt. No observation, candidate or attempt token escapes.

use std::{
    ffi::OsStr,
    fs,
    future::Future,
    net::{SocketAddr, SocketAddrV4},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

use http_body_util::{BodyExt, Full};
use hyper::{Request, StatusCode, Version, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, sync::oneshot, time::timeout};
use tokio_util::task::AbortOnDropHandle;

use super::{Arc, BoundVulkan, Context, IO, MODEL, OwnedHttp, Paused, Result, ensure, json};
use crate::lemonade::{
    listener::owned_established_inode,
    owned_http::Credential,
    vulkan_proof::{CONTEXT, ChatFrames, MAX_TOKENS},
    vulkan_trust::PCI,
};

mod tests;

const RENDER: &str = "/dev/dri/renderD128";

/// Called only by the single armed chat dispatch in the private, exclusive
/// live harness. The coordinator can pause/resume or abandon, not attest.
pub(super) async fn run(
    http: &OwnedHttp,
    child: Arc<BoundVulkan>,
    paused: oneshot::Sender<(Paused, Arc<BoundVulkan>)>,
    resume: impl Future<Output = Result<()>>,
) -> Result<()> {
    let router = &http.router;
    let (pid, _, _) = child.process();
    let mut key = header::HeaderValue::from_str(&format!(
        "Bearer {}",
        Credential::Inference.key(&router.launcher.connection())?
    ))?;
    key.set_sensitive(true);
    let (prompt, generated) = observe(
        Endpoint {
            router_pid: router.pid(),
            address: router.address(),
            checkpoint: child.model().to_str().context("invalid model path")?,
            key,
        },
        || router.check_router(),
        async {
            child.check_process()?;
            let pause = Paused::new(pid, router.pid());
            pause.wait_stopped(pid).await;
            child.check_forwarding_sockets()?;
            Ok(pause)
        },
        || {
            child.check_process()?;
            let sample = compute(pid)?;
            child.check_process()?;
            Ok(sample)
        },
        async |pause| {
            paused
                .send((pause, child.clone()))
                .map_err(|_| anyhow::anyhow!("proof coordinator disappeared"))?;
            resume.await
        },
    )
    .await?;
    child.check_ready(http).await?;
    eprintln!(
        "Vulkan framed usage fits qualified context: {prompt} prompt + {generated} completion / {CONTEXT} tokens"
    );
    Ok(())
}

struct Endpoint<'a> {
    router_pid: u32,
    address: SocketAddrV4,
    checkpoint: &'a str,
    key: header::HeaderValue,
}

// Private even within the harness. The offline fixtures substitute only
// process/compute observations, not the socket, request, SSE or HTTP terminal.
async fn observe<P>(
    Endpoint {
        router_pid,
        address,
        checkpoint,
        key,
    }: Endpoint<'_>,
    check_router: impl Fn() -> Result<()>,
    pause: impl Future<Output = Result<P>>,
    mut sample: impl FnMut() -> Result<(u32, ComputeSample)>,
    resume: impl AsyncFnOnce(P) -> Result<()>,
) -> Result<(u64, u64)> {
    check_router()?;
    let socket = timeout(IO, TcpStream::connect(address)).await??;
    let SocketAddr::V4(peer) = socket.local_addr()? else {
        anyhow::bail!("not an IPv4 client socket");
    };
    let caller = std::process::id();
    let client_inode = owned_established_inode(caller, peer, address)?
        .context("caller does not own its established socket")?;
    let router_inode = timeout(IO, async {
        loop {
            check_router()?;
            if let Some(inode) = owned_established_inode(router_pid, address, peer)? {
                return Ok::<_, anyhow::Error>(inode);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await??;
    let (mut sender, driver) = http1::handshake(TokioIo::new(socket)).await?;
    let _driver = AbortOnDropHandle::new(tokio::spawn(driver));
    let input = serde_json::to_vec(&json!({
        "model": MODEL,
        "messages": [{
            "role": "user",
            "content": "Write a numbered list of one hundred distinct common animals. Put each animal on its own line. Start at one."
        }],
        "temperature": 0,
        "max_tokens": MAX_TOKENS,
        "enable_thinking": false,
        "stream": true,
        "stream_options": {"include_usage": true},
    }))?;
    let request = Request::post("/v1/chat/completions")
        .header(header::HOST, address.to_string())
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, key)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT_ENCODING, "identity")
        .body(Full::new(Bytes::from(input)))?;
    let response = sender.send_request(request).await?;
    check_framing(response.status(), response.version(), response.headers())?;
    let mut body = response.into_body();
    let mut frames = ChatFrames::default();
    let mut barrier = Some((pause, resume));
    let mut first_compute = None;
    while let Some(frame) = body.frame().await {
        let frame = frame?
            .into_data()
            .map_err(|_| anyhow::anyhow!("unexpected HTTP trailers"))?;
        frames.push(&frame, checkpoint)?;
        if frames.text_frames > 0
            && let Some((pause, resume)) = barrier.take()
        {
            ensure!(!frames.finish, "no live generation before terminal");
            let stopped = pause.await?;
            check_sole_caller(router_pid, address)?;
            ensure!(
                owned_established_inode(router_pid, address, peer)? == Some(router_inode)
                    && owned_established_inode(caller, peer, address)? == Some(client_inode),
                "lost exact caller-to-router socket"
            );
            first_compute = Some(sample()?);
            resume(stopped).await?;
        }
    }
    // The same body must reach its explicit final chunk, and that body must
    // contain the exact response's SSE terminal. A dropped future cannot
    // hand a baseline to another exchange; process idleness is not a substitute.
    let usage = frames.complete()?;
    let (fd, first) = first_compute.context("no compute sample during streamed generation")?;
    let (end_fd, end) = sample()?;
    ensure!(end_fd == fd, "render descriptor changed during generation");
    end.work_since(first)?;
    Ok(usage)
}

fn check_sole_caller(pid: u32, address: SocketAddrV4) -> Result<()> {
    // In this loopback-only private namespace no other caller may be
    // established while we identify this request's forward and live work.
    let local = format!(
        "{:08X}:{:04X}",
        u32::from_ne_bytes(address.ip().octets()),
        address.port()
    );
    let count = fs::read_to_string(format!("/proc/{pid}/net/tcp"))?
        .lines()
        .skip(1)
        .filter(|line| {
            let mut fields = line.split_whitespace().skip(1);
            fields.next() == Some(local.as_str()) && fields.nth(1) == Some("01")
        })
        .count();
    ensure!(count == 1, "missing or ambiguous caller-to-router sockets");
    Ok(())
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

fn compute(pid: u32) -> Result<(u32, ComputeSample)> {
    let render = fs::metadata(RENDER)?;
    ensure!(render.file_type().is_char_device());
    let dev = fs::canonicalize(format!(
        "/sys/dev/char/{}:{}/device",
        libc::major(render.rdev()),
        libc::minor(render.rdev())
    ))?;
    ensure!(
        dev.file_name().is_some_and(|name| name == PCI)
            && fs::read_to_string(dev.join("vendor"))?.trim() == "0x1002"
            && fs::read_to_string(dev.join("device"))?.trim() == "0x1586"
            && fs::read_link(dev.join("driver"))?.file_name() == Some(OsStr::new("amdgpu")),
        "render node does not resolve to the selected PCI device"
    );
    let mut compute = None;
    for entry in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let entry = entry?;
        if fs::read_link(entry.path()).as_deref().ok() != Some(Path::new(RENDER)) {
            continue;
        }
        let fd_file = fs::metadata(entry.path())?;
        ensure!(fd_file.file_type().is_char_device() && fd_file.rdev() == render.rdev());
        let fd: u32 = entry.file_name().to_str().context("invalid fd")?.parse()?;
        let fdinfo = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))?;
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

#[derive(Clone, Copy, Debug)]
struct ComputeSample {
    client: u64,
    ns: u64,
}

impl ComputeSample {
    // Call only on fdinfo for the executing child's independently verified
    // render node. Neither BDF nor host-wide GPU telemetry is a work witness.
    fn parse(fdinfo: &str) -> Result<Self> {
        let field = |name: &str| -> Result<&str> {
            let mut values = fdinfo.lines().filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key == name).then(|| value.trim())
            });
            let value = values.next().with_context(|| format!("missing {name}"))?;
            ensure!(values.next().is_none(), "duplicate {name}");
            Ok(value)
        };
        ensure!(field("drm-driver")? == "amdgpu" && field("drm-pdev")? == PCI);
        let client = field("drm-client-id")?.parse()?;
        let ns = field("drm-engine-compute")?
            .strip_suffix(" ns")
            .context("unrecognized amdgpu compute unit")?
            .parse()?;
        Ok(Self { client, ns })
    }

    fn work_since(self, previous: Self) -> Result<u64> {
        ensure!(self.client == previous.client, "render client changed");
        self.ns
            .checked_sub(previous.ns)
            .filter(|&n| n > 0)
            .context("no positive compute delta for the bound rendering client")
    }
}
