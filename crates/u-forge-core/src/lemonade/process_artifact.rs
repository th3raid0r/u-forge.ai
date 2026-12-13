//! Linux executing-artifact primitives shared by the chat and embedding contracts.

use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io,
    os::linux::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

pub(super) const LEMOND_2026_50_10_SHA256: &str =
    "beffef2e73acffdf08afc3cf502da0fa07bb4e2890e6953260226954af28c03e";

pub(super) fn digest_file(path: &Path) -> Result<String> {
    digest_reader(&mut File::open(path)?)
}

pub(super) fn digest_reader(reader: &mut impl io::Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProcessSnapshot {
    start_time: u64,
    pub(super) parent_pid: u32,
    pub(super) files: BTreeMap<PathBuf, (String, FileStamp)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileStamp {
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

pub(super) fn process_snapshot(pid: u32) -> Result<ProcessSnapshot> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    ensure!(
        fs::read_link(proc.join("ns/mnt"))? == fs::read_link("/proc/self/ns/mnt")?,
        "serving runtime must share the application's mount namespace"
    );
    let stat = fs::read_to_string(proc.join("stat"))?;
    // Fields 4 and 22, after the parenthesized comm (which can contain spaces).
    let mut stat = stat
        .rsplit_once(") ")
        .context("no serving process stat fields")?
        .1
        .split_whitespace();
    let parent_pid = stat
        .nth(1)
        .context("no serving process parent PID")?
        .parse()?;
    let start_time = stat
        .nth(17)
        .context("no serving process start time")?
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
            "mapped serving artifact is deleted"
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
                "mapped serving artifact does not match its file"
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
