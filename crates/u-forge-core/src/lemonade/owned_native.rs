//! Launcher lifetime and selected CPU chat checkpoint.
use super::{
    EmbeddedLemonade,
    listener::{loopback_listener, owns_accepted_socket},
};
use anyhow::{Context, Result, ensure};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(test)]
pub(super) mod test_fixture;
const CPU_MEMBERS: &str = include_str!("owned_native/cpu-b12973.sha256");

pub(super) struct OwnedNative {
    pub(super) launcher: Arc<EmbeddedLemonade>,
    pub(super) witness: Arc<RouterWitness>,
    cache_root: PathBuf,
}
pub(super) struct RouterWitness {
    pid: u32,
    port: u16,
    listener: u64,
}
impl OwnedNative {
    pub(super) fn new(launcher: Arc<EmbeddedLemonade>) -> Result<Self> {
        let pid = launcher.owned_router_pid().context("no spawned router")?;
        let origin = reqwest::Url::parse(launcher.connection().origin())?;
        let port = origin.port().context("no owned router port")?;
        let cache_root = launcher.data_root().canonicalize()?;
        Ok(Self {
            launcher,
            witness: Arc::new(RouterWitness {
                pid,
                port,
                listener: loopback_listener(pid, port)?,
            }),
            cache_root,
        })
    }
    pub(super) fn check_router(&self) -> Result<()> {
        ensure!(
            !self.launcher.is_shutting_down(),
            "owned runtime is shutting down"
        );
        ensure!(
            loopback_listener(self.pid(), self.witness.port)? == self.witness.listener,
            "owned router listener changed"
        );
        Ok(())
    }
    pub(super) fn address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.witness.port)
    }

    pub(super) fn check_peer(&self, client: SocketAddrV4) -> Result<bool> {
        self.check_router()?;
        owns_accepted_socket(self.pid(), self.address(), client)
    }

    pub(super) fn pid(&self) -> u32 {
        self.witness.pid
    }
    /// Resolve the actual single-file GGUF already installed in this owned
    /// cache. An alias or catalog checkpoint identifier is not a file proof.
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
}
pub(super) fn cpu_members() -> impl Iterator<Item = (&'static str, &'static str)> {
    CPU_MEMBERS
        .lines()
        .map(|line| line.split_once("  ").expect("built-in CPU hash manifest"))
}
