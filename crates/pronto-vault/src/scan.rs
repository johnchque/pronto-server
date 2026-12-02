//! Walk a vault and resolve which space and project each file belongs to.
//!
//! Scanning never modifies files. Problems are collected in the report rather
//! than aborting, so one broken file can't hide the rest of the vault.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::{Document, Kind, Warning};

#[derive(Debug, Clone)]
pub struct ScannedFile {
    /// Relative to the vault root, e.g. `john/Work/Fix login bug.md`.
    pub path: PathBuf,
    /// The top-level folder the file lives in.
    pub space: String,
    /// The folder of the project this item belongs to, relative to the vault
    /// root. For a project file, this is its *parent* project (nesting).
    pub project_dir: Option<PathBuf>,
    pub title: String,
    /// See [`crate::fs::etag`].
    pub etag: String,
    pub document: Document,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub spaces: Vec<String>,
    pub files: Vec<ScannedFile>,
    /// Files that were skipped. They are left untouched on disk.
    pub errors: Vec<ScanError>,
    /// Ids used by more than one file (typically a file copied by hand).
    pub duplicate_ids: BTreeMap<Uuid, Vec<PathBuf>>,
}

impl ScannedFile {
    /// For project files: the project's own folder.
    pub fn own_project_dir(&self) -> Option<&Path> {
        (self.document.kind == Kind::Project).then(|| self.path.parent()).flatten()
    }
}

pub fn scan(root: &Path) -> io::Result<ScanReport> {
    let mut report = ScanReport::default();
    let mut found: Vec<Found> = Vec::new();

    for entry in sorted_entries(root)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if name.starts_with('.') || kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            report.spaces.push(name.clone());
            walk(root, Path::new(&name), &mut found, &mut report.errors)?;
        } else if is_markdown(&name) {
            report.errors.push(ScanError {
                path: PathBuf::from(&name),
                message: "file is outside any space; move it into a space folder".into(),
            });
        }
    }

    // A folder is a project folder when it holds a `type: project` file.
    let mut project_dirs: HashMap<PathBuf, PathBuf> = HashMap::new();
    found.retain(|Found { path, document: doc, .. }| {
        if doc.kind != Kind::Project {
            return true;
        }
        let dir = path.parent().expect("files are inside a space").to_path_buf();
        let message = if dir.components().count() == 1 {
            "a space folder can't be a project; move this file into a subfolder".to_owned()
        } else if let Some(first) = project_dirs.get(&dir) {
            format!("folder already has a project file ({}); only one is allowed", first.display())
        } else {
            project_dirs.insert(dir, path.clone());
            return true;
        };
        report.errors.push(ScanError { path: path.clone(), message });
        false
    });

    let mut by_id: HashMap<Uuid, Vec<PathBuf>> = HashMap::new();
    for Found { path, title, etag, document, warnings } in found {
        let start = if document.kind == Kind::Project { path.parent().and_then(Path::parent) } else { path.parent() };
        let project_dir = start
            .into_iter()
            .flat_map(Path::ancestors)
            .find(|dir| project_dirs.contains_key(*dir))
            .map(Path::to_path_buf);
        if let Some(id) = document.id {
            by_id.entry(id).or_default().push(path.clone());
        }
        let space = first_component(&path);
        report.files.push(ScannedFile { path, space, project_dir, title, etag, document, warnings });
    }
    report.duplicate_ids = by_id.into_iter().filter(|(_, paths)| paths.len() > 1).collect();
    Ok(report)
}

/// A parsed file, before spaces and projects are resolved.
struct Found {
    path: PathBuf,
    title: String,
    etag: String,
    document: Document,
    warnings: Vec<Warning>,
}

fn walk(root: &Path, rel_dir: &Path, found: &mut Vec<Found>, errors: &mut Vec<ScanError>) -> io::Result<()> {
    for entry in sorted_entries(&root.join(rel_dir))? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        // Hidden entries (.obsidian, .git, .trash, our temp files) and
        // symlinks (could escape the vault) are never read.
        if name.starts_with('.') || kind.is_symlink() {
            continue;
        }
        let rel = rel_dir.join(&name);
        if kind.is_dir() {
            walk(root, &rel, found, errors)?;
            continue;
        }
        if !is_markdown(&name) {
            continue;
        }
        let text = match fs::read_to_string(root.join(&rel)) {
            Ok(text) => text,
            Err(e) => {
                errors.push(ScanError { path: rel, message: format!("can't read file: {e}") });
                continue;
            }
        };
        match Document::parse(&text) {
            Ok(parsed) => {
                // A project without a `title` is named after its folder.
                let fallback = if parsed.document.kind == Kind::Project {
                    rel_dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
                } else {
                    name[..name.len() - 3].to_owned()
                };
                let title = parsed.document.title(&fallback).to_owned();
                let etag = crate::fs::etag(&name, text.as_bytes());
                found.push(Found { path: rel, title, etag, document: parsed.document, warnings: parsed.warnings });
            }
            Err(e) => errors.push(ScanError { path: rel, message: e.to_string() }),
        }
    }
    Ok(())
}

fn sorted_entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    Ok(entries)
}

fn is_markdown(name: &str) -> bool {
    name.len() > 3 && name[name.len() - 3..].eq_ignore_ascii_case(".md")
}

fn first_component(path: &Path) -> String {
    path.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn file<'a>(report: &'a ScanReport, rel: &str) -> &'a ScannedFile {
        report.files.iter().find(|f| f.path == Path::new(rel)).unwrap_or_else(|| panic!("{rel} not scanned"))
    }

    #[test]
    fn resolves_spaces_and_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "john/Inbox/Call dentist.md", "---\ntype: task\n---\n");
        write(root, "john/work/_project.md", "---\ntype: project\ntitle: Work\n---\nOverview");
        write(root, "john/work/Fix login bug.md", "---\ntype: task\n---\n");
        write(root, "john/work/Docs/Architecture.md", "# Architecture\n");
        // Hand-made project without a title: named after its folder.
        write(root, "john/work/Website/_project.md", "---\ntype: project\n---\n");
        write(root, "john/work/Website/Launch.md", "---\ntype: event\nstart: 2027-01-10\n---\n");
        // Folder-note style (`Home/Home.md`) works too.
        write(root, "shared/Home/Home.md", "---\ntype: project\n---\n");
        write(root, "shared/Home/Q1 plan.md", "---\ntitle: \"Q1: plan\"\n---\n");
        write(root, "john/.obsidian/workspace.md", "ignored");
        write(root, "john/work/diagram.png", "not markdown");
        write(root, "stray.md", "at the root");

        let report = scan(root).unwrap();
        assert_eq!(report.spaces, vec!["john", "shared"]);
        assert_eq!(report.files.len(), 8);

        assert_eq!(file(&report, "john/Inbox/Call dentist.md").project_dir, None);
        let work_file = file(&report, "john/work/_project.md");
        assert_eq!((work_file.project_dir.as_ref(), work_file.title.as_str()), (None, "Work"));
        let work = Some(PathBuf::from("john/work"));
        assert_eq!(file(&report, "john/work/Fix login bug.md").project_dir, work);
        assert_eq!(file(&report, "john/work/Docs/Architecture.md").project_dir, work);
        let website = file(&report, "john/work/Website/_project.md");
        assert_eq!(website.project_dir, work, "nested project's parent");
        assert_eq!(website.title, "Website");
        assert_eq!(file(&report, "john/work/Website/Launch.md").project_dir, Some(PathBuf::from("john/work/Website")));
        assert_eq!(file(&report, "shared/Home/Home.md").title, "Home");
        let q1 = file(&report, "shared/Home/Q1 plan.md");
        assert_eq!((q1.space.as_str(), q1.title.as_str()), ("shared", "Q1: plan"));

        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].path, Path::new("stray.md"));
    }

    #[test]
    fn reports_bad_files_without_failing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "john/Broken.md", "---\nkey: [unclosed\n---\n");
        write(root, "john/Me.md", "---\ntype: project\n---\n");
        write(root, "john/P/A.md", "---\ntype: project\n---\n");
        write(root, "john/P/B.md", "---\ntype: project\n---\n");
        write(root, "john/P/Task.md", "---\ntype: task\n---\n");

        let report = scan(root).unwrap();
        let errored: Vec<_> = report.errors.iter().map(|e| e.path.to_str().unwrap()).collect();
        assert_eq!(errored, vec!["john/Broken.md", "john/Me.md", "john/P/B.md"]);
        assert_eq!(file(&report, "john/P/Task.md").project_dir, Some(PathBuf::from("john/P")));
    }

    #[test]
    fn detects_duplicate_ids() {
        let dir = tempfile::tempdir().unwrap();
        let id = "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d";
        write(dir.path(), "john/A.md", &format!("---\nid: {id}\n---\n"));
        write(dir.path(), "john/A copy.md", &format!("---\nid: {id}\n---\n"));
        let report = scan(dir.path()).unwrap();
        assert_eq!(report.duplicate_ids[&id.parse().unwrap()].len(), 2);
    }
}
