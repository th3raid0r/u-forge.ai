//! Closed v1/v2 directories. Filenames are constants, never input from a manifest.
use super::{CancellationToken, Identity, Release, Snapshot, Summary};
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

pub(super) const PACKAGE_FILE: &str = "sine-nomine.v1.ontology.json";
const MANIFEST: &str = "manifest.json";
const NODES: &str = "nodes.jsonl";
const EDGES: &str = "edges.jsonl";
const ONTOLOGY: &str = "ontology";
const MAX_STREAM: usize = 32 << 20;
const MAX_ROWS: usize = 100_000;
const MAX_RECORD: usize = 256 << 10;

fn pin() -> Identity {
    Identity {
        ontology: "sine-nomine".into(),
        version: 1,
        sha256: "8ac2e93af54ac316df2fcea7b14263147df15baa56298fe14d6e1cea6de19377".into(),
    }
}

pub(super) fn check_package(identity: &Identity) -> Result<()> {
    ensure!(
        *identity == pin(),
        "Expected the initial Sine Nomine proposal package"
    );
    Ok(())
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut json = serde_json::to_value(value)?;
    json.sort_all_objects();
    let mut bytes = serde_json::to_vec(&json)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= MAX_RECORD, "Record exceeds handoff limit");
    Ok(bytes)
}

fn encode(rows: &[impl Serialize], cancel: &CancellationToken) -> Result<Vec<u8>> {
    ensure!(rows.len() <= MAX_ROWS, "Too many records");
    let mut data = Vec::new();
    for row in rows {
        cancel.check_cancelled()?;
        let bytes = line(row)?;
        ensure!(
            data.len() + bytes.len() <= MAX_STREAM,
            "Handoff stream too large"
        );
        data.extend(bytes);
    }
    Ok(data)
}

fn decode<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<Vec<T>> {
    let mut rows = Vec::new();
    for record in bytes.split_inclusive(|&b| b == b'\n') {
        ensure!(
            rows.len() < MAX_ROWS && record.len() <= MAX_RECORD,
            "Handoff record limit"
        );
        cancel.check_cancelled()?;
        let row: T = serde_json::from_slice(record)?;
        // Also rejects omitted fields, duplicates, unknowns, invalid numbers
        // and a final record with no terminating LF.
        ensure!(
            line(&row)? == record,
            "Noncanonical handoff record {}",
            rows.len() + 1
        );
        rows.push(row);
    }
    Ok(rows)
}

struct Files {
    package: Vec<u8>,
    nodes: Vec<u8>,
    edges: Vec<u8>,
}

impl Files {
    // One definition for writer and reader. No optional/unknown features,
    // untrusted paths, counts used as allocation hints, or volatile fields.
    fn manifest(&self, graph: &Snapshot) -> Result<(Vec<u8>, Summary)> {
        let entry = |data: &[u8]| serde_json::json!({"bytes":data.len(),"sha256":sha(data)});
        let package = pin();
        let node_count = graph.nodes.len();
        let edge_count = graph.edges.len();
        // Preserve v1 byte-for-byte unless the world needs the new feature.
        // The reader derives this from the records too, rejecting downgrades.
        let mut requires = vec!["anchored-edges", "edge-rules"];
        let version = if graph
            .nodes
            .iter()
            .any(|n| !n.visibility_overrides.is_empty())
        {
            requires.push("property-visibility");
            2
        } else {
            1
        };
        let bytes = line(&serde_json::json!({
            "format":"u-forge.world", "version":version,
            "requires":requires,
            "package":package, "namespace":"imported_schemas",
            "node_count":node_count, "edge_count":edge_count,
            "files":{
                "ontology/sine-nomine.v1.ontology.json":entry(&self.package),
                "nodes.jsonl":entry(&self.nodes), "edges.jsonl":entry(&self.edges)
            }
        }))?;
        let summary = Summary {
            sha256: sha(&bytes),
            package,
            node_count,
            edge_count,
        };
        Ok((bytes, summary))
    }
}

pub(super) fn write(
    dir: &Path,
    release: &Release,
    graph: &Snapshot,
    cancel: &CancellationToken,
) -> Result<Summary> {
    let files = Files {
        package: release.render()?,
        nodes: encode(&graph.nodes, cancel)?,
        edges: encode(&graph.edges, cancel)?,
    };
    let (manifest, summary) = files.manifest(graph)?;
    fs::create_dir(dir.join(ONTOLOGY))?;
    fs::write(dir.join(ONTOLOGY).join(PACKAGE_FILE), files.package)?;
    fs::write(dir.join(NODES), files.nodes)?;
    fs::write(dir.join(EDGES), files.edges)?;
    fs::write(dir.join(MANIFEST), manifest)?;
    Ok(summary)
}

/// Identify a bundle whose closed directory layout an export must not change.
pub(super) fn is_handoff_directory(dir: &Path) -> bool {
    [MANIFEST, NODES, EDGES]
        .iter()
        .all(|name| dir.join(name).is_file())
        && dir.join(ONTOLOGY).join(PACKAGE_FILE).is_file()
}

fn directory(dir: &Path, names: &[&str]) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Expected a handoff directory"
    );
    for item in dir.read_dir()? {
        let name = item?.file_name();
        ensure!(names.iter().any(|n| name == *n), "Unexpected handoff entry");
    }
    Ok(())
}

fn read_file(dir: &Path, name: &str, limit: usize) -> Result<Vec<u8>> {
    let path = dir.join(name);
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected regular file: {name}"
    );
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected regular file: {name}");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File too large: {name}");
    Ok(bytes)
}

pub(super) fn read(
    dir: &Path,
    expected: &str,
    cancel: &CancellationToken,
) -> Result<(Summary, Snapshot, Vec<u8>)> {
    read_selected(dir, Some(&[expected]), cancel)
}

pub(super) fn read_selected(
    dir: &Path,
    expected: Option<&[&str]>,
    cancel: &CancellationToken,
) -> Result<(Summary, Snapshot, Vec<u8>)> {
    cancel.check_cancelled()?;
    directory(dir, &[MANIFEST, ONTOLOGY, NODES, EDGES])?;
    let manifest = read_file(dir, MANIFEST, 4096)?;
    if let Some(expected) = expected {
        ensure!(
            expected.contains(&sha(&manifest).as_str()),
            "Manifest digest mismatch"
        );
    }
    let ontology = dir.join(ONTOLOGY);
    directory(&ontology, &[PACKAGE_FILE])?;
    let package = read_file(&ontology, PACKAGE_FILE, MAX_RECORD)?;
    // Never compile untrusted definitions, even with a self-consistent manifest.
    ensure!(
        sha(&package) == "eacbcdbbbc6aaf6eada34d78d9b272f94f0efdd6c64fc27f97fcd77e5adebf04",
        "Wrong ontology artifact"
    );
    let files = Files {
        package,
        nodes: read_file(dir, NODES, MAX_STREAM)?,
        edges: read_file(dir, EDGES, MAX_STREAM)?,
    };
    let graph = Snapshot {
        nodes: decode(&files.nodes, cancel).context(NODES)?,
        edges: decode(&files.edges, cancel).context(EDGES)?,
    };
    let (canonical, summary) = files.manifest(&graph)?;
    ensure!(
        manifest == canonical,
        "Unsupported manifest or mismatched files"
    );
    Ok((summary, graph, files.package))
}
