//! Checksums for staged files and distribution fixtures.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};
pub(super) const LEMOND_2026_52_0_SHA256: &str =
    "44517b1d131facb44f5ffafd057de515d432e01c29b25dee3fb7ba272b80d4b0";

pub(super) fn digest_file(path: &Path) -> Result<String> {
    digest_reader(&mut File::open(path)?)
}

pub(super) fn digest_reader(reader: &mut impl io::Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
