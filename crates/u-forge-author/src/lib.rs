//! Development-only, scratch graph authoring. Hosts choose the scratch
//! directory once. No operation accepts a path or exposes a graph handle.

mod creation;
mod discovery;
mod facts;
mod search;
mod session;
pub use creation::*;
pub use discovery::*;
pub use facts::*;
pub use search::*;
pub use session::*;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use u_forge_core::{
    EffectiveOntology, KnowledgeGraph, StorageConfig,
    queue::CancellationToken,
    schema::package::{Candidate, Identity, Release, load_chain},
};

/// Host-only input. Installing a package pins the reviewed digest, not just a filename.
#[derive(Debug, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum Initialize {
    Snapshot {
        file: PathBuf,
    },
    Legacy {
        directory: PathBuf,
        ontology: String,
    },
    Package {
        directory: PathBuf,
        target: Identity,
    },
}

#[derive(Debug, Serialize)]
pub struct Status<'a> {
    pub package: &'a Identity,
    pub revision: String,
}

pub struct Workspace {
    graph: KnowledgeGraph,
    packages: PathBuf,
    release: Release,
    world: String,
}

/// Long-lived hosts pin the world, not an ontology snapshot. Revalidate on
/// each operation so external activation is visible without changing worlds.
#[derive(Clone)]
pub struct WorkspaceBinding {
    storage: StorageConfig,
    world: String,
}

impl WorkspaceBinding {
    pub fn bind(root: PathBuf) -> Result<Self> {
        Self::configured(StorageConfig {
            db_path: root,
            ..Default::default()
        })
    }

    pub fn configured(storage: StorageConfig) -> Result<Self> {
        let world = Workspace::open_configured(&storage)?.world;
        Ok(Self { storage, world })
    }

    pub fn reopen(&self) -> Result<Workspace> {
        let workspace = Workspace::open_configured(&self.storage)?;
        ensure!(workspace.world == self.world, "Scratch universe replaced");
        Ok(workspace)
    }
}

use u_forge_core::graph::handoff::{MARKER, PACKAGES};

// The SQLite marker selects the chain; never infer "latest" from disk.
fn chain_path(root: &Path, id: &Identity) -> Result<PathBuf> {
    ensure!(
        id.sha256.len() == 64 && id.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid scratch package digest"
    );
    let path = root.join(PACKAGES).join(&id.sha256);
    match path.symlink_metadata() {
        Ok(kind) => ensure!(
            kind.is_dir(),
            "Invalid scratch chain directory: {}",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(path)
}

fn revision(world: &str, digest: [u8; 32]) -> String {
    format!("{world}:{}", hex::encode(digest))
}

impl Workspace {
    /// Require exclusive creation, even for an existing empty directory. Publish
    /// the scratch marker last: a partial setup cannot be reopened as a world.
    pub fn initialize(root: &Path, source: Initialize) -> Result<Self> {
        let releases = match source {
            Initialize::Snapshot { file } => vec![Release::read_snapshot(&fs::read(file)?)?],
            Initialize::Legacy {
                directory,
                ontology,
            } => vec![Candidate::legacy(ontology, &directory)?],
            Initialize::Package { directory, target } => {
                let chain = load_chain(&directory, &target.ontology, target.version)?;
                ensure!(
                    chain.last().map(Release::identity) == Some(&target),
                    "Package digest mismatch; check the selected release"
                );
                chain
            }
        };
        Self::install(
            &StorageConfig {
                db_path: root.into(),
                ..Default::default()
            },
            releases,
        )
    }

    fn install(storage: &StorageConfig, mut releases: Vec<Release>) -> Result<Self> {
        let root = &storage.db_path;
        let release = releases.pop().context("Empty package chain")?;
        fs::create_dir(root).with_context(|| {
            format!(
                "Select a new scratch directory with an existing parent: {}",
                root.display()
            )
        })?;
        let packages = root.join(PACKAGES);
        fs::create_dir(&packages)?;
        for item in releases.iter().chain([&release]) {
            item.publish(&packages)?;
        }
        let graph = KnowledgeGraph::with_storage_config(storage)?;
        let preview = graph.preview_migration(&packages, release.identity(), None)?;
        graph.apply_migration(&preview, &CancellationToken::new())?;
        let world = graph.world_id()?.to_string();
        std::io::Write::write_all(
            &mut fs::File::create_new(root.join(MARKER))?,
            world.as_bytes(),
        )?;
        Ok(Self {
            graph,
            packages,
            release,
            world,
        })
    }

    /// Export to the fixed host grant, never a path from MCP arguments.
    pub fn export_world(
        &self,
        destination: &Path,
        cancel: &CancellationToken,
    ) -> Result<u_forge_core::graph::handoff::Summary, Issue> {
        self.graph
            .export_world(&self.release, destination, cancel)
            .map_err(|error| Issue::new("export_failed", format!("{error:#}")))
    }

    /// Accept only our own single-package scratch layout. Never let the graph's
    /// create-on-open behavior turn a typo into an ungoverned database.
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_configured(&StorageConfig {
            db_path: root.into(),
            ..Default::default()
        })
    }

    fn open_configured(storage: &StorageConfig) -> Result<Self> {
        let root = &storage.db_path;
        for (path, directory) in [
            (root.to_path_buf(), true),
            (root.join(PACKAGES), true),
            (root.join(MARKER), false),
            (root.join("knowledge.db"), false),
        ] {
            let kind = fs::symlink_metadata(&path)
                .with_context(|| format!("Incomplete scratch workspace: {}", path.display()))?
                .file_type();
            ensure!(
                if directory {
                    kind.is_dir()
                } else {
                    kind.is_file()
                },
                "Invalid scratch path: {}",
                path.display()
            );
        }
        let world = fs::read_to_string(root.join(MARKER))?;
        // Never let SQLite reinterpret a relative host path like file:copy
        // as a URI and open a different workspace before the ID check.
        let graph = KnowledgeGraph::with_storage_config(&StorageConfig {
            db_path: root.canonicalize()?,
            ..storage.clone()
        })?;
        ensure!(
            graph.world_id()?.to_string() == world,
            "Scratch universe ID mismatch"
        );
        let mut packages = root.join(PACKAGES);
        let release = graph
            .installed_release_from(|id| {
                let addressed = chain_path(root, id)?;
                if addressed.try_exists()? {
                    packages = addressed;
                }
                Ok(packages.clone())
            })?
            .context("Scratch universe has no activated package")?;
        ensure!(
            graph.list_schemas()?.len() == 1,
            "Unexpected additional namespaces in scratch universe"
        );
        Ok(Self {
            graph,
            packages,
            release,
            world,
        })
    }

    fn revision(&self, ontology: &EffectiveOntology) -> Result<String> {
        Ok(revision(&self.world, ontology.revision_digest()?))
    }

    pub fn status(&self) -> Result<Status<'_>> {
        Ok(Status {
            package: self.release.identity(),
            revision: self.revision(&self.graph.ontology())?,
        })
    }
}
