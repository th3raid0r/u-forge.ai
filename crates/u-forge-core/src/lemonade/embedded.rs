//! Owned Embeddable Lemonade process lifecycle.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use super::{LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, client::EmbeddedLiveness};
use crate::queue::{CancellationToken, InferenceError};

#[cfg(target_os = "linux")]
mod exact_tree;

#[cfg(target_os = "linux")]
async fn retire_unready_isolated(child: &tokio::sync::Mutex<Option<Child>>) -> Result<()> {
    exact_tree::stop(child, true, Duration::ZERO)
        .await
        .map_err(|error| {
            tracing::error!(%error, "Could not confirm retirement of unready private CPU runtime");
            super::cpu_chat::CpuChatLaunchError::retirement_unconfirmed(error).into()
        })
}

const PORT_START: u16 = 13305;
const PORT_END: u16 = 13315;
const MAX_DIAGNOSTIC_LINES: usize = 200;
#[cfg(unix)]
const TERMINATE_SIGNAL: i32 = libc::SIGTERM;
#[cfg(unix)]
const KILL_SIGNAL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const TERMINATE_SIGNAL: i32 = 0;
#[cfg(not(unix))]
const KILL_SIGNAL: i32 = 0;

#[derive(Debug, Error)]
pub enum EmbeddedRuntimeError {
    #[error("embedded Lemonade artifact is unavailable at {0}")]
    MissingArtifact(PathBuf),
    #[error("no private Lemonade port was available in 13305..=13315")]
    NoPort,
    #[error("embedded Lemonade failed to become ready: {0}")]
    Readiness(String),
}

// A snapshot is disposable until a child starts. Once it can serve, release
// it only after exact retirement and after the last artifact reader has left.
struct PrivateSnapshot {
    root: tempfile::TempDir,
    retirement_required: AtomicBool,
}

impl PrivateSnapshot {
    fn new(root: tempfile::TempDir) -> Self {
        Self {
            root,
            retirement_required: AtomicBool::new(false),
        }
    }

    fn confirm_retirement(&self) {
        self.retirement_required.store(false, Ordering::Relaxed);
    }
}

impl Drop for PrivateSnapshot {
    fn drop(&mut self) {
        // An unconfirmed retirement (including a dropped startup future) is
        // not permission to delete files a descendant may still use.
        self.root
            .disable_cleanup(*self.retirement_required.get_mut());
    }
}

/// Handle for one process that u-forge itself launched.
pub struct EmbeddedLemonade {
    connection: Arc<LemonadeConnection>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    diagnostics: Arc<Mutex<VecDeque<String>>>,
    data_root: PathBuf,
    shutting_down: Arc<AtomicBool>,
    shutdown_complete: AtomicBool,
    // Serializes ordinary shutdown with staged retirement. Only the ordinary
    // path installs a task; aborting a waiter must not abort or resend it.
    shutdown_lock: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    // The outer Option identifies isolated launches even after retirement
    // takes their snapshot. An idle adapter can retain this launcher, not
    // the retired files.
    private_snapshot: Option<Mutex<Option<Arc<PrivateSnapshot>>>>,
    #[cfg(target_os = "linux")]
    native_attempt_recovery: Mutex<Option<crate::queue::admission::AttemptRecovery>>,
    #[cfg(target_os = "linux")]
    isolated_embedding_gate: Arc<tokio::sync::RwLock<()>>,
    #[cfg(target_os = "linux")]
    direct_teardown_started: AtomicBool,
}

impl EmbeddedLemonade {
    pub async fn launch() -> Result<Arc<Self>> {
        let binary = embedded_binary_path()?;
        let data_root = private_cache_root()?;
        migrate_legacy_cache(&data_root)?;
        Self::launch_from(
            binary,
            data_root,
            PORT_START..=PORT_END,
            LemonadeTimeouts::default(),
        )
        .await
    }

    pub(super) async fn launch_from(
        binary: PathBuf,
        data_root: PathBuf,
        ports: impl IntoIterator<Item = u16>,
        timeouts: LemonadeTimeouts,
    ) -> Result<Arc<Self>> {
        Self::launch_inner(binary, data_root, ports, timeouts, None).await
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn launch_isolated(
        binary: PathBuf,
        data_root: PathBuf,
        port: u16,
        root: tempfile::TempDir,
        cancellation: &CancellationToken,
    ) -> Result<Arc<Self>> {
        Self::launch_inner(
            binary,
            data_root,
            [port],
            LemonadeTimeouts::default(),
            Some((root, cancellation)),
        )
        .await
    }

    async fn launch_inner(
        binary: PathBuf,
        data_root: PathBuf,
        ports: impl IntoIterator<Item = u16>,
        timeouts: LemonadeTimeouts,
        private: Option<(tempfile::TempDir, &CancellationToken)>,
    ) -> Result<Arc<Self>> {
        let (mut private_snapshot, cancellation) = private.map_or((None, None), |(root, token)| {
            (Some(PrivateSnapshot::new(root)), Some(token))
        });
        let isolated = private_snapshot.is_some();
        if let Some(token) = cancellation {
            token.check_cancelled()?;
        }
        let total_start = std::time::Instant::now();
        if !binary.is_file() {
            return Err(EmbeddedRuntimeError::MissingArtifact(binary).into());
        }
        let package_root = binary.parent().context("lemond path has no parent")?;
        let prepare_start = std::time::Instant::now();
        if !isolated {
            migrate_packaged_models(package_root, &data_root)?;
            prepare_private_root(package_root, &data_root)?;
        }
        let prepare_duration_us = prepare_start.elapsed().as_micros() as u64;

        let secret = |name| {
            (!isolated)
                .then(|| std::env::var(name).ok())
                .flatten()
                .filter(|key| !key.is_empty())
                .unwrap_or_else(random_secret)
        };
        let api_key = secret("LEMONADE_API_KEY");
        let admin_key = secret("LEMONADE_ADMIN_API_KEY");
        let diagnostics = Arc::new(Mutex::new(VecDeque::new()));

        let mut port_probe_duration_us = 0_u64;
        for port in ports {
            let port_start = std::time::Instant::now();
            if !port_is_available(port).await {
                port_probe_duration_us += port_start.elapsed().as_micros() as u64;
                continue;
            }
            port_probe_duration_us += port_start.elapsed().as_micros() as u64;
            let connection = LemonadeConnection::with_credentials(
                &format!("http://127.0.0.1:{port}/v1"),
                LemonadeOwnership::Embedded,
                Some(api_key.clone()),
                Some(admin_key.clone()),
                timeouts,
            )?;
            let mut command = embedded_command(
                &binary,
                &data_root,
                port,
                api_key.as_str(),
                admin_key.as_str(),
            );
            if isolated {
                command
                    .env_clear()
                    .env("LEMONADE_API_KEY", &api_key)
                    .env("LEMONADE_ADMIN_API_KEY", &admin_key)
                    .env("HF_HUB_OFFLINE", "1")
                    .env("LEMONADE_BACKEND_WATCHDOG", "0")
                    .env("HOME", &data_root)
                    .env("XDG_CACHE_HOME", data_root.join("xdg-cache"))
                    .env("XDG_CONFIG_HOME", data_root.join("xdg-config"))
                    .env("XDG_DATA_HOME", data_root.join("xdg-data"))
                    .env("TMPDIR", &data_root)
                    .env("PATH", "/usr/bin:/bin")
                    .current_dir(&data_root);
            }
            #[cfg(target_os = "linux")]
            if isolated {
                exact_tree::configure_private_session(&mut command);
            }
            if !isolated {
                configure_process_group(&mut command);
            }
            if let Some(token) = cancellation {
                token.check_cancelled()?;
            }
            let spawn_start = std::time::Instant::now();
            let mut child = command
                .spawn()
                .with_context(|| format!("failed to launch {}", binary.display()))?;
            if let Some(snapshot) = &mut private_snapshot {
                *snapshot.retirement_required.get_mut() = true;
            }
            #[cfg(target_os = "linux")]
            let connection = connection.with_owned_router_pid(child.id());
            let connection = Arc::new(connection);
            let spawn_duration_us = spawn_start.elapsed().as_micros() as u64;
            if let Some(stdout) = child.stdout.take() {
                capture_output(
                    stdout,
                    diagnostics.clone(),
                    "stdout",
                    api_key.clone(),
                    admin_key.clone(),
                );
            }
            if let Some(stderr) = child.stderr.take() {
                capture_output(
                    stderr,
                    diagnostics.clone(),
                    "stderr",
                    api_key.clone(),
                    admin_key.clone(),
                );
            }
            let child = Arc::new(tokio::sync::Mutex::new(Some(child)));
            let readiness_start = std::time::Instant::now();
            let readiness = wait_until_ready(connection.clone(), child.clone(), isolated);
            let ready = if let Some(token) = cancellation {
                // Only interrupt the probe, not the task that owns the Child.
                // The error path below retires and reaps it before returning.
                tokio::select! {
                    biased;
                    _ = token.cancelled() => Err(InferenceError::Cancelled.into()),
                    ready = readiness => ready,
                }
            } else {
                readiness.await
            };
            match ready {
                Ok(()) => {
                    tracing::info!(
                        port,
                        prepare_duration_us,
                        port_probe_duration_us,
                        spawn_duration_us,
                        readiness_duration_us = readiness_start.elapsed().as_micros() as u64,
                        duration_us = total_start.elapsed().as_micros() as u64,
                        "Embedded Lemonade launched"
                    );
                    let shutting_down = Arc::new(AtomicBool::new(false));
                    // Leave the exact router Child unreaped until isolated
                    // retirement; only that owner may signal the group.
                    if !isolated {
                        monitor_child_exit(
                            child.clone(),
                            diagnostics.clone(),
                            shutting_down.clone(),
                        );
                    }
                    return Ok(Arc::new(Self {
                        connection,
                        child,
                        diagnostics,
                        data_root,
                        shutting_down,
                        shutdown_complete: AtomicBool::new(false),
                        shutdown_lock: tokio::sync::Mutex::new(None),
                        private_snapshot: private_snapshot
                            .map(|snapshot| Mutex::new(Some(Arc::new(snapshot)))),
                        #[cfg(target_os = "linux")]
                        native_attempt_recovery: Mutex::new(None),
                        #[cfg(target_os = "linux")]
                        isolated_embedding_gate: Arc::default(),
                        #[cfg(target_os = "linux")]
                        direct_teardown_started: AtomicBool::new(false),
                    }));
                }
                Err(error) => {
                    push_diagnostic(&diagnostics, format!("port {port}: {error:#}"));
                    if !isolated {
                        terminate_child(&child).await;
                    } else if let Some(snapshot) = &private_snapshot {
                        #[cfg(target_os = "linux")]
                        retire_unready_isolated(&child).await?;
                        snapshot.confirm_retirement();
                        if let Some(token) = cancellation {
                            token.check_cancelled()?;
                        }
                    }
                }
            }
        }
        if diagnostics.lock().is_empty() {
            Err(EmbeddedRuntimeError::NoPort.into())
        } else {
            Err(EmbeddedRuntimeError::Readiness(
                diagnostics
                    .lock()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .into())
        }
    }

    pub fn connection(&self) -> Arc<LemonadeConnection> {
        self.connection.clone()
    }

    /// Actual spawned router PID for the private Make test runner bridge.
    #[cfg(target_os = "linux")]
    pub fn owned_router_pid(&self) -> Option<u32> {
        self.connection.owned_router_pid()
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn diagnostics(&self) -> Vec<String> {
        self.diagnostics.lock().iter().cloned().collect()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn retain_direct_chat_recovery(
        &self,
        recovery: crate::queue::admission::AttemptRecovery,
    ) {
        self.retain_native_attempt_recovery(recovery);
    }

    #[cfg(target_os = "linux")]
    pub(super) fn retain_native_attempt_recovery(
        &self,
        recovery: crate::queue::admission::AttemptRecovery,
    ) {
        *self.native_attempt_recovery.lock() = Some(recovery);
    }

    /// Hold through the owned embedding sequence, not the result waiter's
    /// lifetime. Never wait for this gate while holding physical admission.
    #[cfg(target_os = "linux")]
    pub(super) fn isolated_embedding_guard(
        &self,
    ) -> crate::queue::InferenceResult<Option<tokio::sync::OwnedRwLockReadGuard<()>>> {
        if !self.is_isolated() {
            return Ok(None);
        }
        let guard = self
            .isolated_embedding_gate
            .clone()
            .try_read_owned()
            .map_err(|_| crate::queue::InferenceError::FabricUncertain)?;
        if self.is_shutting_down() {
            return Err(crate::queue::InferenceError::FabricUncertain);
        }
        Ok(Some(guard))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn is_isolated(&self) -> bool {
        self.private_snapshot.is_some()
    }

    /// Read-only attestation can outlive its async waiter on cancellation.
    /// Pin the files in the blocking closure, not in the waiter or adapter.
    #[cfg(target_os = "linux")]
    pub(super) async fn with_snapshot_in_blocking<T: Send + 'static>(
        &self,
        read: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let snapshot = self
            .private_snapshot
            .as_ref()
            .map(|slot| {
                slot.lock()
                    .clone()
                    .context("private CPU snapshot already retired")
            })
            .transpose()?;
        tokio::task::spawn_blocking(move || {
            let _snapshot = snapshot;
            read()
        })
        .await?
    }

    #[cfg(target_os = "linux")]
    pub(super) fn has_fenced_native_attempt(&self) -> bool {
        self.native_attempt_recovery
            .lock()
            .as_ref()
            .is_some_and(|r| r.is_fenced())
    }

    /// Staged direct chat only. The caller has attested the native child as a
    /// member of this exact launch's private group before giving us a receipt.
    /// Do not use the legacy best-effort shutdown or an HTTP endpoint as proof.
    #[cfg(target_os = "linux")]
    pub(super) async fn teardown_direct_chat(self: &Arc<Self>) -> Result<bool> {
        let launcher = self.clone();
        // Once selected, keep ownership of retirement even if its waiter is
        // dropped. Never fall back to HTTP on a port the router may have freed.
        tokio::spawn(async move { launcher.retire_chat_tree(false).await }).await?
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn retire_isolated(&self) -> Result<()> {
        anyhow::ensure!(self.is_isolated(), "not an isolated launch");
        self.retire_chat_tree(true).await.map(|_| ())
    }

    #[cfg(target_os = "linux")]
    async fn retire_chat_tree(&self, isolated: bool) -> Result<bool> {
        let _shutdown = self.shutdown_lock.lock().await;
        let _embedding = if isolated {
            Some(self.isolated_embedding_gate.write().await)
        } else {
            None
        };
        // The profile guard is held by the owned transport even after logical
        // cancellation. The matching fence must be installed before recovery.
        let gate = self.connection.llm_runtime_gate();
        let _profile = gate.lock().await;
        if self.shutdown_complete.load(Ordering::Acquire) {
            return Ok(false);
        }
        if !isolated
            && (self.is_shutting_down()
                || !self
                    .native_attempt_recovery
                    .lock()
                    .as_ref()
                    .is_some_and(|r| r.is_fenced()))
        {
            return Ok(false);
        }
        self.direct_teardown_started.store(true, Ordering::Release);
        self.shutting_down.store(true, Ordering::Release);
        exact_tree::stop(&self.child, isolated, Duration::from_secs(5)).await?;
        let recovered = self
            .native_attempt_recovery
            .lock()
            .take()
            .is_some_and(|receipt| receipt.confirm_quiescent());
        // Both transport gates are held and only the exact tree and its
        // attempt have been retired. Detached artifact readers, if any,
        // release their own snapshot references when finished.
        if isolated {
            let snapshot = self
                .private_snapshot
                .as_ref()
                .and_then(|slot| slot.lock().take());
            if let Some(snapshot) = snapshot {
                snapshot.confirm_retirement();
            }
        }
        self.shutdown_complete.store(true, Ordering::Release);
        Ok(recovered)
    }

    pub async fn shutdown(&self) {
        #[cfg(target_os = "linux")]
        if self.is_isolated() {
            if let Err(error) = self.retire_isolated().await {
                tracing::error!(%error, "Could not confirm private CPU runtime retirement");
            }
            return;
        }
        let mut shutdown = self.shutdown_lock.lock().await;
        #[cfg(target_os = "linux")]
        if self.direct_teardown_started.load(Ordering::Acquire) {
            return;
        }
        if self.shutdown_complete.load(Ordering::Acquire) {
            return;
        }
        let task = shutdown.get_or_insert_with(|| {
            self.shutting_down.store(true, Ordering::Release);
            tokio::spawn(shutdown_parts(self.connection.clone(), self.child.clone()))
        });
        // Await by reference: a subsequent caller joins this same task even
        // if the first caller stopped waiting during the admin request.
        if let Err(error) = task.await {
            tracing::error!(%error, "Embedded Lemonade shutdown task failed");
        }
        self.shutdown_complete.store(true, Ordering::Release);
    }
}

fn embedded_command(
    binary: &Path,
    data_root: &Path,
    port: u16,
    api_key: &str,
    admin_key: &str,
) -> Command {
    let mut command = Command::new(binary);
    command
        // With one positional directory, lemond uses portable mode: both
        // cache and persistent JSON state stay in our private cache root.
        .arg(data_root)
        .arg("--port")
        .arg(port.to_string())
        .arg("--host")
        .arg("127.0.0.1")
        .env("LEMONADE_API_KEY", api_key)
        .env("LEMONADE_ADMIN_API_KEY", admin_key)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

impl Drop for EmbeddedLemonade {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        if self.private_snapshot.is_some() {
            // The typed owner retires before dropping its launcher. Never
            // fall back to generic shutdown on an abandoned isolated launch.
            return;
        }
        #[cfg(target_os = "linux")]
        if self.direct_teardown_started.load(Ordering::Acquire) {
            // The staged teardown owns any process-group signaling. A failed
            // proof must not fall back to blind port/PGID-based cleanup.
            return;
        }
        if self.shutdown_lock.get_mut().is_some() {
            // Completed, or still running without a waiter. Dropping the
            // JoinHandle detaches that owner rather than sending again.
            return;
        }
        let connection = self.connection.clone();
        let child = self.child.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(shutdown_parts(connection, child));
        } else if let Ok(mut child) = self.child.try_lock()
            && let Some(child) = child.as_mut()
        {
            kill_owned(child);
        }
    }
}

fn monitor_child_exit(
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    diagnostics: Arc<Mutex<VecDeque<String>>>,
    shutting_down: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let status = {
                let mut guard = child.lock().await;
                let Some(process) = guard.as_mut() else {
                    return;
                };
                child_has_exited(process)
            };
            match status {
                Ok(true) => {
                    if !shutting_down.load(Ordering::Acquire) {
                        push_diagnostic(
                            &diagnostics,
                            "embedded Lemonade exited unexpectedly".into(),
                        );
                    }
                    return;
                }
                Ok(false) => {}
                Err(error) => {
                    if !shutting_down.load(Ordering::Acquire) {
                        push_diagnostic(
                            &diagnostics,
                            format!("failed to inspect embedded Lemonade child: {error}"),
                        );
                    }
                    return;
                }
            }
        }
    });
}

async fn wait_until_ready(
    connection: Arc<LemonadeConnection>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    isolated: bool,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + connection.timeouts().readiness_load;
    let liveness = EmbeddedLiveness::new(&connection)?;
    #[cfg(target_os = "linux")]
    let (pid, port) = (
        connection
            .owned_router_pid()
            .context("missing spawned router PID")?,
        reqwest::Url::parse(connection.origin())?
            .port_or_known_default()
            .context("missing router port")?,
    );
    loop {
        {
            let mut guard = child.lock().await;
            if let Some(process) = guard.as_mut() {
                anyhow::ensure!(
                    !child_has_exited(process)?,
                    "lemond exited before readiness"
                );
            } else if isolated {
                anyhow::bail!("missing private CPU router");
            }
        }
        #[cfg(target_os = "linux")]
        let may_probe = !isolated || super::listener::check_loopback_listener(pid, port).is_ok();
        #[cfg(not(target_os = "linux"))]
        let may_probe = {
            let _ = isolated;
            true
        };
        if may_probe && liveness.probe().await.is_ok() {
            // /live is only a hint: a different process can win the bind
            // race. Never return a credentialed Linux connection to it.
            #[cfg(target_os = "linux")]
            if super::listener::check_loopback_listener(pid, port).is_ok() {
                return Ok(());
            }
            #[cfg(not(target_os = "linux"))]
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!("timed out waiting for /live"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// Never let readiness or the monitor reap the Linux group leader. Its wait
// status anchors the PID and PGID even if it exits before its descendants.
fn child_has_exited(child: &mut Child) -> Result<bool> {
    #[cfg(target_os = "linux")]
    return exact_tree::has_exited(child);
    #[cfg(not(target_os = "linux"))]
    Ok(child.try_wait()?.is_some())
}

async fn shutdown_parts(
    connection: Arc<LemonadeConnection>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
) {
    shutdown_parts_with_timeouts(
        connection,
        child,
        Duration::from_secs(5),
        Duration::from_secs(10),
        Duration::from_secs(5),
    )
    .await;
}

async fn shutdown_parts_with_timeouts(
    connection: Arc<LemonadeConnection>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    admin_timeout: Duration,
    graceful_timeout: Duration,
    kill_timeout: Duration,
) {
    if connection.ownership() != LemonadeOwnership::Embedded {
        return;
    }
    let Some(mut process) = child.lock().await.take() else {
        return;
    };
    if process.id().is_none() {
        return; // Already reaped: neither the old port nor its PGID is ours.
    }

    // The pinned route unloads all models before replying. The router exits
    // later. Even a lost reply can mean success, so wait rather than retry.
    match child_has_exited(&mut process) {
        Ok(false) => {
            if let Err(error) =
                tokio::time::timeout(admin_timeout, request_shutdown(connection, &process))
                    .await
                    .context("timed out requesting embedded Lemonade shutdown")
                    .and_then(|result| result)
            {
                tracing::warn!(%error, "Embedded Lemonade shutdown reply unconfirmed");
            }
            #[cfg(target_os = "linux")]
            let wait = exact_tree::wait_for_exit(&process);
            #[cfg(not(target_os = "linux"))]
            let wait = process.wait();
            if !matches!(
                tokio::time::timeout(graceful_timeout, wait).await,
                Ok(Ok(_))
            ) {
                tracing::warn!("Embedded Lemonade did not exit gracefully");
            }
        }
        Ok(true) => {}
        Err(error) => tracing::warn!(%error, "Could not inspect embedded Lemonade child"),
    }

    // Even a clean router exit does not establish that its group is empty.
    if signal_owned_group(&process, TERMINATE_SIGNAL) {
        tokio::time::sleep(kill_timeout.min(Duration::from_millis(250))).await;
    }
    kill_and_reap(process, kill_timeout).await;
}

#[cfg(target_os = "linux")]
async fn request_shutdown(connection: Arc<LemonadeConnection>, child: &Child) -> Result<()> {
    use super::listener::{check_loopback_listener, owns_accepted_socket};
    use http_body_util::Empty;
    use hyper::{Request, body::Bytes, client::conn::http1, header};
    use hyper_util::rt::TokioIo;
    use std::net::{SocketAddr, SocketAddrV4};
    use tokio_util::task::AbortOnDropHandle;

    let pid = child.id().context("missing owned router")?;
    anyhow::ensure!(connection.owned_router_pid() == Some(pid), "router changed");
    let address: SocketAddrV4 = connection
        .origin()
        .strip_prefix("http://")
        .context("missing owned HTTP origin")?
        .parse()?;
    anyhow::ensure!(address.ip().is_loopback());
    check_loopback_listener(pid, address.port())?;
    let stream = tokio::net::TcpStream::connect(address).await?;
    let SocketAddr::V4(local) = stream.local_addr()? else {
        anyhow::bail!("unexpected local endpoint");
    };
    // The router can die between checking the listener and connecting.
    // Bind the admin request to the socket it actually accepted. No pool,
    // proxy, redirects or automatic replay to a replacement on the same port.
    while !owns_accepted_socket(pid, address, local)? {
        anyhow::ensure!(!exact_tree::has_exited(child)?, "owned router exited");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (mut sender, driver) = http1::handshake(TokioIo::new(stream)).await?;
    let _driver = AbortOnDropHandle::new(tokio::spawn(driver));
    let key = connection
        .admin_api_credential()
        .context("missing admin credential")?;
    let mut auth = header::HeaderValue::from_str(&format!("Bearer {key}"))?;
    auth.set_sensitive(true);
    let request = Request::post("/internal/shutdown")
        .header(header::HOST, address.to_string())
        .header(header::AUTHORIZATION, auth)
        .header(header::CONNECTION, "close")
        .body(Empty::<Bytes>::new())?;
    let status = sender.send_request(request).await?.status();
    anyhow::ensure!(status.is_success(), "shutdown returned {status}");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn request_shutdown(connection: Arc<LemonadeConnection>, _child: &Child) -> Result<()> {
    super::LemonadeHttpClient::from_connection(connection)
        .post_admin_empty("/shutdown", &serde_json::json!({}))
        .await
}

async fn terminate_child(child: &tokio::sync::Mutex<Option<Child>>) {
    if let Some(process) = child.lock().await.take() {
        kill_and_reap(process, Duration::from_secs(5)).await;
    }
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    command.as_std_mut().process_group(0);
}

#[cfg(not(unix))]
fn configure_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn signal_owned_group(child: &Child, signal: i32) -> bool {
    let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) else {
        return false;
    };
    // Never signal a saved numeric PGID. Require our unreaped child to
    // still be the leader of the private group created at spawn.
    #[cfg(target_os = "linux")]
    if exact_tree::has_exited(child).is_err() {
        return false;
    }
    unsafe { libc::getpgid(pid) == pid && libc::kill(-pid, signal) == 0 }
}

#[cfg(not(unix))]
fn signal_owned_group(_child: &Child, _signal: i32) -> bool {
    false
}

fn kill_owned(child: &mut Child) {
    if !signal_owned_group(child, KILL_SIGNAL) {
        let _ = child.start_kill();
    }
}

async fn kill_and_reap(mut child: Child, timeout: Duration) {
    kill_owned(&mut child);
    if !matches!(tokio::time::timeout(timeout, child.wait()).await, Ok(Ok(_))) {
        tracing::warn!("Could not confirm embedded Lemonade child exit");
    }
}

async fn port_is_available(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).await.is_ok()
}

fn embedded_binary_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("UFORGE_LEMOND_PATH") {
        return Ok(PathBuf::from(path));
    }
    let executable = std::env::current_exe().context("failed to locate u-forge executable")?;
    embedded_binary_path_for(&executable)
}

fn embedded_binary_path_for(executable: &Path) -> Result<PathBuf> {
    let executable_dir = executable
        .parent()
        .context("u-forge executable has no parent")?;
    let profile_dir = match executable_dir.file_name().and_then(|name| name.to_str()) {
        Some("deps" | "examples") => executable_dir
            .parent()
            .context("Cargo executable directory has no profile parent")?,
        _ => executable_dir,
    };
    let cargo_layout = profile_dir.join("lemonade/lemond");
    if cargo_layout.is_file() {
        return Ok(cargo_layout);
    }
    let appdir_layout = executable_dir.join("../lib/u-forge/lemonade/lemond");
    if appdir_layout.is_file() {
        return Ok(appdir_layout);
    }
    // Preserve the historical path in diagnostics when neither packaged
    // layout is present.
    Ok(cargo_layout)
}

pub(super) fn private_cache_root() -> Result<PathBuf> {
    let base = absolute_env_path("XDG_CACHE_HOME")
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .ok_or_else(|| anyhow!("cannot determine per-user cache directory"))?;
    Ok(base.join("u-forge/lemonade"))
}

fn legacy_data_root() -> Option<PathBuf> {
    absolute_env_path("XDG_DATA_HOME")
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .map(|base| base.join("u-forge/lemonade"))
}

fn absolute_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn migrate_legacy_cache(cache_root: &Path) -> Result<()> {
    let Some(legacy_root) = legacy_data_root().filter(|legacy| legacy != cache_root) else {
        return Ok(());
    };
    if !legacy_root.is_dir() {
        return Ok(());
    }
    if !cache_root.exists() {
        std::fs::create_dir_all(
            cache_root
                .parent()
                .context("embedded cache root has no parent")?,
        )?;
        std::fs::rename(&legacy_root, cache_root).with_context(|| {
            format!(
                "failed to move the legacy embedded cache from {} to XDG path {}",
                legacy_root.display(),
                cache_root.display()
            )
        })?;
        return Ok(());
    }
    move_missing_entries(&legacy_root, cache_root)?;
    Ok(())
}

fn migrate_packaged_models(package_root: &Path, cache_root: &Path) -> Result<()> {
    let legacy_models = package_root.join("models");
    if !legacy_models.is_dir() {
        return Ok(());
    }
    let models = cache_root.join("models");
    std::fs::create_dir_all(&models)?;
    move_missing_entries(&legacy_models, &models).with_context(|| {
        format!(
            "failed to move models from {} to XDG cache {}",
            legacy_models.display(),
            models.display()
        )
    })
}

fn move_missing_entries(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if target.exists() {
            continue;
        }
        std::fs::rename(entry.path(), &target).with_context(|| {
            format!(
                "failed to move cache entry {} to {}",
                entry.path().display(),
                target.display()
            )
        })?;
    }
    if std::fs::read_dir(source)?.next().is_none() {
        std::fs::remove_dir(source)?;
    }
    Ok(())
}

/// The local usage log operates independently of trace export.
pub(super) fn private_telemetry() -> serde_json::Value {
    serde_json::json!({
        "enabled": false,
        "usage_log": { "enabled": false, "content": "none" },
    })
}

fn prepare_private_root(package_root: &Path, data_root: &Path) -> Result<()> {
    std::fs::create_dir_all(data_root.join("resources"))?;
    std::fs::create_dir_all(data_root.join("models"))?;
    for name in [
        "server_models.json",
        "backend_versions.json",
        "defaults.json",
    ] {
        let source = package_root.join("resources").join(name);
        if source.is_file() {
            atomic_copy(&source, &data_root.join("resources").join(name))?;
        }
    }
    let config = data_root.join("config.json");
    if !config.exists() {
        // Lemonade deep-merges sparse overrides with the packaged defaults.
        // Persist only u-forge's overrides so later releases can update theirs.
        let overrides = serde_json::json!({
            "host": "127.0.0.1",
            "broadcast": false,
            "models_dir": data_root.join("models"),
            "telemetry": private_telemetry(),
        });
        atomic_write(&config, &serde_json::to_vec_pretty(&overrides)?)?;
    } else {
        migrate_owned_config(&config, data_root)?;
    }
    Ok(())
}

fn migrate_owned_config(config: &Path, cache_root: &Path) -> Result<()> {
    let bytes = std::fs::read(config)?;
    let mut settings: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&bytes).context("Lemonade config.json must contain an object")?;
    // A loopback bind doesn't disable discovery. 11.5.2 could save both
    // keys, and the new server can retain broadcast:true after migration.
    let legacy = settings.remove("no_broadcast").is_some();
    let relative = settings
        .get("models_dir")
        .and_then(serde_json::Value::as_str)
        == Some("./models");
    let disabled = settings.get("broadcast") == Some(&serde_json::Value::Bool(false));
    if !legacy && !relative && disabled {
        return Ok(());
    }
    settings.insert("broadcast".into(), false.into());
    if relative {
        settings.insert(
            "models_dir".into(),
            serde_json::json!(cache_root.join("models")),
        );
    }
    // Replacing a private config must not widen its permissions via umask.
    let mut temp = tempfile::NamedTempFile::new_in(cache_root)?;
    serde_json::to_writer_pretty(&mut temp, &settings)?;
    std::io::Write::write_all(&mut temp, b"\n")?;
    temp.as_file()
        .set_permissions(std::fs::metadata(config)?.permissions())?;
    temp.persist(config)?;
    Ok(())
}

fn atomic_copy(source: &Path, destination: &Path) -> Result<()> {
    let bytes = std::fs::read(source)?;
    if std::fs::read(destination).ok().as_deref() == Some(bytes.as_slice()) {
        return Ok(());
    }
    atomic_write(destination, &bytes)
}

fn atomic_write(destination: &Path, bytes: &[u8]) -> Result<()> {
    let temp = destination.with_extension(format!("tmp-{}", Uuid::new_v4()));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, destination)?;
    Ok(())
}

fn random_secret() -> String {
    Uuid::new_v4().simple().to_string()
}

fn capture_output<R>(
    reader: R,
    diagnostics: Arc<Mutex<VecDeque<String>>>,
    stream: &'static str,
    api: String,
    admin: String,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = line
                .replace(&api, "<redacted>")
                .replace(&admin, "<redacted>");
            tracing::debug!(
                target: "u_forge_core::lemonade::embedded::lemond",
                stream,
                message = %line,
                "embedded Lemonade output"
            );
            push_diagnostic(&diagnostics, line);
        }
    });
}

fn push_diagnostic(diagnostics: &Mutex<VecDeque<String>>, line: String) {
    let mut diagnostics = diagnostics.lock();
    if diagnostics.len() == MAX_DIAGNOSTIC_LINES {
        diagnostics.pop_front();
    }
    diagnostics.push_back(line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lemonade::LemonadeHttpClient;
    use std::io::{Read, Write};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(target_os = "linux")]
    use tokio::io::AsyncWriteExt;

    #[test]
    fn fake_lemond_process() {
        let Some(port) = std::env::var("UFORGE_FAKE_LEMOND_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
        else {
            return;
        };
        let ignore_shutdown = std::env::var_os("UFORGE_FAKE_IGNORE_SHUTDOWN").is_some();
        let exit_after_health = std::env::var_os("UFORGE_FAKE_EXIT_AFTER_HEALTH").is_some();
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut bytes = [0_u8; 4096];
            let read = socket.read(&mut bytes).unwrap();
            let request = String::from_utf8_lossy(&bytes[..read]);
            if request.starts_with("GET /live ") && Path::new("stall-live").is_file() {
                std::fs::write("live-in-flight", std::process::id().to_string()).unwrap();
                loop {
                    std::thread::park();
                }
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
            if request.contains("/internal/shutdown") && !ignore_shutdown {
                break;
            }
            if request.contains("/v1/health") && exit_after_health {
                break;
            }
        }
    }

    #[cfg(unix)]
    fn fake_binary(
        package: &Path,
        ignore_shutdown: bool,
        exit_after_health: bool,
        descendant_pid_file: Option<&Path>,
    ) -> PathBuf {
        std::fs::create_dir_all(package).unwrap();
        let binary = package.join("lemond");
        let test_binary = std::env::current_exe().unwrap();
        let quoted = test_binary.display().to_string().replace('\'', "'\"'\"'");
        let ignore = if ignore_shutdown {
            "export UFORGE_FAKE_IGNORE_SHUTDOWN=1\n"
        } else {
            ""
        };
        let exit = if exit_after_health {
            "export UFORGE_FAKE_EXIT_AFTER_HEALTH=1\n"
        } else {
            ""
        };
        let descendant = descendant_pid_file
            .map(|path| {
                let quoted = path.display().to_string().replace('\'', "'\"'\"'");
                format!("sleep 300 &\nprintf '%s' \"$!\" > '{quoted}'\n")
            })
            .unwrap_or_default();
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\nport=\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--port\" ]; then port=\"$2\"; shift 2; else shift; fi\ndone\nexport UFORGE_FAKE_LEMOND_PORT=\"$port\"\n[ ! -f survive-orphan ] || trap '' HUP\n{ignore}{exit}{descendant}exec '{quoted}' --exact lemonade::embedded::tests::fake_lemond_process --nocapture\n"
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&binary, permissions).unwrap();
        binary
    }

    #[cfg(unix)]
    fn two_available_ports() -> Option<(u16, u16)> {
        let mut ports = Vec::new();
        for port in PORT_START..=PORT_END {
            if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
                drop(listener);
                ports.push(port);
                if ports.len() == 2 {
                    return Some((ports[0], ports[1]));
                }
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    mod isolated {
        use super::*;
        use crate::{
            lemonade::owned_native::test_fixture::Paused,
            queue::{CancellationToken, InferenceError},
        };
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        // The fixture never signals by a recycled PID, even during failure cleanup.
        struct FixtureProcess(OwnedFd);

        impl FixtureProcess {
            fn open(pid: u32) -> Self {
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
                assert!(fd >= 0);
                Self(unsafe { OwnedFd::from_raw_fd(fd as i32) })
            }

            fn kill(&self) {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        self.0.as_raw_fd(),
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0_u32,
                    );
                }
            }

            fn exited(&self) -> bool {
                let mut fd = libc::pollfd {
                    fd: self.0.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert!(unsafe { libc::poll(&mut fd, 1, 0) } >= 0);
                fd.revents & libc::POLLIN != 0
            }

            async fn wait_for_exit(&self) {
                tokio::time::timeout(Duration::from_secs(3), async {
                    while !self.exited() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("fixture process did not exit");
            }
        }

        impl Drop for FixtureProcess {
            fn drop(&mut self) {
                self.kill();
            }
        }

        async fn free_port() -> u16 {
            TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        }

        async fn launch_with_dead_router(
            parent: &Path,
        ) -> (Arc<EmbeddedLemonade>, FixtureProcess, Paused) {
            let root = tempfile::tempdir_in(parent).unwrap();
            let data = root.path().to_path_buf();
            let pid_file = data.join("descendant.pid");
            std::fs::write(data.join("survive-orphan"), "").unwrap();
            let router = fake_binary(&data, false, false, Some(&pid_file));
            let launch = EmbeddedLemonade::launch_isolated(
                router,
                data,
                free_port().await,
                root,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let router = launch.owned_router_pid().unwrap();
            let pid = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
            let backend = FixtureProcess::open(pid);
            let pause = Paused::new(pid, router);
            pause.wait_stopped(pid).await;
            let leader = FixtureProcess::open(router);
            leader.kill();
            leader.wait_for_exit().await;
            assert!(!backend.exited(), "descendant must outlive router");
            // Refresh the stop after the group loses its leader; without a
            // private session orphaning can generate a SIGCONT.
            drop(pause);
            let pause = Paused::new(pid, router);
            pause.wait_stopped(pid).await;
            (launch, backend, pause)
        }

        #[tokio::test]
        async fn shutdown_retires_paused_backend_after_router_exit() {
            let parent = tempfile::tempdir().unwrap();
            let (launch, backend, _pause) = launch_with_dead_router(parent.path()).await;
            let router = launch.owned_router_pid().unwrap();
            let snapshot = launch.data_root();
            assert!(snapshot.join("lemond").is_file());
            launch.retire_isolated().await.unwrap();
            assert!(backend.exited(), "retirement returned before backend exit");
            assert!(!Path::new(&format!("/proc/{router}")).exists());
            assert!(
                !snapshot.exists(),
                "a retained launcher is not a snapshot reader"
            );
            launch.retire_isolated().await.unwrap();
        }

        #[tokio::test]
        async fn shutdown_refuses_to_signal_or_confirm_a_reaped_group() {
            let parent = tempfile::tempdir().unwrap();
            let (launch, backend, _pause) = launch_with_dead_router(parent.path()).await;
            let snapshot = launch.data_root().to_owned();
            // Model a possibly-sent attempt on a fixture-local fabric, so
            // intentionally leaving its fence cannot poison the process owner.
            let fabric = crate::lemonade::serving_admission::ServingAdmission::fixture(
                &launch.connection(),
                crate::queue::admission::FabricAdmission::default(),
            );
            let token = CancellationToken::new();
            let mut attempt = fabric
                .owner()
                .admit_exclusive(fabric.claim(), &token)
                .await
                .unwrap();
            let (execution, receipt) = attempt.begin_dispatch().unwrap();
            launch.retain_native_attempt_recovery(receipt);
            drop(execution);
            drop(attempt);
            assert!(launch.has_fenced_native_attempt());
            launch
                .child
                .lock()
                .await
                .as_mut()
                .unwrap()
                .wait()
                .await
                .unwrap();
            let startup = retire_unready_isolated(&launch.child).await.unwrap_err();
            assert!(matches!(
                startup.downcast::<crate::lemonade::cpu_chat::CpuChatLaunchError>(),
                Ok(crate::lemonade::cpu_chat::CpuChatLaunchError::RetirementUnconfirmed(_))
            ));
            assert!(launch.retire_isolated().await.is_err());
            assert!(
                !backend.exited(),
                "must not signal after losing the leader anchor"
            );
            assert!(!launch.shutdown_complete.load(Ordering::Acquire));
            assert!(launch.has_fenced_native_attempt());
            drop(launch);
            assert!(matches!(
                fabric.owner().admit_exclusive(fabric.claim(), &token).await,
                Err(InferenceError::FabricUncertain)
            ));
            assert!(
                snapshot.join("lemond").is_file(),
                "unconfirmed retirement lost its evidence"
            );
            // The fixture owns a pidfd, not authority over the unanchored group.
            backend.kill();
            backend.wait_for_exit().await;
        }

        #[tokio::test]
        async fn retired_snapshot_outlives_cancelled_reader_waiter_only_until_last_use() {
            let parent = tempfile::tempdir().unwrap();
            let (launch, backend, _pause) = launch_with_dead_router(parent.path()).await;
            let snapshot = launch.data_root().to_owned();
            let artifacts = snapshot.join("lemond");

            // The sibling uses a different snapshot under the same cache.
            let (other, other_backend, _other_pause) = launch_with_dead_router(parent.path()).await;
            let other_artifacts = other.data_root().join("lemond");

            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let (read, read_done) = tokio::sync::oneshot::channel();
            let waiter = tokio::spawn({
                let launch = launch.clone();
                let artifacts = artifacts.clone();
                async move {
                    launch
                        .with_snapshot_in_blocking(move || {
                            started.send(()).unwrap();
                            wait.recv_timeout(Duration::from_secs(10))?;
                            read.send(std::fs::read(artifacts)).unwrap();
                            Ok(())
                        })
                        .await
                }
            });
            tokio::time::timeout(Duration::from_secs(3), ready)
                .await
                .unwrap()
                .unwrap();
            waiter.abort();
            assert!(waiter.await.unwrap_err().is_cancelled());

            launch.retire_isolated().await.unwrap();
            assert!(backend.exited());
            assert!(
                artifacts.is_file(),
                "the detached reader still needs its snapshot"
            );
            assert!(
                launch.with_snapshot_in_blocking(|| Ok(())).await.is_err(),
                "retired snapshot admitted a new reader"
            );
            assert!(other_artifacts.is_file());
            assert!(!other_backend.exited());

            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(3), read_done)
                .await
                .unwrap()
                .unwrap()
                .expect("detached reader could not read its retained evidence");
            tokio::time::timeout(Duration::from_secs(3), async {
                while snapshot.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the snapshot survived its final reader");
            assert!(other_artifacts.is_file());
            assert!(!other_backend.exited());
            other.retire_isolated().await.unwrap();
            assert!(other_backend.exited());
        }

        #[tokio::test]
        async fn shutdown_cancels_spawned_router_during_readiness_probe() {
            let root = tempfile::tempdir().unwrap();
            let data = root.path().to_path_buf();
            let in_flight = data.join("live-in-flight");
            let snapshot = data.clone();
            std::fs::write(data.join("stall-live"), "").unwrap();
            let binary = fake_binary(&data, false, false, None);
            let port = free_port().await;
            let cancellation = CancellationToken::new();
            let token = cancellation.clone();
            let task = tokio::spawn(async move {
                EmbeddedLemonade::launch_isolated(binary, data, port, root, &token).await
            });
            let router = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(pid) = std::fs::read_to_string(&in_flight)
                        .ok()
                        .and_then(|text| text.parse::<u32>().ok())
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("router never accepted the readiness probe");
            let process = FixtureProcess::open(router);
            assert!(!process.exited());
            cancellation.cancel();
            let result = tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .expect("shutdown waited for the readiness timeout")
                .unwrap();
            assert!(matches!(
                result
                    .err()
                    .and_then(|e| e.downcast::<InferenceError>().ok()),
                Some(InferenceError::Cancelled)
            ));
            assert!(process.exited());
            assert!(!Path::new(&format!("/proc/{router}")).exists());
            assert!(!snapshot.exists());
        }
    }

    #[test]
    fn private_root_seeds_owned_defaults_without_overwriting_config() {
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir(package.path().join("resources")).unwrap();
        let upstream_defaults =
            br#"{"global_timeout":600,"telemetry":{"enabled":true,"hide_inputs":false}}"#;
        std::fs::write(
            package.path().join("resources/defaults.json"),
            upstream_defaults,
        )
        .unwrap();
        prepare_private_root(package.path(), data.path()).unwrap();
        assert_eq!(
            std::fs::read(data.path().join("resources/defaults.json")).unwrap(),
            upstream_defaults
        );
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(data.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(config["host"], "127.0.0.1");
        assert_eq!(config["broadcast"], false);
        assert!(config.get("no_broadcast").is_none());
        assert_eq!(
            config["models_dir"],
            data.path().join("models").to_string_lossy().as_ref()
        );
        assert_eq!(config["telemetry"]["enabled"], false);
        assert_eq!(config["telemetry"]["usage_log"]["enabled"], false);
        assert_eq!(config["telemetry"]["usage_log"]["content"], "none");
        assert!(config.get("global_timeout").is_none());
        let existing =
            br#"{"broadcast":false,"telemetry":{"enabled":true,"usage_log":{"enabled":true,"content":"full"}}}"#;
        std::fs::write(data.path().join("config.json"), existing).unwrap();
        std::fs::write(
            data.path().join("recipe_options.json"),
            b"{\"recipe\":true}",
        )
        .unwrap();
        std::fs::write(data.path().join("user_models.json"), b"{\"user\":true}").unwrap();
        prepare_private_root(package.path(), data.path()).unwrap();
        assert_eq!(
            std::fs::read(data.path().join("config.json")).unwrap(),
            existing
        );
        assert_eq!(
            std::fs::read(data.path().join("recipe_options.json")).unwrap(),
            b"{\"recipe\":true}"
        );
        assert_eq!(
            std::fs::read(data.path().join("user_models.json")).unwrap(),
            b"{\"user\":true}"
        );
    }

    #[test]
    fn owned_restart_disables_discovery_before_or_after_server_migration() {
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = data.path().join("config.json");
        for saved in [
            r#"{"no_broadcast":true}"#,
            r#"{"broadcast":true}"#,
            r#"{"no_broadcast":false,"broadcast":false}"#,
            r#"{}"#,
        ] {
            std::fs::write(&config, saved).unwrap();
            prepare_private_root(package.path(), data.path()).unwrap();
            let actual: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            assert_eq!(actual, serde_json::json!({"broadcast":false}));
        }
    }

    #[test]
    fn legacy_relative_model_path_migrates_without_rewriting_other_settings() {
        let cache = tempfile::tempdir().unwrap();
        let config = cache.path().join("config.json");
        std::fs::write(&config, br#"{"models_dir":"./models","preserve":true}"#).unwrap();

        migrate_owned_config(&config, cache.path()).unwrap();

        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
        assert_eq!(
            value["models_dir"],
            cache.path().join("models").to_string_lossy().as_ref()
        );
        assert_eq!(value["preserve"], true);
    }

    #[test]
    fn cache_migration_moves_only_entries_missing_at_destination() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("legacy");
        let destination = temp.path().join("xdg-cache");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(source.join("move-me"), b"legacy").unwrap();
        std::fs::write(source.join("preserve-me"), b"legacy").unwrap();
        std::fs::write(destination.join("preserve-me"), b"current").unwrap();

        move_missing_entries(&source, &destination).unwrap();

        assert_eq!(
            std::fs::read(destination.join("move-me")).unwrap(),
            b"legacy"
        );
        assert_eq!(
            std::fs::read(destination.join("preserve-me")).unwrap(),
            b"current"
        );
        assert_eq!(
            std::fs::read(source.join("preserve-me")).unwrap(),
            b"legacy"
        );
    }

    #[test]
    fn embedded_artifact_is_resolved_from_application_and_cargo_subdirectories() {
        assert_eq!(
            embedded_binary_path_for(Path::new("/workspace/target/debug/u-forge")).unwrap(),
            PathBuf::from("/workspace/target/debug/lemonade/lemond")
        );
        for cargo_subdirectory in ["examples", "deps"] {
            assert_eq!(
                embedded_binary_path_for(
                    Path::new("/workspace/target/debug")
                        .join(cargo_subdirectory)
                        .join("runner")
                        .as_path(),
                )
                .unwrap(),
                PathBuf::from("/workspace/target/debug/lemonade/lemond")
            );
        }
    }

    #[test]
    fn embedded_artifact_is_resolved_from_appdir_library() {
        let temp = tempfile::tempdir().unwrap();
        let appdir = temp.path().join("u-forge.AppDir/usr");
        let lemond = appdir.join("lib/u-forge/lemonade/lemond");
        std::fs::create_dir_all(lemond.parent().unwrap()).unwrap();
        std::fs::create_dir_all(appdir.join("bin")).unwrap();
        std::fs::write(&lemond, "").unwrap();

        assert_eq!(
            embedded_binary_path_for(&appdir.join("bin/u-forge")).unwrap(),
            appdir.join("bin/../lib/u-forge/lemonade/lemond")
        );
    }

    #[test]
    fn owned_command_uses_only_supported_lemond_arguments() {
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let binary = package.path().join("lemond");
        let command = embedded_command(&binary, data.path(), 13306, "api", "admin");
        let arguments = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            arguments,
            [
                data.path().to_string_lossy().into_owned(),
                "--port".to_owned(),
                "13306".to_owned(),
                "--host".to_owned(),
                "127.0.0.1".to_owned(),
            ]
        );
        assert!(
            !arguments
                .iter()
                .any(|argument| argument == "--no-broadcast")
        );
    }

    #[tokio::test]
    async fn captured_diagnostics_are_redacted_and_bounded() {
        let diagnostics = Arc::new(Mutex::new(VecDeque::new()));
        let (reader, mut writer) = tokio::io::duplex(4096);
        capture_output(
            reader,
            diagnostics.clone(),
            "stdout",
            "api-secret".to_string(),
            "admin-secret".to_string(),
        );
        writer
            .write_all(b"keys api-secret and admin-secret\n")
            .await
            .unwrap();
        drop(writer);
        tokio::time::timeout(Duration::from_secs(1), async {
            while diagnostics.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let line = diagnostics.lock().front().cloned().unwrap();
        assert_eq!(line, "keys <redacted> and <redacted>");

        for index in 0..MAX_DIAGNOSTIC_LINES + 5 {
            push_diagnostic(&diagnostics, format!("line-{index}"));
        }
        let diagnostics = diagnostics.lock();
        assert_eq!(diagnostics.len(), MAX_DIAGNOSTIC_LINES);
        assert_eq!(diagnostics.back().unwrap(), "line-204");
    }

    #[cfg(unix)]
    async fn launch_fixture(
        binary: PathBuf,
        data: &tempfile::TempDir,
        ports: impl IntoIterator<Item = u16>,
    ) -> Arc<EmbeddedLemonade> {
        let timeouts = LemonadeTimeouts {
            readiness_load: Duration::from_secs(3),
            ..Default::default()
        };
        EmbeddedLemonade::launch_from(binary, data.path().to_path_buf(), ports, timeouts)
            .await
            .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owned_restart_refreshes_packaged_resources_but_keeps_portable_cache() {
        use std::fs;

        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let binary = fake_binary(package.path(), false, false, None);
        let cache = data.path();
        let resources = package.path().join("resources");
        fs::create_dir(&resources).unwrap();
        fs::create_dir(cache.join("resources")).unwrap();
        fs::create_dir(cache.join("models")).unwrap();
        fs::create_dir(cache.join("backends")).unwrap();
        // v0.1.1 wrote a populated config, not today's sparse overrides.
        let expected = serde_json::json!({
            "models_dir": cache.join("models"), "host":"127.0.0.1", "broadcast":false,
            "max_loaded_models":3, "telemetry":{"enabled":false}
        });
        // 11.5.2 could persist both keys when system resources were visible.
        let mut legacy = expected.clone();
        legacy["no_broadcast"] = true.into();
        legacy["broadcast"] = true.into();
        let config = cache.join("config.json");
        fs::write(&config, legacy.to_string()).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        let files = [
            (
                "user_models.json",
                r#"{"Saved-GGUF":{"recipe":"llamacpp"}}"#,
            ),
            ("models/Saved.gguf", "cached weights"),
            ("backends/installed", "cached backend"),
        ];
        for (path, contents) in files {
            fs::write(cache.join(path), contents).unwrap();
        }
        let catalog = "resources/server_models.json";
        fs::write(cache.join(catalog), r#"{"old":{}}"#).unwrap();
        let updated = r#"{"Picked-GGUF":{"recipe":"llamacpp"}}"#;
        fs::write(package.path().join(catalog), updated).unwrap();

        for _ in 0..2 {
            let embedded = launch_fixture(binary.clone(), &data, PORT_START..=PORT_END).await;
            embedded.shutdown().await;
            let actual: serde_json::Value =
                serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(
                fs::metadata(&config).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(fs::read_to_string(cache.join(catalog)).unwrap(), updated);
            for (path, contents) in files {
                assert_eq!(fs::read_to_string(cache.join(path)).unwrap(), contents);
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owned_process_retries_ports_becomes_ready_and_shuts_down() {
        let Some((occupied_port, launch_port)) = two_available_ports() else {
            eprintln!("SKIP: two embedded test ports are not available");
            return;
        };
        let occupied = std::net::TcpListener::bind(("127.0.0.1", occupied_port)).unwrap();
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let binary = fake_binary(package.path(), false, false, None);
        let embedded = launch_fixture(binary, &data, [occupied_port, launch_port]).await;
        assert_eq!(
            embedded.connection.origin(),
            format!("http://127.0.0.1:{launch_port}")
        );
        assert_eq!(embedded.connection.ownership(), LemonadeOwnership::Embedded);
        drop(occupied);
        embedded.shutdown().await;
        assert!(embedded.child.lock().await.is_none());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn readiness_keepalive_cannot_follow_same_address_listener_handoff() {
        async fn request(socket: &mut BufReader<tokio::net::TcpStream>) -> String {
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(socket.read_line(&mut headers).await.unwrap(), 0);
            }
            headers.to_ascii_lowercase()
        }

        let counterfeit = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = counterfeit.local_addr().unwrap();
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{address}/v1"),
                LemonadeOwnership::Embedded,
                Some("test-api-key".into()),
                Some("test-admin-key".into()),
                LemonadeTimeouts::default(),
            )
            .unwrap()
            .with_owned_router_pid(Some(std::process::id())),
        );
        let child = Arc::new(tokio::sync::Mutex::new(None));
        tokio::time::timeout(Duration::from_secs(5), async {
            let client = async {
                wait_until_ready(connection.clone(), child, false).await.unwrap();
                // The ordinary pool must also be clean, even before staged
                // callers choose the fresh-hop policy.
                for client in [
                    LemonadeHttpClient::from_connection(connection.clone()),
                    LemonadeHttpClient::fresh_direct_hop(connection.clone()).unwrap(),
                ] {
                    let health: serde_json::Value = client.get_json("/health").await.unwrap();
                    assert_eq!(health, "owned");
                }
            };
            let server = async {
                let (socket, _) = counterfeit.accept().await.unwrap();
                let mut accepted = BufReader::new(socket);
                let live = request(&mut accepted).await;
                assert!(live.starts_with("get /live http/1.1\r\n"));
                // Relinquish the address, but retain the already accepted
                // keep-alive socket as the new listener comes up.
                drop(counterfeit);
                let owned = TcpListener::bind(address).await.unwrap();
                accepted.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n{}").await.unwrap();
                tokio::join!(
                    async {
                        for _ in 0..2 {
                            let (socket, _) = owned.accept().await.unwrap();
                            let mut socket = BufReader::new(socket);
                            let health = request(&mut socket).await;
                            assert!(health.starts_with("get /v1/health http/1.1\r\n"));
                            assert!(health.contains("authorization: bearer test-api-key\r\n"));
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n\"owned\"").await.unwrap();
                        }
                    },
                    async {
                        let mut unexpected = String::new();
                        assert_eq!(
                            accepted.read_line(&mut unexpected).await.unwrap(),
                            0,
                            "the accepted readiness socket received a second request"
                        );
                        assert!(!live.contains("authorization:"));
                    }
                );
            };
            tokio::join!(client, server);
        })
        .await
        .expect("metadata did not use the new listener and close the readiness socket");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_escalates_only_the_owned_child() {
        let Some((port, _)) = two_available_ports() else {
            eprintln!("SKIP: embedded test port is not available");
            return;
        };
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let binary = fake_binary(package.path(), true, false, None);
        let embedded = launch_fixture(binary, &data, [port]).await;
        shutdown_parts_with_timeouts(
            embedded.connection.clone(),
            embedded.child.clone(),
            Duration::from_millis(100),
            Duration::from_millis(100),
            Duration::from_secs(1),
        )
        .await;
        assert!(embedded.child.lock().await.is_none());

        let external = LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap();
        assert_eq!(external.ownership(), LemonadeOwnership::External);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn shutdown_terminates_backend_descendants() {
        let Some((port, _)) = two_available_ports() else {
            eprintln!("SKIP: embedded test port is not available");
            return;
        };
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let descendant_pid_file = data.path().join("descendant.pid");
        let binary = fake_binary(package.path(), false, false, Some(&descendant_pid_file));
        let embedded = launch_fixture(binary, &data, [port]).await;

        let descendant_pid = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&descendant_pid_file)
                    && let Ok(pid) = pid.parse::<u32>()
                {
                    break pid;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(linux_process_is_running(descendant_pid));

        embedded.shutdown().await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while linux_process_is_running(descendant_pid) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("backend descendant survived embedded shutdown");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unexpected_post_readiness_exit_is_detected() {
        let Some((port, _)) = two_available_ports() else {
            eprintln!("SKIP: embedded test port is not available");
            return;
        };
        let package = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let binary = fake_binary(package.path(), false, true, None);
        let embedded = launch_fixture(binary, &data, [port]).await;
        LemonadeHttpClient::from_connection(embedded.connection())
            .get_json::<serde_json::Value>("/health")
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if embedded
                    .diagnostics()
                    .iter()
                    .any(|line| line.contains("exited unexpectedly"))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        #[cfg(target_os = "linux")]
        assert!(exact_tree::has_exited(embedded.child.lock().await.as_ref().unwrap()).unwrap());
        embedded.shutdown().await;
        assert!(embedded.child.lock().await.is_none());
    }

    #[tokio::test]
    async fn missing_owned_artifact_is_a_structured_error() {
        let data = tempfile::tempdir().unwrap();
        let error = EmbeddedLemonade::launch_from(
            data.path().join("missing-lemond"),
            data.path().join("data"),
            [PORT_START],
            LemonadeTimeouts::default(),
        )
        .await
        .err()
        .expect("missing artifact must fail");
        assert!(error.to_string().contains("artifact is unavailable"));
    }

    #[cfg(target_os = "linux")]
    fn linux_process_is_running(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        stat.rsplit_once(") ")
            .and_then(|(_, fields)| fields.chars().next())
            .is_some_and(|state| state != 'Z')
    }
}
