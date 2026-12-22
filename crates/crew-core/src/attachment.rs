//! Files sent with a message. crewd keeps its own copy of each.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ids::AttachmentId;

pub const MAX_FILES: usize = 10;
pub const MAX_BYTES: u64 = 25_000_000;
/// No image over this is decoded.
pub const MAX_PIXELS: u64 = 50_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Pdf,
    Document,
    Text,
    #[serde(other)]
    Other,
}

impl AttachmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Document => "document",
            Self::Text => "text",
            Self::Other => "other",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "image" => Self::Image,
            "pdf" => Self::Pdf,
            "document" => Self::Document,
            "text" => Self::Text,
            _ => Self::Other,
        }
    }

    /// From the name's extension only.
    pub fn of(name: &str) -> Self {
        let ext = Path::new(name)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "heif" | "tif" | "tiff" | "bmp" => {
                Self::Image
            }
            "pdf" => Self::Pdf,
            "docx" | "doc" | "rtf" | "odt" | "pages" | "pptx" | "ppt" | "key" | "xlsx" | "xls"
            | "numbers" => Self::Document,
            "txt" | "md" | "markdown" | "log" | "csv" | "tsv" | "json" | "jsonl" | "yaml"
            | "yml" | "toml" | "xml" | "svg" | "html" | "css" | "scss" | "js" | "jsx" | "mjs"
            | "ts" | "tsx" | "vue" | "svelte" | "rs" | "py" | "rb" | "go" | "java" | "kt"
            | "swift" | "c" | "h" | "cc" | "cpp" | "hpp" | "m" | "mm" | "cs" | "php" | "sh"
            | "zsh" | "bash" | "sql" | "ini" | "conf" | "env" | "diff" | "patch" | "lock" => {
                Self::Text
            }
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: AttachmentId,
    pub name: String,
    pub size: u64,
    pub kind: AttachmentKind,
    /// crewd's copy.
    pub path: PathBuf,
}

/// As Finder counts: 1 KB is 1,000 bytes.
pub fn size_text(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..999_500 => format!("{} KB", (bytes + 500) / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_come_from_the_extension() {
        for (name, kind) in [
            ("Shot.PNG", AttachmentKind::Image),
            ("spec.pdf", AttachmentKind::Pdf),
            ("Brief.docx", AttachmentKind::Document),
            ("notes.md", AttachmentKind::Text),
            ("dump.bin", AttachmentKind::Other),
            ("Makefile", AttachmentKind::Other),
        ] {
            assert_eq!(AttachmentKind::of(name), kind, "{name}");
            assert_eq!(AttachmentKind::parse(kind.as_str()), kind);
        }
    }

    #[test]
    fn sizes_read_like_finder() {
        for (bytes, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (214_300, "214 KB"),
            (999_499, "999 KB"),
            (999_500, "1.0 MB"),
            (1_240_000, "1.2 MB"),
            (MAX_BYTES, "25.0 MB"),
        ] {
            assert_eq!(size_text(bytes), text);
        }
    }
}
