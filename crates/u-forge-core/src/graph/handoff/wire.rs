//! Editable world snapshots and the legacy sealed v1/v2 reader.
use super::{CancellationToken, Identity, Release, Snapshot, Summary};
use anyhow::{Context, Result, ensure};
use serde::{
    Serialize,
    de::{
        DeserializeOwned, DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess,
        Visitor,
    },
};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

pub(super) const PACKAGE_FILE: &str = "u-forge-default.v1.ontology.json";
const SCHEMA: &str = "schema.json";
const MANIFEST: &str = "manifest.json";
const NODES: &str = "nodes.jsonl";
const EDGES: &str = "edges.jsonl";
const ONTOLOGY: &str = "ontology";
const MAX_STREAM: usize = 32 << 20;
const MAX_ROWS: usize = 100_000;
const MAX_RECORD: usize = 256 << 10;

fn pin() -> Identity {
    Identity {
        ontology: "u-forge-default".into(),
        version: 1,
        sha256: "7570be829f2e27a38340c64b9aeac27f4e33b99be881418a9306b3c01a64f510".into(),
    }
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

// A normal serde_json::Value parse has already discarded duplicate keys.
// Consume the fields that survived typed decoding exactly once, independent
// of ordering, whitespace and the spelling of numbers.
struct SavedFields(serde_json::Value);

impl<'de> DeserializeSeed<'de> for SavedFields {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        match self.0 {
            serde_json::Value::Object(_) => input.deserialize_map(self),
            serde_json::Value::Array(_) => input.deserialize_seq(self),
            _ => input.deserialize_ignored_any(IgnoredAny).map(|_| ()),
        }
    }
}

impl<'de> Visitor<'de> for SavedFields {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a record matching the saved fields")
    }

    fn visit_map<M: MapAccess<'de>>(mut self, mut map: M) -> Result<(), M::Error> {
        let fields = self
            .0
            .as_object_mut()
            .expect("object selected by deserialize");
        while let Some(key) = map.next_key::<String>()? {
            let value = fields
                .remove(&key)
                .ok_or_else(|| M::Error::custom(format!("Unknown or duplicate field '{key}'")))?;
            map.next_value_seed(SavedFields(value))?;
        }
        Ok(())
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        let serde_json::Value::Array(items) = self.0 else {
            unreachable!()
        };
        for item in items {
            seq.next_element_seed(SavedFields(item))?;
        }
        Ok(())
    }
}

fn decode<T: DeserializeOwned + Serialize>(
    sealed: bool,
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
        if sealed {
            ensure!(
                line(&row)? == record,
                "Noncanonical handoff record {}",
                rows.len() + 1
            );
        } else {
            SavedFields(serde_json::to_value(&row)?)
                .deserialize(&mut serde_json::Deserializer::from_slice(record))
                .with_context(|| format!("Invalid record {}", rows.len() + 1))?;
        }
        rows.push(row);
    }
    Ok(rows)
}

struct LegacyFiles {
    package: Vec<u8>,
    nodes: Vec<u8>,
    edges: Vec<u8>,
}

impl LegacyFiles {
    // One definition for writer and reader. No optional/unknown features,
    // untrusted paths, counts used as allocation hints, or volatile fields.
    fn manifest(&self, graph: &Snapshot) -> Result<(Vec<u8>, Summary)> {
        let entry = |data: &[u8]| serde_json::json!({"bytes":data.len(),"sha256":sha(data)});
        let package = pin();
        let node_count = graph.nodes.len();
        let edge_count = graph.edges.len();
        // Use format 1 unless the world needs property visibility.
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
                (format!("{ONTOLOGY}/{PACKAGE_FILE}")):entry(&self.package),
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

#[cfg(test)]
pub(super) fn write_legacy(
    dir: &Path,
    release: &Release,
    graph: &Snapshot,
    cancel: &CancellationToken,
) -> Result<Summary> {
    let files = LegacyFiles {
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
    // The former filename is recognized only for export destination checks.
    [MANIFEST, NODES, EDGES]
        .iter()
        .all(|name| dir.join(name).is_file())
        && [SCHEMA, PACKAGE_FILE, "sine-nomine.v1.ontology.json"]
            .iter()
            .any(|name| dir.join(ONTOLOGY).join(name).is_file())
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

fn inventory() -> serde_json::Value {
    serde_json::json!({
        "format":"u-forge.world", "version":3,
        "files":["ontology/schema.json", NODES, EDGES]
    })
}

fn summary(manifest: &[u8], release: &Release, graph: &Snapshot) -> Summary {
    Summary {
        sha256: sha(manifest),
        package: release.identity().clone(),
        node_count: graph.nodes.len(),
        edge_count: graph.edges.len(),
    }
}

pub(super) fn write(
    dir: &Path,
    release: &Release,
    graph: &Snapshot,
    cancel: &CancellationToken,
) -> Result<Summary> {
    let snapshot = release.snapshot()?;
    let schema = snapshot.render_snapshot()?;
    ensure!(schema.len() <= MAX_RECORD, "Schema exceeds handoff limit");
    let manifest = line(&inventory())?;
    fs::create_dir(dir.join(ONTOLOGY))?;
    fs::write(dir.join(ONTOLOGY).join(SCHEMA), schema)?;
    fs::write(dir.join(NODES), encode(&graph.nodes, cancel)?)?;
    fs::write(dir.join(EDGES), encode(&graph.edges, cancel)?)?;
    fs::write(dir.join(MANIFEST), &manifest)?;
    Ok(summary(&manifest, &snapshot, graph))
}

pub(super) fn read_selected(
    dir: &Path,
    expected: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(Summary, Snapshot, Release)> {
    cancel.check_cancelled()?;
    directory(dir, &[MANIFEST, ONTOLOGY, NODES, EDGES])?;
    let manifest = read_file(dir, MANIFEST, 4096)?;
    if let Some(expected) = expected {
        ensure!(sha(&manifest) == expected, "Manifest digest mismatch");
    }
    let ontology = dir.join(ONTOLOGY);
    let header: serde_json::Value = serde_json::from_slice(&manifest)?;
    let editable = header == inventory();
    ensure!(
        editable || matches!(header["version"].as_u64(), Some(1 | 2)),
        "Unsupported universe manifest: expected format 3 and its file list, or legacy format 1 or 2"
    );
    let name = if editable { SCHEMA } else { PACKAGE_FILE };
    directory(&ontology, &[name])?;
    let package = read_file(&ontology, name, MAX_RECORD)?;
    let nodes = read_file(dir, NODES, MAX_STREAM)?;
    let edges = read_file(dir, EDGES, MAX_STREAM)?;
    let mut graph = Snapshot {
        nodes: decode(!editable, &nodes, cancel).context(NODES)?,
        edges: decode(!editable, &edges, cancel).context(EDGES)?,
    };
    if editable {
        let release = Release::read_snapshot(&package)?;
        graph.sort();
        return Ok((summary(&manifest, &release, &graph), graph, release));
    }

    // Old sealed handoffs retain their original integrity checks.
    ensure!(
        sha(&package) == "cb606ebaf9bb21d94a187be56b173f2e6277b4d298a729e1b0b6b0e8e0f96989",
        "Wrong ontology artifact"
    );
    let files = LegacyFiles {
        package,
        nodes,
        edges,
    };
    let (canonical, summary) = files.manifest(&graph)?;
    ensure!(
        manifest == canonical,
        "Unsupported manifest or mismatched files"
    );
    let release = super::decode_release(&files.package, &summary.package.ontology, 1, None)?;
    Ok((summary, graph, release))
}
