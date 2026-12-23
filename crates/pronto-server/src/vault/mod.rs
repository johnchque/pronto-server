//! The Markdown vault format (the vault format in docs/ARCHITECTURE.md): parse and write files,
//! scan a folder, name files. Used only by `pronto import` / `pronto export`;
//! the server itself keeps no files.

pub mod document;
pub mod fs;
pub mod log;
pub mod scan;
pub mod title;

pub use document::{Document, KNOWN_PROPERTIES, PROJECT_FILE};
pub use scan::{ScanReport, ScannedFile, scan};
