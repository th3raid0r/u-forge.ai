//! Explicit, offline operator drill. Never resolve a desktop profile or live service.

mod checkpoint;

use anyhow::{Result, bail};
use checkpoint::Action;
use std::{env, path::Path};

fn main() -> Result<()> {
    const USAGE: &str =
        "usage: graph_checkpoint backup|restore|restore-original SOURCE_DIR DEST_DIR";
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [action, source, destination] = args.as_slice() else {
        bail!(USAGE);
    };
    let action = match action.to_str() {
        Some("backup") => Action::Backup,
        Some("restore") => Action::Restore,
        Some("restore-original") => Action::RestoreOriginal,
        _ => bail!(USAGE),
    };
    let settings = checkpoint::run(action, Path::new(source), Path::new(destination), || Ok(()))?;
    println!(
        "{action:?} complete (graph only; chat and dock excluded).\n[storage]\nembedding_dimensions = {}\nhigh_quality_embedding_dimensions = {}",
        settings.embedding_dimensions, settings.high_quality_embedding_dimensions
    );
    Ok(())
}
