//! The desktop and AppDir install Pi's native library beside the executable.

use std::{env, path::PathBuf};

use anyhow::{Context, Result};

pub(super) fn path() -> Result<PathBuf> {
    Ok(env::current_exe()
        .context("locating the executable for native Pi Code Mode")?
        .with_file_name("librpi_codemode.so"))
}
