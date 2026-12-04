//! The Pronto vault format.
//!
//! A vault is a folder of Markdown files with YAML frontmatter. It is the
//! source of truth for all content; see `docs/VAULT_FORMAT.md` for the spec.
//!
//! This crate knows how to:
//! - parse and write a single file ([`Document`]),
//! - turn titles into file names and back ([`title`]),
//! - write files safely ([`fs::write_atomic`]),
//! - walk a vault and resolve spaces and projects ([`scan`]).
//!
//! It has no knowledge of users, HTTP or databases.

pub mod document;
pub mod duration;
pub mod fs;
pub mod scan;
pub mod title;
pub mod when;

pub use document::{
    Document, KNOWN_PROPERTIES, Kind, PROJECT_FILE, ParseError, Parsed, Priority, Status, Warning, set_id,
};
pub use scan::{ScanReport, ScannedFile, scan};
pub use when::When;
