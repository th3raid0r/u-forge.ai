//! Blocking document conversion for the user's library. No world handle or model
//! server is involved. Keep one importer on a worker for repeated conversions.
mod format;
mod index;
mod library;
mod passage;
mod search;
mod words;

use std::time::Duration;

pub use docling_pdf::{CancelToken, PageProgress, PageProgressHook};
use docling_pdf::{Completion, HeadingHierarchyOptions, PdfError, Pipeline};
pub use format::Format;
pub use index::{IndexCoverage, Retrieval};
pub use library::{Coverage, Edition, Group, Library, LibraryError, Reading, UNGROUPED};
pub use passage::{Bounds, Header, Location, Passage, Region, TableRow};
pub use search::{
    PassageEvidence, PassageHit, PassageMode, PassageRequest, PassageSearch, SemanticCoverage,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;
pub use words::{WordHit, Words};

/// A library-assigned identity and the SHA-256 of the exact bytes converted.
/// A path, display title or similarly named book cannot stand in for either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub document_id: Uuid,
    pub revision: String,
}

impl Source {
    fn new(document_id: Uuid, bytes: &[u8]) -> Self {
        Self {
            document_id,
            revision: hex::encode(Sha256::digest(bytes)),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Import {
    pub format: Format,
    pub source: Source,
    pub pages_done: usize,
    pub pages_selected: usize,
    pub issues: Vec<Issue>,
    pub passages: Vec<Passage>,
    /// The converter's output is for the reader, not citation payloads.
    #[serde(skip)]
    pub conversion: Option<Conversion>,
}

#[derive(Debug)]
pub struct Conversion {
    pub text: String,
    ranges: passage::Ranges,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Issue {
    TimedOut,
    ConversionNotice(String),
    NoPassagesOnPage(usize),
    MissingProvenance(String),
}

impl Import {
    /// Conversion coverage, not a claim about indexing or retrieval.
    pub fn is_complete(&self) -> bool {
        Coverage::from(self).is_complete()
    }
}

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("Docling conversion: {0}")]
    Document(#[from] docling::ConversionError),
    #[error("Document import cancelled")]
    Cancelled,
    #[error("Docling layout model missing at {0}")]
    MissingLayout(String),
    #[error("Docling conversion: {0}")]
    Conversion(#[source] PdfError),
    #[error("Docling Markdown blocks do not match source locations")]
    MarkdownMismatch,
    #[error("invalid Docling item: {0}")]
    Item(#[from] serde_json::Error),
}

impl From<PdfError> for ImportError {
    fn from(error: PdfError) -> Self {
        match error {
            PdfError::Cancelled => Self::Cancelled,
            PdfError::Layout(_) => {
                if let Some(model) = docling_pdf::model_inventory()
                    .into_iter()
                    .find(|model| model.stage == "layout" && !model.found)
                {
                    return Self::MissingLayout(model.path);
                }
                Self::Conversion(error)
            }
            _ => Self::Conversion(error),
        }
    }
}

impl Edition {
    /// Convert the staged bytes according to the stored format, even after
    /// a rename. Only PDFs need a cached layout pipeline and page progress.
    pub fn convert(
        &self,
        bytes: Vec<u8>,
        pdf: &mut Option<Box<PdfImporter>>,
        cancel: &CancelToken,
        progress: Option<PageProgressHook>,
    ) -> Result<Import, ImportError> {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        if self.format == Format::PDF {
            if pdf.is_none() {
                *pdf = Some(Box::new(PdfImporter::new()?));
            }
            return pdf.as_mut().unwrap().import(
                self.source.document_id,
                &bytes,
                cancel,
                None,
                progress,
            );
        }
        let source = Source::new(self.source.document_id, &bytes);
        let input = docling::SourceDocument::from_bytes(
            format!("document.{}", self.format.extension()),
            self.format.0,
            bytes,
        );
        let result =
            docling::DocumentConverter::with_allowed_formats([self.format.0]).convert(input)?;
        let issues = result
            .errors
            .into_iter()
            .map(|e| Issue::ConversionNotice(e.error_message))
            .chain(
                result
                    .document
                    .notices
                    .iter()
                    .filter(|n| !n.is_error())
                    .map(|n| Issue::ConversionNotice(n.message.clone())),
            )
            .collect();
        let (passages, conversion) =
            passage::unpaged(&result.document, &source, self.format, cancel)?;
        Ok(Import {
            source,
            format: self.format,
            pages_done: 0,
            pages_selected: 0,
            issues,
            passages,
            conversion: Some(conversion),
        })
    }
}

pub struct PdfImporter(Pipeline);

impl PdfImporter {
    /// Layout loads lazily. Keep the digital text layer, page layout and
    /// Docling's geometric grids; no OCR, text-only fallback or TableFormer.
    pub fn new() -> Result<Self, ImportError> {
        Ok(Self(
            Pipeline::new()?
                .skip_ocr(true)
                .geometric_tables(true)
                .heading_hierarchy(HeadingHierarchyOptions::enabled(true)),
        ))
    }

    /// Progress can arrive on Docling workers, out of page order. Cancellation
    /// stops at a page boundary; a timeout instead returns the completed pages.
    pub fn import(
        &mut self,
        document_id: Uuid,
        pdf: &[u8],
        cancel: &CancelToken,
        timeout: Option<Duration>,
        progress: Option<PageProgressHook>,
    ) -> Result<Import, ImportError> {
        if cancel.is_cancelled() {
            return Err(ImportError::Cancelled);
        }
        self.0.set_document_timeout(timeout);
        self.0.set_cancel(Some(cancel.clone()));
        self.0.set_progress(progress);
        let result = self.0.convert_outcome(pdf, None, "document");
        self.0.set_progress(None);
        self.0.set_cancel(None);
        let converted = result?;
        let source = Source::new(document_id, pdf);
        project(source, converted, cancel)
    }
}

fn project(
    source: Source,
    converted: docling_pdf::Converted,
    cancel: &CancelToken,
) -> Result<Import, ImportError> {
    let doc = converted.document;
    let mut issues = doc
        .notices
        .iter()
        .map(|notice| Issue::ConversionNotice(notice.message.clone()))
        .collect::<Vec<_>>();
    let pages = doc
        .nodes()
        .iter()
        .filter_map(|node| match node {
            docling_core::Node::PageInfo { page_no, .. } => Some(*page_no),
            _ => None,
        })
        .collect::<Vec<_>>();
    let (pages_done, pages_selected) = match converted.completion {
        Completion::Complete => (pages.len(), pages.len()),
        Completion::TimedOut {
            pages_done,
            pages_selected,
            ..
        } => {
            issues.push(Issue::TimedOut);
            (pages_done, pages_selected)
        }
    };
    let (passages, conversion) = passage::extract(&doc, &source, &mut issues, cancel)?;
    let cited = passages
        .iter()
        .flat_map(|p| p.regions.iter().map(|r| r.page_no))
        .collect::<std::collections::HashSet<_>>();
    for page in pages {
        if !cited.contains(&page) {
            issues.push(Issue::NoPassagesOnPage(page));
        }
    }
    if cancel.is_cancelled() {
        return Err(ImportError::Cancelled);
    }
    Ok(Import {
        format: Format::PDF,
        source,
        pages_done,
        pages_selected,
        issues,
        passages,
        conversion: Some(conversion),
    })
}

#[cfg(test)]
mod tests;
