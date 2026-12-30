use anyhow::{Context as _, Result, ensure};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::watch;
use u_forge_documents::{
    CancelToken, Edition, Format, ImportError, Issue, Library, LibraryError, PageProgress,
    PdfImporter, Source,
};
use uuid::Uuid;

pub(super) enum Request {
    Refresh,
    File(PathBuf, Option<Uuid>, i64),
    Retry(Source),
}

pub(super) fn run(
    library: &mut Library,
    importer: &mut Option<Box<PdfImporter>>,
    request: Request,
    cancel: &CancelToken,
    progress: watch::Sender<String>,
) -> Result<String> {
    ensure!(!cancel.is_cancelled(), ImportError::Cancelled);
    let ordinary_import = matches!(request, Request::File(_, None, _));
    let (source, bytes) = match request {
        Request::Refresh => return Ok(String::new()),
        Request::File(path, replace, group) => {
            let format = Format::from_path(&path)
                .context("Choose a PDF, EPUB, MD, TXT, DOCX, ODT, RTF, HTML, CSV or XLSX file")?;
            let bytes =
                std::fs::read(&path).with_context(|| format!("Reading {}", path.display()))?;
            ensure!(!cancel.is_cancelled(), ImportError::Cancelled);
            let title = path
                .file_stem()
                .context("Choose a document")?
                .to_string_lossy();
            let source =
                library.stage_with_cancellation(replace, group, &title, format, &bytes, cancel)?;
            (source, bytes)
        }
        Request::Retry(source) => {
            let bytes = library
                .original(&source)?
                .context("Saved document unavailable")?;
            (source, bytes)
        }
    };
    let edition = library
        .editions()?
        .into_iter()
        .find(|e| e.source == source)
        .context("This edition is no longer current or pending")?;
    if ordinary_import && !edition.current {
        return Ok(format!(
            "{} is a pending replacement. Choose Retry on that edition to finish replacing the current book.",
            label(&edition)
        ));
    }
    if complete(&edition) {
        return Ok(format!("Already imported: {}", label(&edition)));
    }
    ensure!(!cancel.is_cancelled(), ImportError::Cancelled);
    progress.send_replace(format!("Converting {}…", edition.title));
    let report = Arc::new(move |page: PageProgress| {
        progress.send_replace(format!(
            "Converted {} of {} pages…",
            page.pages_done, page.pages_selected
        ));
    });
    let import = edition.convert(bytes, importer, cancel, Some(report))?;
    ensure!(import.source == source, LibraryError::SourceMismatch);
    let retained = library.publish(&import, cancel)?;
    Ok(format!(
        "{}: {}",
        edition.title,
        if retained.is_complete() {
            "Import complete"
        } else {
            "Partial import — see coverage below"
        }
    ))
}

pub(super) fn message(error: &anyhow::Error) -> String {
    match error.downcast_ref::<ImportError>() {
        Some(ImportError::MissingLayout(path)) => format!(
            "Missing Docling layout model. Lookup: {path}. Reinstall or repair the app, then Retry."
        ),
        Some(ImportError::Cancelled) => "Import cancelled.".into(),
        _ if matches!(
            error.downcast_ref::<LibraryError>(),
            Some(LibraryError::Cancelled)
        ) =>
        {
            "Import cancelled.".into()
        }
        _ => format!("Document Library: {error:#}"),
    }
}

pub(super) fn complete(edition: &Edition) -> bool {
    edition.coverage.as_ref().is_some_and(|c| c.is_complete())
}

pub(crate) fn label(edition: &Edition) -> String {
    format!(
        "{} · {}",
        edition.title,
        edition.source.revision.chars().take(12).collect::<String>()
    )
}

pub(super) fn coverage(edition: &Edition) -> String {
    let Some(c) = &edition.coverage else {
        return format!(
            "Saved {} · not indexed",
            edition.format.extension().to_ascii_uppercase()
        );
    };
    let state = if c.is_complete() {
        "Complete"
    } else {
        "Partial"
    };
    let mut text = if c.unpaged {
        format!(
            "{state} · {} · {} passages",
            edition.format.extension().to_ascii_uppercase(),
            c.passage_count
        )
    } else {
        format!(
            "{state} · {}/{} pages · {} passages",
            c.pages_done, c.pages_selected, c.passage_count
        )
    };
    if let Some(issue) = c.issues.first() {
        let reason = match issue {
            Issue::TimedOut => "Timed out".to_owned(),
            Issue::NoPassagesOnPage(page) => format!("No passages on p. {page}"),
            Issue::MissingProvenance(item) => format!("Missing source for {item}"),
            Issue::ConversionNotice(notice) => notice.clone(),
        };
        text.push_str(&format!(" · {reason}"));
        if c.issues.len() > 1 {
            text.push_str(&format!(" (+{} more)", c.issues.len() - 1));
        }
    }
    text
}
