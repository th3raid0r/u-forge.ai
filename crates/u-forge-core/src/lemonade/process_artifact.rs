//! Checksums for staged files and distribution fixtures.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};
pub(super) const LEMOND_2026_51_5_SHA256: &str =
    "95c1d374873cc361e2e105f2e4aac919a36655f8ebb3fe166ac0bac7f8bf5ea4";

pub(super) fn digest_file(path: &Path) -> Result<String> {
    digest_reader(&mut File::open(path)?)
}

pub(super) fn digest_reader(reader: &mut impl io::Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
