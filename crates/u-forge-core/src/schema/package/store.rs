//! A directory is an append-only collection of release files. No mutable
//! latest pointer: callers always select an explicit ontology and version.
use super::{Candidate, Origin, Release, canonical, check_id};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    sha256: String,
    release: Candidate,
}

fn path(directory: &Path, ontology: &str, version: u32) -> PathBuf {
    directory.join(format!("{ontology}.v{version}.ontology.json"))
}

/// Inspect and compile a complete, ordered lineage without opening a world.
pub fn load_chain(directory: &Path, ontology: &str, version: u32) -> Result<Vec<Release>> {
    check_id(ontology)?;
    ensure!(version > 0, "Release versions start at 1");
    // A world snapshot can start a lineage at any positive version. Walk
    // back only while each artifact actually declares a predecessor.
    let mut pending = Vec::new();
    for number in (1..=version).rev() {
        let file = path(directory, ontology, number);
        let bytes =
            read_regular(&file).with_context(|| format!("Cannot load {}", file.display()))?;
        let artifact: Artifact = serde_json::from_slice(&bytes)
            .with_context(|| format!("Cannot load {}", file.display()))?;
        let upgrade = matches!(artifact.release.origin, Origin::Upgrade { .. });
        pending.push((number, bytes, artifact));
        if !upgrade {
            break;
        }
    }
    let mut chain = Vec::new();
    for (number, bytes, artifact) in pending.into_iter().rev() {
        let release = checked_release(artifact, &bytes, ontology, number, chain.last())
            .with_context(|| {
                format!(
                    "Cannot load {}",
                    path(directory, ontology, number).display()
                )
            })?;
        chain.push(release);
    }
    Ok(chain)
}

pub(crate) fn decode_release(
    bytes: &[u8],
    ontology: &str,
    version: u32,
    previous: Option<&Release>,
) -> Result<Release> {
    checked_release(
        serde_json::from_slice(bytes)?,
        bytes,
        ontology,
        version,
        previous,
    )
}

fn checked_release(
    artifact: Artifact,
    bytes: &[u8],
    ontology: &str,
    version: u32,
    previous: Option<&Release>,
) -> Result<Release> {
    ensure!(
        artifact.release.ontology == ontology && artifact.release.version == version,
        "Expected {ontology} v{version}"
    );
    let release = artifact.release.validate(previous)?;
    ensure!(
        artifact.sha256 == release.identity.sha256,
        "Release content SHA-256 mismatch"
    );
    // Reject duplicate keys and positional struct encodings, not just
    // differences visible after a last-key-wins JSON parse.
    ensure!(
        release.render()? == bytes,
        "Non-canonical release; edit a candidate and export it again"
    );
    Ok(release)
}

fn read_regular(file: &Path) -> Result<Vec<u8>> {
    ensure!(
        file.symlink_metadata()?.is_file(),
        "Expected a regular release file: {}",
        file.display()
    );
    Ok(fs::read(file)?)
}

impl Release {
    pub(crate) fn render_snapshot(&self) -> Result<Vec<u8>> {
        canonical(self.source())
    }

    /// Compile editable world rules without requiring a release envelope or history.
    pub fn read_snapshot(bytes: &[u8]) -> Result<Self> {
        let source: Candidate = serde_json::from_slice(bytes)?;
        ensure!(
            matches!(source.origin, Origin::Snapshot),
            "Expected a universe schema snapshot"
        );
        source.validate(None)
    }

    pub fn render(&self) -> Result<Vec<u8>> {
        canonical(&Artifact {
            sha256: self.identity.sha256.clone(),
            release: self.source.clone(),
        })
    }

    /// Publish one complete release into an existing directory. Its exact
    /// predecessor chain must already be present. Identical retries are safe.
    pub fn publish(&self, directory: &Path) -> Result<PathBuf> {
        if let Origin::Upgrade { predecessor, .. } = &self.source.origin {
            let chain = load_chain(directory, &predecessor.ontology, predecessor.version)?;
            ensure!(
                chain.last().map(Self::identity) == Some(predecessor),
                "Published predecessor does not match {predecessor:?}"
            );
        }
        let file = path(directory, &self.identity.ontology, self.identity.version);
        let bytes = self.render()?;
        // In-memory JSON can exceed the reader's recursion limit.
        serde_json::from_slice::<Artifact>(&bytes).context("Release cannot be read back")?;
        let mut staged = NamedTempFile::new_in(directory)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        match staged.persist_noclobber(&file) {
            Ok(_) => Ok(file),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                if read_regular(&file)? != bytes {
                    bail!(
                        "Conflicting release at {}; publish a successor instead",
                        file.display()
                    );
                }
                Ok(file)
            }
            Err(error) => Err(error).with_context(|| format!("Cannot publish {}", file.display())),
        }
    }
}
