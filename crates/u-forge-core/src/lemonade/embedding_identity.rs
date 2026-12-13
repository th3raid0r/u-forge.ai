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
    process: Mutex<Arc<BoundProcess>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct BoundProcess {
    version: String,
    backend: LiveBackend,
    snapshot: ProcessSnapshot,
}

impl EmbeddingIdentity {
    pub(super) async fn attest(
        connection: Arc<LemonadeConnection>,
        model: &str,
        dimensions: usize,
        mut load_opts: ModelLoadOptions,
    ) -> Result<Self> {
        ensure!(
            connection.ownership() == LemonadeOwnership::Embedded,
            "embedding provenance requires the owned Lemonade runtime"
        );
        let (version, backend) = live_backend(&connection, model)
            .await?
            .context("embedding model is not resident")?;
        let (process, space) = attest_process(version, backend, dimensions).await?;
        // Only use this target when reactivating a previously proven profile.
        load_opts.llamacpp_backend = Some("cpu".into());
        let identity = Self {
            space,
            connection,
            load_opts,
            process: Mutex::new(Arc::new(process)),
        };
        identity
            .confirm(identity.process.lock().await.as_ref())
            .await?;
        Ok(identity)
    }

    pub(super) async fn begin(&self) -> Result<Arc<BoundProcess>> {
        let mut bound = self.process.lock().await;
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
        if live.0 == bound.version && live.1 == bound.backend {
            bound.check_snapshot()?;
        } else {
            // A restarted/evicted backend must establish the exact same stable
            // contract; PID and port are deliberately not identity fields.
            let (process, space) = attest_process(live.0, live.1, self.space.dimensions).await?;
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
        ensure!(
            version == bound.version && backend == bound.backend,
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
    version: String,
    backend: LiveBackend,
    dimensions: usize,
) -> Result<(BoundProcess, EmbeddingSpace)> {
    tokio::task::spawn_blocking(move || attest_process_blocking(version, backend, dimensions))
        .await?
}

fn attest_process_blocking(
    version: String,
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
    let profile = serde_json::to_vec(&(version.as_str(), args, binaries))?;
    let space = EmbeddingSpace {
        model: backend.model_name.clone(),
        checkpoint_revision: format!("gguf:sha256:{checkpoint_revision}"),
        preprocessing: "openai:string-array:verbatim;llamacpp:gguf-tokenizer-and-profile:v1".into(),
        output_transform: "llamacpp:gguf-pooling-and-profile;openai:float:v1".into(),
        implementation: format!(
            "owned-linux-llamacpp-cpu:v1:sha256:{:x}",
            Sha256::digest(profile)
        ),
        dimensions,
    };
    let process = BoundProcess {
        version,
        backend,
        snapshot,
    };
    process.check_snapshot()?;
    Ok((process, space))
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
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Debug, PartialEq, Eq)]
struct ProcessSnapshot {
    start_time: u64,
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
        "embedding backend must share the application's mount namespace"
    );
    let stat = fs::read_to_string(proc.join("stat"))?;
    // Field 22, after the parenthesized comm (which can contain spaces).
    let start_time = stat
        .rsplit_once(") ")
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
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
    Ok(ProcessSnapshot { start_time, files })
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

    #[tokio::test]
    async fn owned_cpu_profile_survives_backend_restart_and_retrieves_the_same_fixture() {
        let url = require_integration_url!();
        if std::env::var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
            eprintln!("SKIP: proof requires the owned Make fixture, not an external runtime");
            return;
        }
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &url,
                LemonadeOwnership::Embedded,
                std::env::var("LEMONADE_API_KEY").ok(),
                std::env::var("LEMONADE_ADMIN_API_KEY").ok(),
                Default::default(),
            )
            .unwrap(),
        );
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
            "A lighthouse shines beside the harbor.",
            "A dragon sleeps beneath the forest.",
        ];
        let vectors = provider
            .embed_batch(texts.map(str::to_owned).to_vec())
            .await
            .unwrap();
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
