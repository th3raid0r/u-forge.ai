//! Logical GM snapshots always restore to a fresh world. Desktop setup can
//! also seed the pinned example while activating rules in a pristine graph.
#[cfg(test)]
mod tests;
mod wire;

use super::{KnowledgeGraphStorage as Storage, edit::check_ontology, migration};
use crate::{
    Edge, KnowledgeGraph, ObjectMetadata, StorageConfig,
    queue::CancellationToken,
    schema::package::{Identity, Release, decode_release, load_chain},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{collections::HashMap, fs, path::Path};

pub const PACKAGES: &str = "packages";
pub const MARKER: &str = "scratch-world-id";

#[derive(Debug, Serialize)]
pub struct Summary {
    /// Digest of the complete manifest, to convey out of band.
    pub sha256: String,
    pub package: Identity,
    pub node_count: usize,
    pub edge_count: usize,
}

#[derive(PartialEq)]
pub(super) struct Snapshot {
    nodes: Vec<ObjectMetadata>,
    edges: Vec<Edge>,
}

// Put each cardinality group together. None sorts before a keyed item.
type EdgeOrder<'a> = (
    uuid::Uuid,
    Option<&'a crate::EdgeAnchor>,
    &'a str,
    uuid::Uuid,
    Option<&'a crate::EdgeAnchor>,
);

fn edge_order(e: &Edge) -> EdgeOrder<'_> {
    (
        e.from.0,
        e.from_anchor.as_deref(),
        e.edge_type.as_str(),
        e.to.0,
        e.to_anchor.as_deref(),
    )
}

impl Snapshot {
    fn capture(
        graph: &KnowledgeGraph,
        release: &Release,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        Self::capture_matching(graph, cancel, |schema| migration::verify(schema, release))
    }

    fn capture_matching(
        graph: &KnowledgeGraph,
        cancel: &CancellationToken,
        verify: impl FnOnce(&crate::SchemaDefinition) -> Result<()>,
    ) -> Result<Self> {
        cancel.check_cancelled()?;
        let ontology = graph.ontology();
        let mut schemas = ontology.definitions();
        verify(schemas.next().context("Missing u-forge-default-v1 rules")?)?;
        ensure!(
            schemas.next().is_none(),
            "Additional namespaces are not portable"
        );
        let mut conn = graph.storage.conn.lock();
        let tx = conn.transaction()?;
        // This SELECT pins the same SQLite snapshot for both subsequent reads.
        check_ontology(&tx, &ontology)?;
        let mut snapshot = Self::read_on(&tx, cancel)?;
        tx.commit()?;
        drop(conn);
        snapshot.sort();
        snapshot.validate(graph, &ontology, cancel)?;
        Ok(snapshot)
    }

    fn read_on(tx: &rusqlite::Transaction<'_>, cancel: &CancellationToken) -> Result<Self> {
        let nodes = Storage::get_all_objects_on(tx)?;
        cancel.check_cancelled()?;
        let edges = Storage::get_all_edges_on(tx)?;
        Ok(Self { nodes, edges })
    }

    fn sort(&mut self) {
        self.nodes.sort_unstable_by_key(|n| n.id.0);
        self.edges
            .sort_unstable_by(|a, b| edge_order(a).cmp(&edge_order(b)));
    }

    pub(super) fn seed(
        &self,
        tx: &rusqlite::Transaction<'_>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.insert(tx, cancel)?;
        let mut readback = Self::read_on(tx, cancel)?;
        readback.sort();
        ensure!(self == &readback, "Starter fact readback mismatch");
        Ok(())
    }

    pub(super) fn validate(
        &self,
        graph: &KnowledgeGraph,
        view: &crate::EffectiveOntology,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut owners = HashMap::new();
        let mut anchors = crate::schema::AnchorIndex::default();
        ensure!(
            self.nodes.windows(2).all(|w| w[0].id.0 < w[1].id.0),
            "Duplicate or unordered node"
        );
        for node in &self.nodes {
            cancel.check_cancelled()?;
            ensure!(
                !node.name.trim().is_empty() && node.properties.get("name").is_none(),
                "Expected a single node name"
            );
            graph
                .schema_manager
                .validate_object_strict(view, node)
                .with_context(|| format!("Invalid node {}", node.id))?;
            anchors.add(view, node)?;
            owners.insert(node.id, node);
        }
        let mut previous = None;
        for edge in &self.edges {
            cancel.check_cancelled()?;
            // SQLite REAL affinity can store -0.0 as integer zero. Reject that
            // spelling rather than publish a world with a different digest.
            ensure!(
                edge.weight.is_finite() && edge.weight.to_bits() != (-0.0_f32).to_bits(),
                "Invalid edge weight: expected finite f32; use positive zero"
            );
            let source = owners.get(&edge.from).context("Missing source")?;
            let target = owners.get(&edge.to).context("Missing target")?;
            crate::SchemaManager::check_edge(
                view,
                edge,
                source,
                target,
                crate::schema::AnchorCheck::Snapshot(&anchors),
            )?;
            if let Some(prev) = previous {
                ensure!(
                    edge_order(prev) < edge_order(edge),
                    "Duplicate or unordered edge"
                );
                view.check_cardinality(edge, &source.object_type, std::iter::once(prev))?;
            }
            previous = Some(edge);
        }
        Ok(())
    }

    // Only called on a private, newly installed graph. The ordinary edit
    // path deliberately refuses new links to retired items and touches times.
    fn restore(&self, graph: &KnowledgeGraph, cancel: &CancellationToken) -> Result<()> {
        self.validate(graph, &graph.ontology(), cancel)?;
        let mut conn = graph.storage.conn.lock();
        let tx = conn.transaction()?;
        self.insert(&tx, cancel)?;
        tx.commit()?;
        Ok(())
    }

    fn insert(&self, tx: &rusqlite::Transaction<'_>, cancel: &CancellationToken) -> Result<()> {
        for batch in self.nodes.chunks(512) {
            cancel.check_cancelled()?;
            Storage::upsert_nodes_on(tx, batch)?;
        }
        for edge in &self.edges {
            cancel.check_cancelled()?;
            Storage::upsert_edge_on(tx, edge)?;
        }
        Ok(())
    }
}

/// The bundled examples remain independently pinned, including when selected
/// through the schema and initial-data workflow.
pub const EEL_GATE_SHA256: &str =
    "b4a65412cadddd1b5aa28b6e809d72288b36b5c2b2beab86e6ab89a1bf4a4b68";
const ASTERION_SHA256: &str = "59d972c55d09123043f104142c8b2183cd4735058dd3aede1d4e2252d9db8d81";

pub fn is_world_manifest(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "manifest.json")
}

pub(super) fn starter(
    manifest: &Path,
    selected: &crate::SchemaDefinition,
    cancel: &CancellationToken,
) -> Result<(Summary, Snapshot)> {
    let (summary, snapshot, expected) =
        read_manifest(manifest, Some(&[ASTERION_SHA256, EEL_GATE_SHA256]), cancel)?;
    check_desktop_rules(selected, expected)?;
    Ok((summary, snapshot))
}

fn check_desktop_rules(
    installed: &crate::SchemaDefinition,
    mut expected: crate::SchemaDefinition,
) -> Result<()> {
    expected.id = installed.id;
    expected.created_at = installed.created_at;
    expected.updated_at = installed.updated_at;
    ensure!(
        &expected == installed,
        "World handoff requires the bundled u-forge-default-v1 rules and icons"
    );
    Ok(())
}

/// Read an explicitly chosen local handoff, or independently pin one for Demo World.
/// The codec checks the bundled ontology bytes and all manifest entries in either case.
pub(super) fn read_manifest(
    manifest: &Path,
    expected: Option<&[&str]>,
    cancel: &CancellationToken,
) -> Result<(Summary, Snapshot, crate::SchemaDefinition)> {
    ensure!(
        is_world_manifest(manifest),
        "Select the world's manifest.json"
    );
    let root = std::path::absolute(manifest)?;
    let dir = root.parent().context("Expected a handoff directory")?;
    let (summary, snapshot, package) = wire::read_selected(dir, expected, cancel)?;
    let release = decode_release(
        &package,
        &summary.package.ontology,
        summary.package.version,
        None,
    )?;
    wire::check_package(release.identity())?;
    Ok((summary, snapshot, release.canvas_definition()?))
}

impl KnowledgeGraph {
    /// Desktop imports install an icon-bearing definition snapshot, not a
    /// migration package marker. Match that exact definition before exporting.
    pub fn export_desktop_world(
        &self,
        release: &Release,
        destination: &Path,
        cancel: &CancellationToken,
    ) -> Result<Summary> {
        let parent = destination.parent().context("Choose an export folder")?;
        let parent = parent
            .canonicalize()
            .context("Open the selected export folder")?;
        ensure!(
            !parent.ancestors().any(wire::is_handoff_directory),
            "Choose a folder outside the existing world handoff"
        );
        wire::check_package(release.identity())?;
        let snapshot = Snapshot::capture_matching(self, cancel, |schema| {
            check_desktop_rules(schema, release.canvas_definition()?)
        })?;
        publish(destination, cancel, |dir| {
            wire::write(dir, release, &snapshot, cancel)
        })
    }

    /// Export a single committed revision to a new host-selected directory.
    pub fn export_world(
        &self,
        release: &Release,
        destination: &Path,
        cancel: &CancellationToken,
    ) -> Result<Summary> {
        wire::check_package(release.identity())?;
        let snapshot = Snapshot::capture(self, release, cancel)?;
        publish(destination, cancel, |dir| {
            wire::write(dir, release, &snapshot, cancel)
        })
    }
}

/// Everything a host needs to bind the world without fallible post-rename I/O.
#[derive(Debug)]
pub struct ImportedWorld {
    pub summary: Summary,
    pub path: std::path::PathBuf,
    pub world_id: uuid::Uuid,
    pub revision_digest: [u8; 32],
}

/// Validate an independently pinned handoff and publish a new workspace.
/// The returned ID belongs to the destination, never the source.
pub fn import_world(
    source: &Path,
    sha256: &str,
    storage: &StorageConfig,
    cancel: &CancellationToken,
) -> Result<ImportedWorld> {
    let parent = storage
        .db_path
        .parent()
        .context("Expected a new workspace")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let parent = parent.canonicalize()?;
    let destination = parent.join(
        storage
            .db_path
            .file_name()
            .context("Expected a new workspace")?,
    );
    // The bundled Unix SQLite VFS caps full pathnames at 512 bytes.
    // Reserve room for the journal, not just the much shorter staging name.
    ensure!(
        destination.join("knowledge.db-journal").as_os_str().len() < 512,
        "Workspace path too long for SQLite"
    );
    ensure!(
        !parent.starts_with(source.canonicalize()?),
        "Destination inside handoff"
    );
    let (summary, snapshot, package) = wire::read(source, sha256, cancel)?;
    publish(&destination, cancel, |dir| {
        let packages = dir.join(PACKAGES);
        fs::create_dir(&packages)?;
        fs::write(packages.join(wire::PACKAGE_FILE), package)?;
        let target = &summary.package;
        let release = load_chain(&packages, &target.ontology, target.version)?
            .pop()
            .context("Missing package")?;
        ensure!(release.identity() == target, "Mismatched ontology");
        let config = StorageConfig {
            db_path: dir.into(),
            ..storage.clone()
        };
        let graph = KnowledgeGraph::with_storage_config(&config)?;
        let preview = graph.preview_migration(&packages, target, None)?;
        graph.apply_migration(&preview, cancel)?;
        snapshot.restore(&graph, cancel)?;
        let id = graph.world_id()?;
        drop(graph);
        // Prove that the closed database, not an in-memory projection, matches.
        let reopened = KnowledgeGraph::with_storage_config(&config)?;
        let saved = Snapshot::capture(&reopened, &release, cancel)?;
        ensure!(
            saved.nodes == snapshot.nodes && saved.edges == snapshot.edges,
            "World readback mismatch"
        );
        fs::write(dir.join(MARKER), id.to_string())?;
        ensure!(
            id == reopened.world_id()?,
            "World identity changed on reopen"
        );
        Ok(ImportedWorld {
            summary,
            path: destination.clone(),
            world_id: id,
            revision_digest: reopened.ontology().revision_digest()?,
        })
    })
}

fn publish<T>(
    destination: &Path,
    cancel: &CancellationToken,
    build: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let parent = destination.parent().context("Expected a new destination")?;
    ensure!(
        destination.file_name().is_some() && !destination.try_exists()?,
        "Destination exists or is invalid"
    );
    let mut builder = tempfile::Builder::new();
    builder.prefix(".handoff-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = builder.tempdir_in(parent)?;
    let result = build(stage.path())?;
    let _permit = cancel.publication_permit()?;
    rename_new(stage.path(), destination)?;
    // Disarm cleanup: a different directory could now occupy the old path.
    let _ = stage.keep();
    Ok(result)
}

#[cfg(target_os = "linux")]
fn rename_new(from: &Path, to: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
        .context("Cannot publish world without replacing an existing destination")
}

#[cfg(not(target_os = "linux"))]
fn rename_new(_: &Path, _: &Path) -> Result<()> {
    anyhow::bail!("World handoff requires atomic no-replace directory publication on Linux")
}
