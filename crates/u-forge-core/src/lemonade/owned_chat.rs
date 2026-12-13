//! Live provenance for the staged native CPU chat route. No embedding-space claim.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};

use super::{
    EmbeddedLemonade,
    process_artifact::{
        FileStamp, LEMOND_2026_50_10_SHA256, ProcessSnapshot, digest_file, digest_reader,
        process_snapshot,
    },
};

const CPU_MEMBERS: &str = include_str!("owned_chat/cpu-b12973.sha256");

pub(super) struct OwnedChat {
    pub(super) launcher: Arc<EmbeddedLemonade>,
    pid: u32,
    port: u16,
    router: ProcessSnapshot,
    cache_root: PathBuf,
    cpu_dir: PathBuf,
}

pub(super) struct BackendProof {
    pid: u32,
    port: u16,
    snapshot: ProcessSnapshot,
}

impl OwnedChat {
    /// Called only after matching the launcher's exact connection, not an
    /// address, enum flag or PID imported through the general client API.
    pub(super) async fn attest(launcher: Arc<EmbeddedLemonade>) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            let pid = launcher.owned_router_pid().context("no spawned router")?;
            let origin = reqwest::Url::parse(launcher.connection().origin())?;
            ensure!(origin.scheme() == "http" && origin.host_str() == Some("127.0.0.1"));
            let port = origin.port().context("no owned router port")?;
            let router = process_snapshot(pid)?;
            ensure!(
                router.parent_pid == std::process::id() && in_group(pid, pid),
                "Lemonade router is not in the launcher's private process group"
            );
            check_environment(pid, false)?;
            let exe = check_exe(pid, &router, LEMOND_2026_50_10_SHA256)
                .context("unverified executing Lemonade router artifact for staged chat")?;
            ensure!(
                router
                    .files
                    .keys()
                    .all(|path| *path == exe || system_library(path)),
                "unverified executable mapping in the owned chat router"
            );
            let cache_root = launcher.data_root().canonicalize()?;
            let cpu_dir = cache_root.join("bin/llamacpp/cpu");
            let proof = Self {
                launcher,
                pid,
                port,
                router,
                cache_root,
                cpu_dir,
            };
            proof.check_router()?;
            Ok(proof)
        })
        .await?
    }

    pub(super) fn check_router(&self) -> Result<()> {
        ensure!(
            !self.launcher.is_shutting_down(),
            "owned chat runtime is shutting down"
        );
        ensure!(
            process_snapshot(self.pid)? == self.router && in_group(self.pid, self.pid),
            "owned chat router process or its artifacts changed"
        );
        check_listener(self.pid, self.port)
    }

    /// Reject unknown cache binaries before authorizing a cold load. This
    /// check is not a substitute for inspecting the child actually chosen by
    /// the router. In particular a matching version.txt proves nothing alone.
    pub(super) async fn preflight_cpu(self: &Arc<Self>) -> Result<()> {
        let owned = self.clone();
        tokio::task::spawn_blocking(move || {
            ensure!(owned.cpu_dir.canonicalize()? == owned.cpu_dir);
            ensure!(fs::read_to_string(owned.cpu_dir.join("version.txt"))?.trim() == "b12973");
            for (digest, name) in cpu_members() {
                let path = owned.cpu_dir.join(name);
                ensure!(
                    path.canonicalize()? == path && digest_file(&path)? == digest,
                    "unverified cached CPU chat artifact: {name}"
                );
            }
            owned.check_router()
        })
        .await?
    }

    /// Initial support is for an exact local single-file GGUF, not remote
    /// checkpoint IDs, aliases, mirrors, companion files or synthetic routes.
    pub(super) fn local_checkpoint(&self, checkpoint: &str) -> Result<PathBuf> {
        let path = Path::new(checkpoint);
        ensure!(
            path.is_absolute() && path.extension().is_some_and(|ext| ext == "gguf"),
            "staged native chat requires a local GGUF checkpoint"
        );
        let path = path.canonicalize()?;
        ensure!(
            path.is_file() && path.starts_with(&self.cache_root),
            "chat checkpoint is outside the owned cache or not a file"
        );
        Ok(path)
    }

    pub(super) async fn attest_backend(
        self: &Arc<Self>,
        pid: u32,
        backend_url: String,
        command: Vec<String>,
        checkpoint: PathBuf,
    ) -> Result<BackendProof> {
        let owned = self.clone();
        tokio::task::spawn_blocking(move || {
            owned.attest_backend_blocking(pid, &backend_url, &command, &checkpoint)
        })
        .await?
    }

    fn attest_backend_blocking(
        &self,
        pid: u32,
        url: &str,
        command: &[String],
        checkpoint: &Path,
    ) -> Result<BackendProof> {
        let snapshot = backend_snapshot(self.pid, pid)?;
        let backend = reqwest::Url::parse(url)?;
        ensure!(backend.scheme() == "http" && backend.host_str() == Some("127.0.0.1"));
        let port = backend.port().context("no native chat child port")?;
        check_environment(pid, true)?;
        let argv = fs::read(format!("/proc/{pid}/cmdline"))?;
        ensure!(
            argv.strip_suffix(&[0]).is_some_and(|argv| argv
                .split(|b| *b == 0)
                .eq(command.iter().map(|arg| arg.as_bytes()))),
            "chat child command disagrees with the executing process"
        );
        let model = native_chat_model(command, port)?.canonicalize()?;
        ensure!(
            model == checkpoint,
            "native CPU child resolved a different chat checkpoint"
        );
        let exe = fs::read_link(format!("/proc/{pid}/exe"))?;
        ensure!(
            exe == self.cpu_dir.join("llama-server"),
            "unverified native CPU chat executable path"
        );
        let expected = cpu_members()
            .find_map(|(digest, name)| (name == "llama-server").then_some(digest))
            .unwrap();
        check_exe(pid, &snapshot, expected)?;
        let mut ggufs = snapshot
            .files
            .keys()
            .filter(|path| path.extension().is_some_and(|ext| ext == "gguf"));
        ensure!(
            ggufs.next() == Some(&model) && ggufs.next().is_none(),
            "native CPU chat requires one mapped GGUF"
        );
        for path in snapshot
            .files
            .keys()
            .filter(|path| **path != model && **path != exe)
        {
            if let Ok(member) = path.strip_prefix(&self.cpu_dir) {
                let expected = cpu_members()
                    .find_map(|(digest, name)| (member == Path::new(name)).then_some(digest));
                ensure!(
                    expected.is_some_and(
                        |digest| digest_file(path).is_ok_and(|actual| actual == digest)
                    ),
                    "unverified mapped CPU chat library"
                );
            } else {
                // The host's normal dynamic loader and platform libraries are
                // part of the local trust base, not llama.cpp package members.
                ensure!(
                    system_library(path),
                    "unverified executable mapping in native chat child"
                );
            }
        }
        let proof = BackendProof {
            pid,
            port,
            snapshot,
        };
        proof.check(self)?;
        Ok(proof)
    }
}

impl BackendProof {
    pub(super) fn check(&self, owned: &OwnedChat) -> Result<()> {
        owned.check_router()?;
        ensure!(
            backend_snapshot(owned.pid, self.pid)? == self.snapshot,
            "native CPU chat child or its artifacts changed"
        );
        check_listener(self.pid, self.port)
    }
}

fn cpu_members() -> impl Iterator<Item = (&'static str, &'static str)> {
    CPU_MEMBERS
        .lines()
        .map(|line| line.split_once("  ").expect("built-in CPU hash manifest"))
}

fn system_library(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    ["/usr/lib", "/usr/lib64", "/lib", "/lib64"]
        .iter()
        .any(|root| path.starts_with(root))
        && [
            "ld-linux-",
            "libc.so.",
            "libm.so.",
            "libstdc++.so.",
            "libgcc_s.so.",
            "libgomp.so.",
            "libmvec.so.",
            "libpthread.so.",
            "librt.so.",
            "libdl.so.",
            "libcrypto.so.",
            "libssl.so.",
            "libz.so.",
            "libzstd.so.",
            "libbrotlicommon.so.",
            "libbrotlidec.so.",
            "libbrotlienc.so.",
            "libdrm.so.",
            "libdrm_amdgpu.so.",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn check_exe(pid: u32, snapshot: &ProcessSnapshot, expected: &str) -> Result<PathBuf> {
    let proc_exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let mut exe = File::open(&proc_exe)?;
    let stamp = FileStamp::from(exe.metadata()?);
    let path = fs::read_link(&proc_exe)?;
    ensure!(
        snapshot
            .files
            .get(&path)
            .is_some_and(|(_, mapped)| *mapped == stamp),
        "executing binary does not match its mapped artifact"
    );
    ensure!(
        digest_reader(&mut exe)? == expected,
        "executing artifact checksum mismatch"
    );
    Ok(path)
}

fn check_environment(pid: u32, child: bool) -> Result<()> {
    let data = fs::read(format!("/proc/{pid}/environ"))?;
    ensure!(
        !data
            .split(|b| *b == 0)
            .any(|var| unverified_environment(var, child)),
        "unverified chat execution environment"
    );
    Ok(())
}

fn unverified_environment(var: &[u8], child: bool) -> bool {
    let Some(eq) = var.iter().position(|byte| *byte == b'=') else {
        return false;
    };
    let name = &var[..eq];
    let value = &var[eq + 1..];
    // The Rust client disables proxies for the router hop. The router's
    // native HTTP client is a separate hop; don't give it a proxy environment
    // and then mistake the local child's idle listener for route evidence.
    (!value.is_empty()
        && (matches!(name, b"LD_PRELOAD" | b"LD_AUDIT")
            || [b"http_proxy".as_slice(), b"https_proxy", b"all_proxy"]
                .iter()
                .any(|proxy| name.eq_ignore_ascii_case(proxy))))
        || (child && (name.starts_with(b"LLAMA_ARG_") || name.starts_with(b"GGML_")))
}

#[cfg(test)]
#[test]
fn owned_router_rejects_proxy_environment() {
    for var in [
        b"http_proxy=fixture".as_slice(),
        b"ALL_PROXY=fixture",
        b"HTTPS_PROXY=fixture",
    ] {
        assert!(unverified_environment(var, false));
    }
    assert!(!unverified_environment(b"NO_PROXY=127.0.0.1", false));
    assert!(!unverified_environment(b"http_proxy=", false));
}

fn backend_snapshot(router_pid: u32, pid: u32) -> Result<ProcessSnapshot> {
    ensure!(
        pid > 1 && in_group(pid, router_pid),
        "chat child is outside the owned process group"
    );
    let snapshot = process_snapshot(pid)?;
    ensure!(
        snapshot.parent_pid == router_pid,
        "chat child is not a direct child of the verified router"
    );
    Ok(snapshot)
}

fn in_group(pid: u32, group: u32) -> bool {
    // Only compares the kernel's process group; sends no signal.
    i32::try_from(pid)
        .ok()
        .zip(i32::try_from(group).ok())
        .is_some_and(|(pid, group)| unsafe { libc::getpgid(pid) == group })
}

fn check_listener(pid: u32, port: u16) -> Result<()> {
    // /proc/<pid>/net/tcp is namespace-wide; require the matching listening
    // inode to be open in *this* process. Health cannot supply ownership.
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let local = format!("0100007F:{port:04X}");
    let table = fs::read_to_string(proc.join("net/tcp"))?;
    let mut listeners = table.lines().skip(1).filter_map(|line| {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        (fields.len() > 9 && fields[1] == local && fields[3] == "0A").then(|| fields[9])
    });
    let inode = listeners
        .next()
        .context("no owned chat loopback listener")?;
    ensure!(
        listeners.next().is_none(),
        "ambiguous chat loopback listener"
    );
    let socket = format!("socket:[{inode}]");
    ensure!(
        fs::read_dir(proc.join("fd"))?
            .filter_map(|entry| entry.ok())
            .any(|entry| fs::read_link(entry.path()).is_ok_and(|link| link == Path::new(&socket))),
        "chat loopback listener is not held by the executing process"
    );
    Ok(())
}

/// Fail closed on alternate engines, proxying, speculative/draft routes and
/// command/profile shapes not covered by this private native route.
fn native_chat_model(command: &[String], port: u16) -> Result<&Path> {
    let mut args = command.iter().skip(1).map(String::as_str);
    let mut model = None;
    let mut actual_port = None;
    while let Some(arg) = args.next() {
        match arg {
            "-m" | "--model" if model.is_none() => model = args.next().map(Path::new),
            "--port" if actual_port.is_none() => {
                actual_port = Some(args.next().context("no child port")?.parse()?)
            }
            "--metrics" | "--jinja" | "--no-jinja" => {}
            "--ctx-size" | "--parallel" | "-np" | "--batch-size" | "-b" | "--ubatch-size"
            | "-ub" | "--threads" | "-t" | "-lv" => {
                args.next()
                    .context("missing native chat argument value")?
                    .parse::<u32>()?;
            }
            _ => anyhow::bail!("unsupported native CPU chat launch argument"),
        }
    }
    let model = model.context("no natively loaded chat GGUF")?;
    ensure!(
        actual_port == Some(port)
            && model.is_absolute()
            && model.extension().is_some_and(|ext| ext == "gguf")
    );
    Ok(model)
}
