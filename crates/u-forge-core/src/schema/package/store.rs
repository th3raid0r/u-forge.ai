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
    let mut chain = Vec::new();
    for number in 1..=version {
        let file = path(directory, ontology, number);
        let read = || -> Result<Release> {
            let bytes = read_regular(&file)?;
            let artifact: Artifact = serde_json::from_slice(&bytes)?;
            ensure!(
                artifact.release.ontology == ontology && artifact.release.version == number,
                "Expected {ontology} v{number}"
            );
            let release = artifact.release.validate(chain.last())?;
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
        };
        let release = read().with_context(|| format!("Cannot load {}", file.display()))?;
        chain.push(release);
    }
    Ok(chain)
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
