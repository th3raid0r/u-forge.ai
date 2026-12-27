//! Print one passage per line; progress and conversion coverage go to stderr.
use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, Result};
use u_forge_documents::{CancelToken, PdfImporter};
use uuid::Uuid;

fn main() -> Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let id = args.next().context("expected document UUID")?;
    let id = Uuid::parse_str(&id.to_string_lossy()).context("invalid document UUID")?;
    let path = PathBuf::from(args.next().context("expected PDF path")?);
    let pdf = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let import = PdfImporter::new()?.import(
        id,
        &pdf,
        &CancelToken::new(),
        None,
        Some(Arc::new(|page| {
            eprintln!(
                "page {} ({}/{})",
                page.page_no, page.pages_done, page.pages_selected
            )
        })),
    )?;
    let mut out = io::stdout().lock();
    for passage in &import.passages {
        serde_json::to_writer(&mut out, passage)?;
        writeln!(out)?;
    }
    eprintln!(
        "{}: {}/{} pages, {} passages",
        import.source.revision,
        import.pages_done,
        import.pages_selected,
        import.passages.len()
    );
    if import.is_complete() {
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("partial import: {:?}", import.issues);
        Ok(ExitCode::from(2))
    }
}
