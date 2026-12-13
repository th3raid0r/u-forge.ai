//! Linux x86_64 trust for a single pinned private native Vulkan cohort.
//! This is evidence, not a route, dispatch capability or recovery authority.

use std::{
    ffi::OsStr,
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::net::TcpStream;

use super::{
    listener::{loopback_listener, owned_established_inode, owns_accepted_socket},
    owned_http::OwnedHttp,
    owned_native::OwnedNative,
    process_artifact::{ProcessSnapshot, process_snapshot},
};

mod artifacts;
use artifacts::Artifacts;

const PCI: &str = "0000:c3:00.0";
const RENDER: &str = "/dev/dri/renderD128";
pub(super) const DEVICE: &str = "Vulkan0";
pub(super) const CONTEXT: u64 = 2048;
pub(super) const MAX_TOKENS: u64 = 96;
pub(super) const LOAD_ARGS: &str = "--gpu-layers all --fit off --load-mode mmap --parallel 1 --threads 4 --ubatch-size 128 --slots";
const RELEASE: &str = "2026.50.10";

pub(super) struct Pid(OwnedFd);

impl Pid {
    pub(super) fn open(pid: u32) -> Result<Self> {
        // SAFETY: pidfd_open returns a new owned fd on success.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        ensure!(fd >= 0, "missing exact PID handle for the owned process");
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
    }

    pub(super) fn exited(&self) -> Result<bool> {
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

/// Preflight is separate from resident identity and from observed GPU work.
pub(super) struct PinnedVulkan {
    router: Arc<OwnedNative>,
    model_id: String,
    artifacts: Artifacts,
}

impl PinnedVulkan {
    /// Only a cold private launch is supported. No paths, ids, or health
    /// payloads obtained from a general Lemonade connection can confer trust.
    pub(super) async fn preflight(http: &OwnedHttp, model_id: &str, model: &Path) -> Result<Self> {
        ensure!(!model_id.is_empty(), "missing exact model id");
        let router = http.router.clone();
        let launcher = router.launcher.clone();
        let model = model.to_owned();
        let artifacts = launcher
            .with_snapshot_in_blocking({
                let router = router.clone();
                move || Artifacts::verify(&router, &model)
            })
            .await?;
        let health: Value = http.get("/health").await?;
        ensure!(
            health["version"] == RELEASE
                && health["all_models_loaded"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                && !launcher
                    .diagnostics()
                    .iter()
                    .any(|line| line.contains("llama_prepare_model_devices:")),
            "Vulkan preflight requires a cold private router on the pinned release"
        );
        Ok(Self {
            router,
            model_id: model_id.to_owned(),
            artifacts,
        })
    }

    fn check_owner(&self, http: &OwnedHttp) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.router, &http.router),
            "not the attested Vulkan owner"
        );
        self.router.check_router()
    }

    pub(super) async fn bind(self, http: &OwnedHttp) -> Result<Arc<BoundVulkan>> {
        self.check_owner(http)?;
        // Wait for the pinned cold-load diagnostics to reach the capture
        // ring. Never derive child identity or execution from those lines.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Err(error) = loaded_offload(&self.router.launcher.diagnostics()) {
            if tokio::time::Instant::now() >= deadline {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let row = load_row(
            &http.get("/health").await?,
            &self.model_id,
            &self.artifacts.model,
        )?;
        let pid = row.pid;
        let handle = Pid::open(pid)?;
        let snapshot = process_snapshot(pid)?;
        let exe = self.artifacts.dir.join("llama-server");
        let args: Vec<_> = [
            exe.to_str().context("invalid Vulkan executable path")?,
            "-m",
            self.artifacts.model.to_str().context("invalid GGUF path")?,
            "--ctx-size",
            &CONTEXT.to_string(),
            "--device",
            DEVICE,
            "--port",
            &row.address.port().to_string(),
            "--jinja",
            "--metrics",
            "-lv",
            "4",
        ]
        .into_iter()
        .chain(LOAD_ARGS.split_whitespace())
        .map(str::to_owned)
        .collect();
        ensure!(row.argv == args, "unexpected native Vulkan launch profile");
        ensure!(
            row.address != self.router.address(),
            "backend points back at router"
        );
        check_mappings(&self.artifacts, &snapshot, &exe)?;
        let bound = Arc::new(BoundVulkan {
            pinned: self,
            listener: loopback_listener(pid, row.address.port())?,
            row,
            snapshot,
            handle,
        });
        bound.check_process()?;
        Ok(bound)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct LoadedRow {
    pid: u32,
    address: SocketAddrV4,
    argv: Vec<String>,
}

fn load_row(health: &Value, model_id: &str, model: &Path) -> Result<LoadedRow> {
    let Some([row]) = health["all_models_loaded"].as_array().map(Vec::as_slice) else {
        anyhow::bail!("expected exactly one loaded Vulkan model");
    };
    ensure!(
        row["device"] != "cpu" && row["recipe_options"]["llamacpp_backend"] != "cpu",
        "CPU fallback is not a Vulkan candidate"
    );
    ensure!(
        health["version"] == RELEASE
            && row["model_name"] == model_id
            && row["checkpoint"] == model.to_str().context("invalid GGUF path")?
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
        "unsupported, non-idle or fallback Vulkan profile"
    );
    let pid = row["pid"]
        .as_u64()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .context("missing native child PID")? as u32;
    let url = row["backend_url"]
        .as_str()
        .context("missing native child URL")?;
    let port: u16 = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|url| url.strip_suffix("/v1"))
        .context("not the exact IPv4 loopback backend URL")?
        .parse()?;
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    ensure!(port != 0 && url == format!("http://{address}/v1"));
    let argv: Vec<String> = serde_json::from_value(row["launch_command"].clone())?;
    ensure!(!argv.is_empty(), "missing native child argv");
    Ok(LoadedRow { pid, address, argv })
}

pub(super) struct BoundVulkan {
    pinned: PinnedVulkan,
    row: LoadedRow,
    snapshot: ProcessSnapshot,
    listener: u64,
    handle: Pid,
}

impl BoundVulkan {
    pub(super) fn check_process(&self) -> Result<()> {
        let router = &self.pinned.router;
        let pid = self.row.pid;
        router.check_router()?;
        self.pinned.artifacts.check()?;
        ensure!(
            !self.handle.exited()? && process_snapshot(pid)? == self.snapshot,
            "native Vulkan child identity or mapped artifacts changed"
        );
        // SAFETY: getpgid/getsid query the PID and do not modify the process.
        ensure!(
            self.snapshot.parent_pid == router.pid()
                && unsafe { libc::getpgid(pid as i32) } == router.pid() as i32
                && unsafe { libc::getsid(pid as i32) } == router.pid() as i32
                && fs::read_link(format!("/proc/{pid}/ns/net"))?
                    == fs::read_link("/proc/self/ns/net")?
                && fs::read_link(format!("/proc/{pid}/exe"))?
                    == self.pinned.artifacts.dir.join("llama-server")
                && loopback_listener(pid, self.row.address.port())? == self.listener,
            "backend escaped the exact owned process, session or listener"
        );
        let argv = fs::read(format!("/proc/{pid}/cmdline"))?;
        ensure!(
            argv.strip_suffix(&[0])
                .is_some_and(|data| data.split(|b| *b == 0).eq(self
                    .row
                    .argv
                    .iter()
                    .map(|s| s.as_bytes()))),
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
        ensure!(!self.handle.exited()?);
        Ok(())
    }

    async fn check_ready(&self, http: &OwnedHttp) -> Result<()> {
        self.pinned.check_owner(http)?;
        let row = load_row(
            &http.get("/health").await?,
            &self.pinned.model_id,
            &self.pinned.artifacts.model,
        )?;
        ensure!(row == self.row, "Vulkan load identity or profile changed");
        self.check_process()
    }

    /// Obtain live two-sided socket provenance before any HTTP bytes. The
    /// adapter must use this socket for the very exchange being sampled.
    pub(super) async fn connect(
        self: &Arc<Self>,
        http: &OwnedHttp,
    ) -> Result<(TcpStream, CallerHop)> {
        self.check_ready(http).await?;
        let router = &self.pinned.router;
        let stream = TcpStream::connect(router.address()).await?;
        let SocketAddr::V4(peer) = stream.local_addr()? else {
            anyhow::bail!("not an IPv4 client socket");
        };
        let client_inode = owned_established_inode(std::process::id(), peer, router.address())?
            .context("caller does not own its established socket")?;
        let router_inode = loop {
            router.check_router()?;
            if let Some(inode) = owned_established_inode(router.pid(), router.address(), peer)? {
                break inode;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        Ok((
            stream,
            CallerHop {
                bound: self.clone(),
                peer,
                client_inode,
                router_inode,
            },
        ))
    }

    pub(super) fn model(&self) -> &Path {
        &self.pinned.artifacts.model
    }

    #[cfg(test)]
    pub(super) fn process(&self) -> (u32, u64, SocketAddrV4) {
        (self.row.pid, self.listener, self.row.address)
    }

    #[cfg(test)]
    pub(super) fn exited(&self) -> Result<bool> {
        self.handle.exited()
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
            dev.file_name().is_some_and(|name| name == PCI)
                && fs::read_to_string(dev.join("vendor"))?.trim() == "0x1002"
                && fs::read_to_string(dev.join("device"))?.trim() == "0x1586"
                && fs::read_link(dev.join("driver"))?.file_name() == Some(OsStr::new("amdgpu")),
            "render node does not resolve to the selected PCI device"
        );
        let mut compute = None;
        for entry in fs::read_dir(format!("/proc/{}/fd", self.row.pid))? {
            let entry = entry?;
            if fs::read_link(entry.path()).as_deref().ok() != Some(Path::new(RENDER)) {
                continue;
            }
            let fd_file = fs::metadata(entry.path())?;
            ensure!(fd_file.file_type().is_char_device() && fd_file.rdev() == render.rdev());
            let fd: u32 = entry.file_name().to_str().context("invalid fd")?.parse()?;
            let fdinfo = fs::read_to_string(format!("/proc/{}/fdinfo/{fd}", self.row.pid))?;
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

    fn check_forwarding(&self) -> Result<()> {
        // The model is producing this private router's only in-flight
        // request. Require the actual established/accepted endpoints, not
        // merely a SYN handshake against the expected child listener.
        let prefix = format!("0100007F:{:04X}", self.row.address.port());
        let mut matches = 0;
        for line in fs::read_to_string(format!("/proc/{}/net/tcp", self.row.pid))?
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
                owns_accepted_socket(self.row.pid, self.row.address, peer)?
                    && owns_accepted_socket(self.pinned.router.pid(), peer, self.row.address)?,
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

fn check_mappings(artifacts: &Artifacts, snapshot: &ProcessSnapshot, exe: &Path) -> Result<()> {
    let dir = &artifacts.dir;
    for path in [exe, artifacts.model.as_path()] {
        ensure!(
            snapshot
                .files
                .get(path)
                .is_some_and(|(_, stamp)| Some(stamp) == artifacts.mapped.get(path)),
            "missing pinned mapped executable or checkpoint"
        );
    }
    for required in [
        "libllama-server-impl.so",
        "libllama-common.so.1.1.0",
        "libllama.so.1.1.0",
        "libggml.so.1.1.1",
        "libggml-base.so.1.1.1",
        "libggml-vulkan.so",
    ] {
        ensure!(
            snapshot.files.contains_key(&dir.join(required)),
            "missing mapped backend member {required}"
        );
    }
    let mut loader = false;
    let mut icd = false;
    for path in snapshot.files.keys() {
        if path == &artifacts.model {
            continue;
        }
        ensure!(
            path.extension().is_none_or(|ext| ext != "gguf"),
            "unexpected second GGUF mapped"
        );
        if path.starts_with(dir) {
            ensure!(
                artifacts.mapped.get(path) == Some(&snapshot.files[path].1),
                "mapped backend member disagrees with pinned Vulkan cache"
            );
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
    Ok(())
}

/// This witness names a particular accepted caller hop and bound child. It
/// cannot start another request, and may only be sampled once.
pub(super) struct CallerHop {
    bound: Arc<BoundVulkan>,
    peer: SocketAddrV4,
    client_inode: u64,
    router_inode: u64,
}

impl CallerHop {
    /// Sample while the single pool's only request is producing text, not
    /// from host-wide counters or a known-idle before/after load window.
    pub(super) fn sample(self) -> Result<WorkProbe> {
        let bound = &self.bound;
        bound.check_process()?;
        let router = &bound.pinned.router;
        ensure!(
            owned_established_inode(router.pid(), router.address(), self.peer)?
                == Some(self.router_inode)
                && owned_established_inode(std::process::id(), self.peer, router.address())?
                    == Some(self.client_inode),
            "lost exact caller-to-router socket"
        );
        bound.check_forwarding()?;
        let (fd, sample) = bound.compute()?;
        Ok(WorkProbe {
            bound: self.bound,
            fd,
            sample,
        })
    }
}

pub(super) struct WorkProbe {
    bound: Arc<BoundVulkan>,
    fd: u32,
    sample: ComputeSample,
}

impl WorkProbe {
    /// The adapter still owns the same exchange and must independently prove
    /// its correlated HTTP terminal. Positive GPU work is not quiescence.
    pub(super) async fn finish(self, http: &OwnedHttp) -> Result<VulkanCandidate> {
        self.bound.check_ready(http).await?;
        let (fd, end) = self.bound.compute()?;
        ensure!(fd == self.fd, "render descriptor changed during generation");
        end.work_since(self.sample)?;
        self.bound.check_process()?;
        Ok(VulkanCandidate { bound: self.bound })
    }
}

/// Positive work on one exact loaded child, for evaluation only. Not an
/// admission lease, a terminal receipt or a capability exposed to routing.
pub(super) struct VulkanCandidate {
    bound: Arc<BoundVulkan>,
}

impl VulkanCandidate {
    pub(super) async fn revalidate(&self, http: &OwnedHttp) -> Result<()> {
        self.bound.check_ready(http).await
    }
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

fn loaded_offload(log: &[String]) -> Result<()> {
    // Only the fresh isolated one-load cohort may use this additional check.
    // This diagnostic stream is not process or work authority.
    for (signature, expected) in [
        (
            "llama_prepare_model_devices: using device ",
            "Vulkan0 (AMD Radeon 8060S Graphics (RADV STRIX_HALO)) (0000:c3:00.0) - ",
        ),
        ("load_tensors: offloaded ", "43/43 layers to GPU"),
        ("new slot, n_ctx = ", "2048"),
    ] {
        let mut entries = log.iter().filter_map(|line| {
            let (prefix, detail) = line.split_once(signature)?;
            prefix.contains("(Process)").then_some(detail)
        });
        let actual = entries.next().context("missing child load evidence")?;
        let matches = if expected.ends_with(" - ") {
            actual.starts_with(expected)
        } else {
            actual == expected
        };
        ensure!(
            matches && entries.next().is_none(),
            "ambiguous or wrong child load evidence: {signature}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn offload_needs_explicit_device_positive_layers_and_exact_context() {
        let good = [
            format!(
                "[Info] (Process) llama_prepare_model_devices: using device {DEVICE} (AMD Radeon 8060S Graphics (RADV STRIX_HALO)) ({PCI}) - 120000 MiB free"
            ),
            "[Info] (Process) load_tensors: offloaded 43/43 layers to GPU".into(),
            format!("[Info] (Process) slot load_model: new slot, n_ctx = {CONTEXT}"),
        ];
        loaded_offload(&good).unwrap();
        assert!(loaded_offload(&good[..1]).is_err());
        for (i, from, to) in [
            (0, DEVICE, "Vulkan1"),
            (1, "43/43", "0/43"),
            (2, "2048", "1024"),
        ] {
            let mut drift = good.clone();
            drift[i] = drift[i].replace(from, to);
            assert!(loaded_offload(&drift).is_err());
        }
        let mut ambiguous = good.to_vec();
        ambiguous.push(good[0].clone());
        assert!(loaded_offload(&ambiguous).is_err());
    }

    #[test]
    fn loaded_profile_rejects_model_backend_or_device_fallback() {
        let model_id = "test-id";
        let model = Path::new("/fixture.gguf");
        let row = json!({
            "model_name": model_id, "checkpoint": model,
            "recipe":"llamacpp", "device":"gpu", "type":"llm", "loaded":true, "status":"ready",
            "backend_alive":true, "is_busy":false, "is_streaming":false,
            "pid":123, "backend_url":"http://127.0.0.1:13307/v1", "launch_command":["llama-server"],
            "recipe_options":{"ctx_size":CONTEXT, "llamacpp_backend":"vulkan", "llamacpp_device":DEVICE, "llamacpp_args":LOAD_ARGS},
        });
        let health = json!({"version":"2026.50.10", "all_models_loaded":[row]});
        load_row(&health, model_id, model).unwrap();
        for (ptr, value) in [
            ("/model_name", json!("other")),
            ("/checkpoint", json!("/different.gguf")),
            ("/recipe_options/llamacpp_backend", json!("cpu")),
            ("/recipe_options/llamacpp_device", json!("Vulkan1")),
            ("/recipe_options/ctx_size", json!(1024)),
            ("/is_streaming", json!(true)),
            ("/pid", json!(0)),
            ("/backend_url", json!("http://127.0.0.1:13307/v1?alias=1")),
            ("/launch_command", json!([])),
        ] {
            let mut wrong = health.clone();
            *wrong["all_models_loaded"][0].pointer_mut(ptr).unwrap() = value;
            assert!(
                load_row(&wrong, model_id, model).is_err(),
                "accepted drift in {ptr}"
            );
        }
        assert!(
            load_row(
                &json!({"version":"2026.50.10", "all_models_loaded":[row, row]}),
                model_id,
                model
            )
            .is_err()
        );
    }
}
