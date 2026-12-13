//! One authenticated POST, accepted socket, first text, GPU delta and HTTP/SSE
//! terminal. No baseline, completed-work credential or bearer key escapes.

use std::{
    ffi::OsStr,
    fs,
    net::SocketAddrV4,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use http_body_util::BodyExt;
use hyper::{StatusCode, Version, header};
use tokio_util::sync::CancellationToken as Discard;

use super::{check_namespace, frames::ChatFrames};
use crate::lemonade::{
    listener::owned_established_inode,
    owned_http::{OwnedHttp, PreparedRequest},
    vulkan_trust::{BoundVulkan, PCI},
};

#[cfg(test)]
mod tests;

const RENDER: &str = "/dev/dri/renderD128";

pub(super) struct Resident {
    pub(super) child: Arc<BoundVulkan>,
    fd: u32,
    client: u64,
}

impl Resident {
    pub(super) fn bind(child: Arc<BoundVulkan>) -> Result<Self> {
        let (fd, sample) = compute(child.pid())?;
        child.check_process()?;
        Ok(Self {
            child,
            fd,
            client: sample.client,
        })
    }

    fn sample(&self) -> Result<(u32, ComputeSample)> {
        self.child.check_process()?;
        let (fd, sample) = compute(self.child.pid())?;
        ensure!(
            fd == self.fd && sample.client == self.client,
            "resident Vulkan render allocation changed"
        );
        self.child.check_process()?;
        Ok((fd, sample))
    }

    pub(super) async fn check_ready(&self, http: &OwnedHttp) -> Result<()> {
        check_namespace()?;
        self.child.check_ready(http).await?;
        self.sample()?;
        Ok(())
    }

    pub(super) async fn run(
        &self,
        http: &OwnedHttp,
        request: PreparedRequest,
        discard: &Discard,
        #[cfg(test)] barrier: Option<super::live::FirstTextBarrier>,
    ) -> Result<(String, (u64, u64))> {
        check_namespace()?;
        self.sample()?;
        let router_pid = http.router.pid();
        let address = http.router.address();
        let peer = request.peer();
        let caller = std::process::id();
        let client_inode = owned_established_inode(caller, peer, address)?
            .context("caller does not own its established socket")?;
        let router_inode = owned_established_inode(router_pid, address, peer)?
            .context("owned router lost its prepared peer before POST")?;

        let check_caller = || {
            check_sole_caller(router_pid, address)?;
            ensure!(
                owned_established_inode(router_pid, address, peer)? == Some(router_inode)
                    && owned_established_inode(caller, peer, address)? == Some(client_inode),
                "lost exact caller-to-router socket"
            );
            Ok(())
        };
        check_caller()?;
        self.child.check_no_forwarding_sockets()?;
        let output = observe(
            request,
            self.child.model().to_str().context("invalid model path")?,
            discard,
            || {
                check_namespace()?;
                check_caller()?;
                self.child.check_forwarding_sockets()?;
                self.sample()
            },
            || self.sample(),
            async || {
                #[cfg(test)]
                if let Some(barrier) = barrier {
                    barrier.hold(self.child.pid(), router_pid, discard).await?;
                }
                Ok(())
            },
        )
        .await?;
        self.check_ready(http).await?;
        Ok(output)
    }
}

// Private to this module. The offline tests vary observations, never the
// parser, prepared HTTP request, body reader or terminal requirements.
async fn observe(
    request: PreparedRequest,
    checkpoint: &str,
    discard: &Discard,
    first: impl FnOnce() -> Result<(u32, ComputeSample)>,
    last: impl FnOnce() -> Result<(u32, ComputeSample)>,
    on_first: impl AsyncFnOnce() -> Result<()>,
) -> Result<(String, (u64, u64))> {
    let mut wire = request.stream().await?;
    let response = &mut wire.response;
    check_framing(response.status(), response.version(), response.headers())?;
    let body = response.body_mut();
    let mut frames = ChatFrames::default();
    let mut first = Some((first, on_first));
    let mut first_compute = None;
    while let Some(frame) = body.frame().await {
        let frame = frame?
            .into_data()
            .map_err(|_| anyhow::anyhow!("unexpected HTTP trailers"))?;
        frames.push(&frame, checkpoint, discard.is_cancelled())?;
        if frames.text_frames > 0
            && let Some((sample, on_first)) = first.take()
        {
            ensure!(!frames.finish, "no live generation before terminal");
            first_compute = Some(sample()?);
            on_first().await?;
        }
    }
    // No cached probe: only the same live response can reach this point.
    if discard.is_cancelled() {
        frames.discard();
    }
    let output = frames.complete()?;
    let (fd, first) = first_compute.context("no compute sample during streamed generation")?;
    let (end_fd, end) = last()?;
    ensure!(end_fd == fd, "render descriptor changed during generation");
    end.work_since(first)?;
    Ok(output)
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

pub(super) fn render_device() -> Result<u64> {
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
    Ok(render.rdev())
}

fn compute(pid: u32) -> Result<(u32, ComputeSample)> {
    let render = render_device()?;
    let mut compute = None;
    for entry in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let entry = entry?;
        if fs::read_link(entry.path()).as_deref().ok() != Some(Path::new(RENDER)) {
            continue;
        }
        let fd_file = fs::metadata(entry.path())?;
        ensure!(fd_file.file_type().is_char_device() && fd_file.rdev() == render);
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
