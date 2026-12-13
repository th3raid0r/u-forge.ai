//! Evidence for the exact single-file CPU llama.cpp profile of an owned Linux
//! Lemonade runtime. This describes a vector function, not device placement.
//! Catalog aliases and requested backend options alone are not evidence.

use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io,
    os::linux::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{
    ModelLoadOptions,
    client::{LemonadeConnection, LemonadeHttpClient, LemonadeOwnership},
    load_model_for_recipe_with_connection,
};
use crate::EmbeddingSpace;

// Exact lemond members of the checksum-pinned upstream Ubuntu x64 archives.
// Both implement the same embedding forwarding contract (see docs/embedding-attestation.md).
// Health versions are cross-checked, never used as proof of executable bytes.
const VERIFIED_ROUTERS: [(&str, &str); 2] = [
    (
        "2026.50.5",
        "f54905410ea09ecb778fe4e10ddfd390a2cedc225fd53e771966722b9950dada",
    ),
    (
        "2026.50.10",
        "beffef2e73acffdf08afc3cf502da0fa07bb4e2890e6953260226954af28c03e",
    ),
];
const ROUTER_CONTRACT: &str = "lemond:openai-embedding-forward:v1";

pub(super) struct RouterProof {
    pid: u32,
    version: &'static str,
    snapshot: ProcessSnapshot,
}

impl RouterProof {
    pub(super) async fn for_owned(connection: &LemonadeConnection) -> Result<Self> {
        ensure!(
            connection.ownership() == LemonadeOwnership::Embedded,
            "embedding provenance requires the owned Lemonade runtime"
        );
        let pid = connection
            .owned_router_pid()
            .context("no owned Lemonade router process to attest")?;
        tokio::task::spawn_blocking(move || Self::attest(pid)).await?
    }

    pub(super) fn supports_staged_transport(&self) -> bool {
        self.version == "2026.50.10"
    }

    fn attest(pid: u32) -> Result<Self> {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let environment = fs::read(proc.join("environ"))?;
        ensure!(
            !environment.split(|byte| *byte == 0).any(|var| {
                [b"LD_PRELOAD=".as_slice(), b"LD_AUDIT="]
                    .iter()
                    .any(|prefix| {
                        var.strip_prefix(*prefix)
                            .is_some_and(|value| !value.is_empty())
                    })
            }),
            "unverified router linker overrides"
        );
        // Hash the kernel's handle to the executing binary, not a configured
        // path or a binary supplied by the server's health response.
        let snapshot = process_snapshot(pid)?;
        let exe_path = proc.join("exe");
        let mut exe = File::open(&exe_path)?;
        let stamp = FileStamp::from(exe.metadata()?);
        ensure!(
            snapshot
                .files
                .get(&fs::read_link(&exe_path)?)
                .is_some_and(|(_, mapped)| *mapped == stamp),
            "the active Lemonade router executable is not mapped"
        );
        let digest = digest_reader(&mut exe)?;
        let version = VERIFIED_ROUTERS
            .iter()
            .find_map(|&(version, expected)| (digest == expected).then_some(version))
            .context(
                "owned Lemonade router artifact has no verified embedding forwarding contract",
            )?;
        let proof = Self {
            pid,
            version,
            snapshot,
        };
        proof.check_snapshot()?;
        Ok(proof)
    }

    pub(super) fn check_snapshot(&self) -> Result<()> {
        ensure!(
            process_snapshot(self.pid)? == self.snapshot,
            "Lemonade router process or its artifacts changed"
        );
        Ok(())
    }

    fn check_version(&self, version: &str) -> Result<()> {
        ensure!(
            self.version == version,
            "Lemonade router version does not match the verified artifact"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct Health {
    version: String,
    all_models_loaded: Vec<LiveBackend>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct LiveBackend {
    model_name: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    recipe: String,
    #[serde(default)]
    pid: u32,
    #[serde(default)]
    launch_command: Vec<String>,
}

pub(super) struct EmbeddingIdentity {
    pub(super) space: EmbeddingSpace,
    connection: Arc<LemonadeConnection>,
    load_opts: ModelLoadOptions,
    router: Arc<RouterProof>,
    process: Mutex<Arc<BoundProcess>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BoundProcess {
    backend: LiveBackend,
    snapshot: ProcessSnapshot,
    pub(super) supports_staged_transport: bool,
}

impl EmbeddingIdentity {
    pub(super) async fn attest(
        connection: Arc<LemonadeConnection>,
        model: &str,
        dimensions: usize,
        load_opts: ModelLoadOptions,
    ) -> Result<Self> {
        let router = Arc::new(RouterProof::for_owned(&connection).await?);
        Self::attest_with_router(connection, model, dimensions, load_opts, router).await
    }

    pub(super) async fn attest_with_router(
        connection: Arc<LemonadeConnection>,
        model: &str,
        dimensions: usize,
        mut load_opts: ModelLoadOptions,
        router: Arc<RouterProof>,
    ) -> Result<Self> {
        let (version, backend) = live_backend(&connection, model)
            .await?
            .context("embedding model is not resident")?;
        router.check_version(&version)?;
        let (process, space) = attest_process(router.pid, backend, dimensions).await?;
        // Only use this target when reactivating a previously proven profile.
        load_opts.llamacpp_backend = Some("cpu".into());
        let identity = Self {
            space,
            connection,
            load_opts,
            router,
            process: Mutex::new(Arc::new(process)),
        };
        identity
            .confirm(identity.process.lock().await.as_ref())
            .await?;
        Ok(identity)
    }

    pub(super) async fn begin(&self) -> Result<Arc<BoundProcess>> {
        let mut bound = self.process.lock().await;
        self.router.check_snapshot()?;
        let name = &self.space.model;
        let live = match live_backend(&self.connection, name).await? {
            Some(live) => live,
            None => {
                load_model_for_recipe_with_connection(
                    self.connection.clone(),
                    name,
                    "llamacpp",
                    &self.load_opts,
                    &[],
                )
                .await?;
                live_backend(&self.connection, name)
                    .await?
                    .context("embedding model is not resident after loading")?
            }
        };
        self.bind_live(&mut bound, live).await
    }

    /// Read-only pin/revalidation. The admitted adapter must own any load
    /// separately so cancellation cannot drop a possibly-sent activation.
    pub(super) async fn resident(&self) -> Result<Option<Arc<BoundProcess>>> {
        let mut bound = self.process.lock().await;
        self.router.check_snapshot()?;
        let Some(live) = live_backend(&self.connection, &self.space.model).await? else {
            return Ok(None);
        };
        Ok(Some(self.bind_live(&mut bound, live).await?))
    }

    async fn bind_live(
        &self,
        bound: &mut Arc<BoundProcess>,
        live: (String, LiveBackend),
    ) -> Result<Arc<BoundProcess>> {
        self.router.check_version(&live.0)?;
        if live.1 == bound.backend {
            bound.check_snapshot()?;
        } else {
            // A restarted/evicted backend must establish the exact same stable
            // contract; PID and port are deliberately not identity fields.
            let (process, space) =
                attest_process(self.router.pid, live.1, self.space.dimensions).await?;
            ensure!(
                space == self.space,
                "the live embedding profile does not match its verified space"
            );
            self.confirm(&process).await?;
            *bound = Arc::new(process);
        }
        Ok(bound.clone())
    }

    pub(super) async fn confirm(&self, bound: &BoundProcess) -> Result<()> {
        let (version, backend) = live_backend(&self.connection, &self.space.model)
            .await?
            .context("embedding model is no longer resident")?;
        self.router.check_version(&version)?;
        self.router.check_snapshot()?;
        ensure!(
            backend == bound.backend,
            "embedding backend changed during inference"
        );
        bound.check_snapshot()
    }
}

impl BoundProcess {
    fn check_snapshot(&self) -> Result<()> {
        ensure!(
            process_snapshot(self.backend.pid)? == self.snapshot,
            "embedding process or its artifacts changed during inference"
        );
        Ok(())
    }
}

async fn live_backend(
    connection: &Arc<LemonadeConnection>,
    model: &str,
) -> Result<Option<(String, LiveBackend)>> {
    let health: Health = LemonadeHttpClient::from_connection(connection.clone())
        .get_json("/health")
        .await?;
    let mut matching = health
        .all_models_loaded
        .into_iter()
        .filter(|backend| backend.model_name == model);
    let Some(backend) = matching.next() else {
        return Ok(None);
    };
    ensure!(matching.next().is_none(), "embedding backend is ambiguous");
    ensure!(
        !health.version.is_empty()
            && backend.kind == "embedding"
            && backend.recipe == "llamacpp"
            && backend.device == "cpu"
            && backend.pid > 1,
        "no verified CPU llama.cpp embedding profile"
    );
    Ok(Some((health.version, backend)))
}

async fn attest_process(
    router_pid: u32,
    backend: LiveBackend,
    dimensions: usize,
) -> Result<(BoundProcess, EmbeddingSpace)> {
    tokio::task::spawn_blocking(move || attest_process_blocking(router_pid, backend, dimensions))
        .await?
}

fn attest_process_blocking(
    router_pid: u32,
    backend: LiveBackend,
    dimensions: usize,
) -> Result<(BoundProcess, EmbeddingSpace)> {
    let proc = PathBuf::from(format!("/proc/{}", backend.pid));
    let argv = fs::read(proc.join("cmdline"))?;
    ensure!(
        argv.strip_suffix(&[0]).is_some_and(|argv| argv
            .split(|byte| *byte == 0)
            .eq(backend.launch_command.iter().map(|arg| arg.as_bytes()))),
        "embedding process arguments are not attested by health"
    );
    let environment = fs::read(proc.join("environ"))?;
    ensure!(
        !environment
            .split(|byte| *byte == 0)
            .any(|variable| variable.starts_with(b"LLAMA_ARG_") || variable.starts_with(b"GGML_")),
        "unverified llama.cpp environment settings"
    );
    let (model_path, args) = embedding_args(&backend.launch_command)?;
    let model_path = fs::canonicalize(model_path)?;
    let exe = fs::read_link(proc.join("exe"))?;
    let snapshot = process_snapshot(backend.pid)?;
    ensure!(
        snapshot.parent_pid == router_pid,
        "the embedding backend is not a child of the verified Lemonade router"
    );
    ensure!(
        snapshot.files.contains_key(&exe),
        "the active embedding executable is not mapped"
    );
    let mut checkpoints = snapshot
        .files
        .keys()
        .filter(|path| path.extension().is_some_and(|ext| ext == "gguf"));
    ensure!(
        checkpoints.next() == Some(&model_path) && checkpoints.next().is_none(),
        "embedding requires a single attested mapped GGUF checkpoint"
    );
    let checkpoint_revision = digest_file(&model_path)?;
    let libraries = snapshot
        .files
        .keys()
        .filter(|path| **path != model_path)
        .map(|path| {
            Ok((
                path.file_name()
                    .context("mapped embedding file has no name")?
                    .to_owned(),
                digest_file(path)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut binaries = libraries;
    binaries.sort();
    // The child binaries/arguments prove the execution profile. The
    // separately verified router provides the text and float forwarding
    // contract. Equivalent routers do not alter a proven child profile.
    let supports_staged_transport = !environment.split(|byte| *byte == 0).any(|var| {
        [b"LD_PRELOAD=".as_slice(), b"LD_AUDIT="]
            .iter()
            .any(|prefix| {
                var.strip_prefix(*prefix)
                    .is_some_and(|value| !value.is_empty())
            })
    }) && staged_backend_is_pinned(&binaries);
    let profile = serde_json::to_vec(&(args, binaries))?;
    let space = EmbeddingSpace {
        model: backend.model_name.clone(),
        checkpoint_revision: format!("gguf:sha256:{checkpoint_revision}"),
        preprocessing: format!("{ROUTER_CONTRACT};llamacpp:gguf-tokenizer-and-profile:v1"),
        output_transform: format!("llamacpp:gguf-pooling-and-profile;{ROUTER_CONTRACT}:float"),
        implementation: format!(
            "owned-linux-llamacpp-cpu:v2:sha256:{:x}",
            Sha256::digest(profile)
        ),
        dimensions,
    };
    let process = BoundProcess {
        backend,
        snapshot,
        supports_staged_transport,
    };
    process.check_snapshot()?;
    Ok((process, space))
}

// Terminal ordering is reviewed for the Linux CPU b12973 route only.
fn staged_backend_is_pinned(binaries: &[(std::ffi::OsString, String)]) -> bool {
    const PINNED: &str = include_str!("embedding/llama-b12973-linux-cpu.sha256");
    const REQUIRED: &[&str] = &[
        "llama-server",
        "libllama-server-impl.so",
        "libllama-common.so.1.1.0",
        "libllama.so.1.1.0",
        "libggml-base.so.1.1.1",
        "libggml.so.1.1.1",
    ];
    let mut cpu = false;
    for (file, hash) in binaries {
        let Some(name) = file.to_str() else {
            return false;
        };
        if name == "llama-server"
            || ["libllama", "libggml", "libmtmd"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        {
            if !PINNED
                .lines()
                .filter_map(|line| line.split_once("  "))
                .any(|(digest, member)| member == name && digest == hash)
            {
                return false;
            }
            cpu |= name.starts_with("libggml-cpu-");
        }
    }
    cpu && REQUIRED
        .iter()
        .all(|name| binaries.iter().any(|(file, _)| file == *name))
}

fn embedding_args(command: &[String]) -> Result<(&Path, Vec<&str>)> {
    let mut args = command.iter().skip(1).map(String::as_str);
    let mut profile = Vec::new();
    let mut model = None;
    let mut embeddings = false;
    while let Some(arg) = args.next() {
        match arg {
            "-m" | "--model" if model.is_none() => {
                model = Some(Path::new(args.next().context("missing GGUF argument")?))
            }
            "--port" | "-lv" => {
                args.next()
                    .context("missing value in backend command")?
                    .parse::<u16>()?;
            }
            "--metrics" => {}
            "--embeddings" => {
                embeddings = true;
                profile.push(arg);
            }
            "--jinja" | "--no-jinja" => profile.push(arg),
            "--ctx-size" | "--parallel" | "-b" | "--batch-size" | "-ub" | "--ubatch-size"
            | "--threads" | "-t" => {
                let value = args.next().context("missing embedding profile option")?;
                value.parse::<u32>()?;
                profile.extend([arg, value]);
            }
            _ => anyhow::bail!("unverified option in CPU embedding profile"),
        }
    }
    let model = model.context("no GGUF in embedding command")?;
    ensure!(
        embeddings && model.is_absolute() && model.extension().is_some_and(|ext| ext == "gguf"),
        "unverified GGUF embedding profile"
    );
    Ok((model, profile))
}

fn digest_file(path: &Path) -> Result<String> {
    digest_reader(&mut File::open(path)?)
}

fn digest_reader(reader: &mut impl io::Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Debug, PartialEq, Eq)]
struct ProcessSnapshot {
    start_time: u64,
    parent_pid: u32,
    files: BTreeMap<PathBuf, (String, FileStamp)>,
}

#[derive(Debug, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Metadata> for FileStamp {
    fn from(m: Metadata) -> Self {
        Self {
            device: m.st_dev(),
            inode: m.st_ino(),
            size: m.st_size(),
            modified: (m.st_mtime(), m.st_mtime_nsec()),
            changed: (m.st_ctime(), m.st_ctime_nsec()),
        }
    }
}

fn process_snapshot(pid: u32) -> Result<ProcessSnapshot> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    ensure!(
        fs::read_link(proc.join("ns/mnt"))? == fs::read_link("/proc/self/ns/mnt")?,
        "embedding runtime must share the application's mount namespace"
    );
    let stat = fs::read_to_string(proc.join("stat"))?;
    // Fields 4 and 22, after the parenthesized comm (which can contain spaces).
    let mut stat = stat
        .rsplit_once(") ")
        .context("no embedding process stat fields")?
        .1
        .split_whitespace();
    let parent_pid = stat
        .nth(1)
        .context("no embedding process parent PID")?
        .parse()?;
    let start_time = stat
        .nth(17)
        .context("no embedding process start time")?
        .parse()?;
    let mut files = BTreeMap::new();
    for line in fs::read_to_string(proc.join("maps"))?.lines() {
        let mut columns = line.splitn(6, ' ');
        let (_, Some(perms), _, Some(device), Some(inode), Some(path)) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) else {
            continue;
        };
        let path = Path::new(path.trim_start());
        if !path.is_absolute() {
            continue;
        }
        ensure!(
            !path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)"),
            "mapped embedding artifact is deleted"
        );
        if !perms.contains('x') && !path.extension().is_some_and(|ext| ext == "gguf") {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = files.entry(path.to_owned()) {
            let stamp = FileStamp::from(fs::metadata(path)?);
            // Maps reports the superblock device, while stat can report the
            // subvolume device (notably Btrfs). Require the same namespace,
            // absolute path and inode; independently track both device stamps.
            ensure!(
                stamp.inode == inode.parse::<u64>()?,
                "mapped embedding artifact does not match its file"
            );
            entry.insert((device.to_owned(), stamp));
        }
    }
    Ok(ProcessSnapshot {
        start_time,
        parent_pid,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChunkType, EmbeddingProvider, EmbeddingTarget, KnowledgeGraph, LemonadeProvider,
        ObjectBuilder,
        config::StorageConfig,
        lemonade::{LemonadeServerCatalog, unload_model_with_connection},
        test_helpers::require_integration_url,
    };

    #[test]
    fn only_known_embedding_arguments_are_eligible() {
        let command = |extra: &[&str]| {
            [
                "/bin/llama-server",
                "-m",
                "/models/weights.gguf",
                "--embeddings",
                "--port",
                "8000",
            ]
            .into_iter()
            .chain(extra.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>()
        };
        let one = command(&["--ctx-size", "2048"]);
        let mut moved = one.clone();
        moved[2] = "/other/path/weights.gguf".into();
        moved[5] = "8001".into();
        assert_eq!(
            embedding_args(&one).unwrap().1,
            embedding_args(&moved).unwrap().1
        );
        let larger = command(&["--ctx-size", "4096"]);
        assert_ne!(
            embedding_args(&one).unwrap().1,
            embedding_args(&larger).unwrap().1
        );
        assert!(embedding_args(&command(&["--lora", "/tmp/adapter.gguf"])).is_err());
        assert!(embedding_args(&command(&["--pooling", "none"])).is_err());
    }

    fn fixture_connection(url: &str) -> Arc<LemonadeConnection> {
        let pid = std::env::var("UFORGE_TEST_OWNED_LEMOND_PID")
            .unwrap()
            .parse()
            .unwrap();
        Arc::new(
            LemonadeConnection::with_credentials(
                url,
                LemonadeOwnership::Embedded,
                std::env::var("LEMONADE_API_KEY").ok(),
                std::env::var("LEMONADE_ADMIN_API_KEY").ok(),
                Default::default(),
            )
            .unwrap()
            .with_owned_router_pid(Some(pid)),
        )
    }

    #[test]
    fn router_artifact_verification_rejects_a_different_running_executable() {
        let result = RouterProof::attest(std::process::id());
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("artifact has no verified embedding forwarding contract"),
        );
    }

    #[tokio::test]
    async fn owned_router_rejects_a_same_version_override_artifact() {
        use std::io::Write;

        let url = require_integration_url!();
        if std::env::var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
            eprintln!("SKIP: proof requires the owned Make fixture, not an external runtime");
            return;
        }
        let connection = fixture_connection(&url);
        let pid = connection.owned_router_pid().unwrap();
        let proof = RouterProof::attest(pid).unwrap();
        let health: Health = LemonadeHttpClient::from_connection(connection)
            .get_json("/health")
            .await
            .unwrap();
        proof.check_version(&health.version).unwrap();

        // The same release bytes plus an extra trailing byte are still a
        // runnable ELF and report the same health version. Launch this path
        // directly through the launcher used by UFORGE_LEMOND_PATH.
        let fixture = tempfile::tempdir().unwrap();
        let override_path = fixture.path().join("lemond");
        fs::copy(
            fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
            &override_path,
        )
        .unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&override_path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let modified = super::super::EmbeddedLemonade::launch_from(
            override_path,
            fixture.path().join("private"),
            13450..=13465,
            Default::default(),
        )
        .await
        .unwrap();
        let connection = modified.connection();
        let overridden_health = LemonadeHttpClient::from_connection(connection.clone())
            .get_json::<Health>("/health")
            .await;
        let attestation =
            EmbeddingIdentity::attest(connection, "fixture", 2, Default::default()).await;
        modified.shutdown().await;
        assert_eq!(overridden_health.unwrap().version, health.version);
        assert!(
            attestation
                .err()
                .unwrap()
                .to_string()
                .contains("artifact has no verified embedding forwarding contract")
        );
    }

    // Validate the wire response itself. Using the provider's batch method here
    // would hide missing and duplicate items behind its singleton fallback.
    fn indexed_fixture_vectors(
        mut data: Vec<async_openai::types::embeddings::Embedding>,
        inputs: usize,
        dimensions: usize,
    ) -> Result<Vec<Vec<f32>>> {
        anyhow::ensure!(
            data.len() == inputs,
            "expected {inputs} batch items, got {}",
            data.len()
        );
        data.sort_unstable_by_key(|item| item.index);
        data.into_iter()
            .enumerate()
            .map(|(index, item)| {
                anyhow::ensure!(
                    item.index as usize == index,
                    "expected batch index {index}, got {}",
                    item.index
                );
                anyhow::ensure!(
                    item.embedding.len() == dimensions
                        && item.embedding.iter().all(|value| value.is_finite()),
                    "invalid vector at batch index {index}"
                );
                Ok(item.embedding)
            })
            .collect()
    }

    #[test]
    fn raw_batch_fixture_rejects_missing_duplicate_and_out_of_range_indices() {
        for indices in [vec![0], vec![0, 0], vec![0, 2], vec![0, 1, 2]] {
            let data = indices
                .iter()
                .map(|&index| async_openai::types::embeddings::Embedding {
                    index,
                    object: "embedding".into(),
                    embedding: vec![1.0, 0.0],
                })
                .collect();
            assert!(indexed_fixture_vectors(data, 2, 2).is_err(), "{indices:?}");
        }
    }

    #[tokio::test]
    async fn owned_pinned_embedding_transport_loads_probes_and_serves_after_eviction() {
        use crate::{
            EMBEDDING_DIMENSIONS,
            lemonade::{
                QualityTier, SelectedModel, embedding::admitted::AdmittedEmbedding,
                serving_admission::SHARED_OWNER_TEST,
            },
            queue::{CancellationToken, InferenceError, InferenceQueueBuilder},
            search::SearchCaller,
        };
        let url = require_integration_url!();
        if std::env::var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
            eprintln!("SKIP: staged transport proof requires the owned Make fixture");
            return;
        }
        let _isolated = SHARED_OWNER_TEST.lock().await;
        let connection = fixture_connection(&url);
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
            .await
            .unwrap();
        let Some(model) = catalog.models.iter().find(|model| {
            model.downloaded
                && model.id == "ggml-org/embeddinggemma-300M-GGUF"
                && model.recipe == "llamacpp"
        }) else {
            eprintln!("SKIP: cached EmbeddingGemma GGUF fixture unavailable");
            return;
        };
        if !catalog.backends.iter().any(|backend| {
            backend.recipe == "llamacpp" && backend.backend == "cpu" && backend.state == "installed"
        }) {
            eprintln!("SKIP: CPU llama.cpp fixture unavailable");
            return;
        }
        let selected = SelectedModel {
            model_id: model.id.clone(),
            recipe: model.recipe.clone(),
            checkpoint: model.checkpoint.clone(),
            backend: Some("cpu".into()),
            quality_tier: QualityTier::Standard,
            load_opts: ModelLoadOptions {
                ctx_size: Some(2048),
                ..Default::default()
            },
            max_context_window: None,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: vec![],
        };
        let token = CancellationToken::new();
        let provider = AdmittedEmbedding::activate(
            connection.clone(),
            &selected,
            EMBEDDING_DIMENSIONS,
            &token,
        )
        .await
        .unwrap();
        let space = provider.embedding_space().unwrap();
        let queue =
            InferenceQueueBuilder::admitted_embedding_lane("standard".into(), 100, provider);
        let text = "A harbor shines beside the reef";
        let before = queue
            .submit_search_embedding(text, token.clone(), SearchCaller::User)
            .await
            .unwrap();
        assert_eq!(before.len(), EMBEDDING_DIMENSIONS);
        // Deliberate private-fixture eviction, not a routing policy. A cold
        // user search must not load; the next bulk attempt may reactivate the
        // exact same live space without recursively acquiring admission.
        unload_model_with_connection(connection.clone(), &selected.model_id)
            .await
            .unwrap();
        assert!(matches!(
            queue
                .submit_search_embedding(text, token.clone(), SearchCaller::User)
                .await,
            Err(InferenceError::CapabilityUnavailable { .. })
        ));
        assert!(
            live_backend(&connection, &selected.model_id)
                .await
                .unwrap()
                .is_none()
        );
        let vectors = queue
            .embed_bulk_with_cancellation((0..33).map(|_| text.to_string()), token)
            .await
            .unwrap();
        assert_eq!(vectors.len(), 33);
        assert_eq!(queue.embedding_space(), Some(&space));
        assert_eq!(queue.stats().counters.succeeded, 3); // search, real batch of 32, unpadded tail
        assert!(vectors.iter().all(|vector| {
            vector.len() == before.len()
                && vector
                    .iter()
                    .zip(&before)
                    .all(|(a, b)| (a - b).abs() <= 1e-5)
        }));
    }

    #[tokio::test]
    async fn owned_cpu_profile_survives_backend_restart_and_retrieves_the_same_fixture() {
        let url = require_integration_url!();
        if std::env::var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
            eprintln!("SKIP: proof requires the owned Make fixture, not an external runtime");
            return;
        }
        let connection = fixture_connection(&url);
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
            .await
            .unwrap();
        let Some(model) = catalog.models.iter().find(|model| {
            model.downloaded
                && model.id == "ggml-org/embeddinggemma-300M-GGUF"
                && model.recipe == "llamacpp"
        }) else {
            eprintln!("SKIP: cached EmbeddingGemma GGUF fixture unavailable");
            return;
        };
        if !catalog.backends.iter().any(|backend| {
            backend.recipe == "llamacpp" && backend.backend == "cpu" && backend.state == "installed"
        }) {
            eprintln!("SKIP: CPU llama.cpp fixture unavailable");
            return;
        }
        let model = &model.id;
        let opts = ModelLoadOptions {
            ctx_size: Some(2048),
            llamacpp_backend: Some("cpu".into()),
            ..Default::default()
        };
        if catalog
            .loaded
            .iter()
            .any(|loaded| loaded.model_name == *model)
        {
            unload_model_with_connection(connection.clone(), model)
                .await
                .unwrap();
        }
        load_model_for_recipe_with_connection(connection.clone(), model, "llamacpp", &opts, &[])
            .await
            .unwrap();
        let provider = LemonadeProvider::from_connection_for_lane(connection.clone(), model, &opts)
            .await
            .unwrap();
        let space = match provider.embedding_space() {
            Some(space) => space,
            None => panic!(
                "owned CPU GGUF must report an evidenced space: {:?}",
                EmbeddingIdentity::attest(
                    connection.clone(),
                    model,
                    provider.dimensions().unwrap(),
                    opts.clone()
                )
                .await
                .err()
            ),
        };
        let dir = tempfile::tempdir().unwrap();
        let config = StorageConfig {
            db_path: dir.path().to_owned(),
            embedding_dimensions: space.dimensions,
            ..Default::default()
        };
        let graph = KnowledgeGraph::with_storage_config(&config).unwrap();
        let texts = [
            "  A lighthouse shines beside the harbor — at night!\n",
            "A dragon sleeps beneath the forest.\t",
        ];
        // Compare raw router and child responses for the exact same input arrays.
        // Neither path may retry with singleton requests to repair a bad batch.
        let (_, backend) = live_backend(&connection, model).await.unwrap().unwrap();
        let port = backend
            .launch_command
            .windows(2)
            .find(|args| args[0] == "--port")
            .unwrap()[1]
            .parse::<u16>()
            .unwrap();
        use async_openai::types::embeddings::CreateEmbeddingResponse;

        let direct = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let router = LemonadeHttpClient::from_connection(connection.clone());
        let mut vectors = Vec::new();
        for inputs in [&texts[..1], &texts[..]] {
            let body = serde_json::json!({ "model": model, "input": inputs });
            let routed: CreateEmbeddingResponse =
                router.post_json("/embeddings", &body).await.unwrap();
            let child: CreateEmbeddingResponse = direct
                .post(format!("http://127.0.0.1:{port}/v1/embeddings"))
                .timeout(std::time::Duration::from_secs(30))
                .json(&body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            vectors = indexed_fixture_vectors(routed.data, inputs.len(), space.dimensions)
                .expect("router must return one vector per input index");
            let child = indexed_fixture_vectors(child.data, inputs.len(), space.dimensions)
                .expect("child must return one vector per input index");
            for (index, (routed, direct)) in vectors.iter().zip(&child).enumerate() {
                assert!(
                    routed
                        .iter()
                        .zip(direct)
                        .all(|(a, b)| (a - b).abs() <= 1e-6),
                    "router changed vector for input {index}"
                );
            }
        }

        let mut chunks = Vec::new();
        for (text, vector) in texts.iter().zip(&vectors) {
            let node = ObjectBuilder::location(text.to_string())
                .add_to_graph(&graph)
                .unwrap();
            let chunk = graph
                .add_text_chunk(node, text.to_string(), ChunkType::Description)
                .unwrap()[0];
            graph.upsert_chunk_embedding(&space, chunk, vector).unwrap();
            chunks.push(chunk);
        }
        drop(graph);
        unload_model_with_connection(connection.clone(), model)
            .await
            .unwrap();
        // Same function across backend processes and single/batch request shapes.
        let query = provider.embed(texts[0]).await.unwrap();
        let graph = KnowledgeGraph::with_storage_config(&config).unwrap();
        graph
            .check_embedding_space(EmbeddingTarget::Standard, &space)
            .unwrap();
        let results = graph.search_chunks_semantic(&space, &query, 2).unwrap();
        assert_eq!(results[0].0, chunks[0]);
        assert!(
            results[0].3.abs() <= 1e-5,
            "same-profile cosine tolerance: {}",
            results[0].3
        );
        assert!(results[1].3 > results[0].3 + 0.01);

        // The same alias, artifact and width with a different effective
        // profile does not inherit permission to query or write.
        unload_model_with_connection(connection.clone(), model)
            .await
            .unwrap();
        let changed = ModelLoadOptions {
            llamacpp_args: Some("--threads 1".into()),
            ..opts
        };
        load_model_for_recipe_with_connection(connection, model, "llamacpp", &changed, &[])
            .await
            .unwrap();
        let error = provider.embed(texts[0]).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not match its verified space"),
            "{error:#}"
        );
    }
}
