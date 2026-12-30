use std::path::Path;

use docling::InputFormat;
use serde::Serialize;

/// File types accepted by the library. Persist the extension, not a detector's
/// best guess: Docling treats .txt as Markdown during automatic detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format(pub(crate) InputFormat);

impl Format {
    pub const PDF: Self = Self(InputFormat::Pdf);

    pub fn from_path(path: &Path) -> Option<Self> {
        Self::from_extension(path.extension()?.to_str()?)
    }

    pub(crate) fn from_extension(extension: &str) -> Option<Self> {
        use InputFormat::*;
        match extension.to_ascii_lowercase().as_str() {
            "txt" => Some(Self(Text)),
            id => match InputFormat::from_id(id)? {
                format @ (Pdf | Md | Epub | Docx | Odt | Rtf | Html | Csv | Xlsx) => {
                    Some(Self(format))
                }
                _ => None,
            },
        }
    }

    pub fn extension(self) -> &'static str {
        match self.0 {
            InputFormat::Text => "txt",
            format => format.as_str(),
        }
    }
}

impl Serialize for Format {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.extension())
    }
}
