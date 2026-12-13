//! Pins derived from the verified 2026.50.10 router and b12973 Vulkan archives.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::lemonade::{
    owned_native::OwnedNative,
    process_artifact::{FileStamp, LEMOND_2026_50_10_SHA256, digest_reader},
};

// resources/backend_versions.json from router archive 56deab30…e357909.
// Its vulkan b12973 entry pins the archive aadbc4fd…8b2297fa, from which
// both the regular member and symlink lists below were generated.
const MANIFEST: &str = "c334ff5fe959f0715c3ac81ebb8b76400ab43152b6afea29e98274549c17dcf0";
const MEMBERS: &str = include_str!("b12973.sha256");
const LINKS: &str = include_str!("b12973.symlinks");
const GGUF: &str = "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87";

pub(in crate::lemonade) fn verify_router_package(dir: &Path) -> Result<()> {
    verify_file(&dir.join("lemond"), LEMOND_2026_50_10_SHA256)?;
    let resources = dir.join("resources");
    verify_file(&resources.join("backend_versions.json"), MANIFEST)?;
    verify_file(
        &resources.join("defaults.json"),
        "1236054202becfe5df61c7b6675a4e7138943a72c6370a20b1a50538a659b69a",
    )?;
    Ok(())
}

pub(super) struct Artifacts {
    pub(super) dir: PathBuf,
    pub(super) model: PathBuf,
    pub(super) mapped: BTreeMap<PathBuf, FileStamp>,
    manifest: (PathBuf, FileStamp),
}

impl Artifacts {
    pub(super) fn verify(owned: &OwnedNative, model: &Path) -> Result<Self> {
        ensure!(
            owned.launcher.is_isolated(),
            "Vulkan requires a private launch snapshot"
        );
        owned.check_router()?;
        let manifest = fs::read_link(format!("/proc/{}/exe", owned.pid()))?
            .parent()
            .context("no executing router directory")?
            .join("resources/backend_versions.json");
        let manifest_stamp = verify_file(&manifest, MANIFEST)?;
        let dir = owned.launcher.data_root().join("bin/llamacpp/vulkan");
        let mut mapped = BTreeMap::new();
        for (digest, name) in MEMBERS.lines().map(|line| line.split_once("  ").unwrap()) {
            let path = dir.join(name);
            mapped.insert(path.clone(), verify_file(&path, digest)?);
        }
        let model = owned.local_checkpoint(model.to_str().context("invalid GGUF path")?)?;
        ensure!(
            !model.starts_with(&dir),
            "GGUF is inside the executable cache"
        );
        mapped.insert(model.clone(), verify_file(&model, GGUF)?);
        let artifacts = Self {
            dir,
            model,
            mapped,
            manifest: (manifest, manifest_stamp),
        };
        artifacts.check()?;
        owned.check_router()?;
        Ok(artifacts)
    }

    pub(super) fn check(&self) -> Result<()> {
        let (path, stamp) = &self.manifest;
        ensure!(file_stamp(path)? == *stamp, "router manifest changed");
        for (path, stamp) in &self.mapped {
            ensure!(
                file_stamp(path)? == *stamp,
                "pinned Vulkan file changed: {}",
                path.display()
            );
        }
        let mut count = 0;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if self.mapped.contains_key(&path) {
                ensure!(
                    entry.file_type()?.is_file(),
                    "pinned archive member was replaced"
                );
            } else if entry.file_name() == "version.txt" {
                ensure!(
                    entry.file_type()?.is_file() && fs::read_to_string(path)?.trim() == "b12973",
                    "unverified Vulkan cache version"
                );
            } else {
                let target = LINKS.lines().find_map(|line| {
                    let (name, target) = line.split_once(' ').unwrap();
                    (entry.file_name() == name).then_some(Path::new(target))
                });
                ensure!(
                    target == Some(fs::read_link(path)?.as_path()),
                    "unverified archive link"
                );
            }
            count += 1;
        }
        ensure!(
            count == MEMBERS.lines().count() + LINKS.lines().count() + 1, // version.txt
            "incomplete archive layout"
        );
        Ok(())
    }
}

fn file_stamp(path: &Path) -> Result<FileStamp> {
    ensure!(
        path.canonicalize()? == path,
        "non-canonical pinned artifact"
    );
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "pinned artifact is not a regular file");
    Ok(meta.into())
}

fn verify_file(path: &Path, expected: &str) -> Result<FileStamp> {
    let before = file_stamp(path)?;
    let mut file = File::open(path)?;
    ensure!(
        FileStamp::from(file.metadata()?) == before
            && digest_reader(&mut file)? == expected
            && file_stamp(path)? == before,
        "unverified Vulkan artifact: {}",
        path.display()
    );
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_contents_symlink_and_replacement() {
        let root = tempfile::tempdir().unwrap();
        let artifact = root.path().join("member");
        let expected = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        fs::write(&artifact, "wrong").unwrap();
        assert!(verify_file(&artifact, expected).is_err());
        fs::write(&artifact, "").unwrap();
        let stamp = verify_file(&artifact, expected).unwrap();
        let previous = root.path().join("old");
        fs::rename(&artifact, &previous).unwrap();
        fs::write(&artifact, "").unwrap();
        assert_ne!(verify_file(&artifact, expected).unwrap(), stamp);
        fs::remove_file(&artifact).unwrap();
        std::os::unix::fs::symlink(previous, &artifact).unwrap();
        assert!(verify_file(&artifact, expected).is_err());
    }
}
