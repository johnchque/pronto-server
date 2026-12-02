//! Safe file operations on the vault.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::title::numbered;

/// A short fingerprint of a file's name and content, used as the item's
/// HTTP `ETag`. It changes when the file is edited (by anyone) or renamed,
/// not when a parent folder moves.
pub fn etag(file_name: &str, content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(file_name.as_bytes());
    hasher.update([0]);
    hasher.update(content);
    hasher.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Write `contents` to `path` so that readers (and crashes) only ever see the
/// old file or the complete new one: write a hidden temp file in the same
/// folder, flush it to disk, then rename it over the target.
///
/// The temp file starts with `.`, so vault scans ignore it.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;

    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(".{}.{}-{nanos}.tmp", name.to_string_lossy(), std::process::id()));

    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Make the rename itself durable (no-op where directories can't be synced).
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// A path for a new `.md` file named after `stem` in `dir` that doesn't exist
/// yet: `Stem.md`, else `Stem (2).md`, `Stem (3).md`, …
pub fn free_path(dir: &Path, stem: &str) -> io::Result<PathBuf> {
    free_name(dir, stem, ".md", None)
}

/// Like [`free_path`] for any extension (`""` for folders). `current` is the
/// entry being renamed, if any: it doesn't count as taken, so renaming
/// `plan.md` to `Plan.md` doesn't become `Plan (2).md`.
///
/// Comparison is case-insensitive, because macOS and Windows file systems
/// usually are and the vault must survive being copied there.
pub fn free_name(dir: &Path, stem: &str, ext: &str, current: Option<&Path>) -> io::Result<PathBuf> {
    let existing = entry_names(dir, current)?;
    (1..)
        .map(|n| format!("{}{ext}", numbered(stem, n)))
        .find(|candidate| !existing.contains(&candidate.to_lowercase()))
        .map(|name| dir.join(name))
        .ok_or_else(|| io::Error::other("no free file name"))
}

/// A folder path in `dir` for `slug` that doesn't exist yet: `slug`, else
/// `slug-2`, `slug-3`, … (case-insensitive, like [`free_name`]).
pub fn free_dir(dir: &Path, slug: &str) -> io::Result<PathBuf> {
    let existing = entry_names(dir, None)?;
    (1..)
        .map(|n| if n == 1 { slug.to_owned() } else { format!("{slug}-{n}") })
        .find(|candidate| !existing.contains(&candidate.to_lowercase()))
        .map(|name| dir.join(name))
        .ok_or_else(|| io::Error::other("no free folder name"))
}

/// Lowercased names of the entries in `dir`, except `current`'s.
fn entry_names(dir: &Path, current: Option<&Path>) -> io::Result<Vec<String>> {
    let current = current.and_then(Path::file_name).map(|n| n.to_string_lossy().to_lowercase());
    match fs::read_dir(dir) {
        Ok(entries) => Ok(entries
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .filter(|name| Some(name) != current.as_ref())
            .collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Move a file or folder into `trash_dir` (created if needed), renaming it if
/// the name is taken there. Returns the new path.
pub fn move_to_trash(path: &Path, trash_dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(trash_dir)?;
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if path.is_file() && !stem.is_empty() => (stem.to_owned(), format!(".{ext}")),
        _ => (name.into_owned(), String::new()),
    };
    let dest = free_name(trash_dir, &stem, &ext, None)?;
    fs::rename(path, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags_follow_name_and_content() {
        let a = etag("Plan.md", b"hello");
        assert_eq!(a.len(), 16);
        assert_eq!(a, etag("Plan.md", b"hello"));
        assert_ne!(a, etag("Plan.md", b"hello!"));
        assert_ne!(a, etag("Plan 2.md", b"hello"));
    }

    #[test]
    fn free_dirs_use_slug_numbering() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_dir(dir.path(), "work").unwrap(), dir.path().join("work"));
        fs::create_dir(dir.path().join("Work")).unwrap();
        fs::create_dir(dir.path().join("work-2")).unwrap();
        assert_eq!(free_dir(dir.path(), "work").unwrap(), dir.path().join("work-3"));
    }

    #[test]
    fn trash_keeps_both_on_name_clash() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join(".trash");
        for _ in 0..2 {
            fs::write(dir.path().join("Plan.md"), "x").unwrap();
            move_to_trash(&dir.path().join("Plan.md"), &trash).unwrap();
        }
        fs::create_dir(dir.path().join("Work")).unwrap();
        move_to_trash(&dir.path().join("Work"), &trash).unwrap();
        let mut names: Vec<_> = fs::read_dir(&trash).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec!["Plan (2).md", "Plan.md", "Work"]);
    }

    #[test]
    fn writes_and_overwrites_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/Note.md");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        let names: Vec<_> = fs::read_dir(dir.path().join("sub")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec!["Note.md"]);
    }

    #[test]
    fn finds_free_names() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_path(dir.path(), "Plan").unwrap(), dir.path().join("Plan.md"));
        fs::write(dir.path().join("plan.md"), "").unwrap();
        fs::write(dir.path().join("Plan (2).md"), "").unwrap();
        assert_eq!(free_path(dir.path(), "Plan").unwrap(), dir.path().join("Plan (3).md"));
        // Renaming an entry to (a case variant of) its own name is not a clash.
        let current = dir.path().join("plan.md");
        assert_eq!(free_name(dir.path(), "Plan", ".md", Some(&current)).unwrap(), dir.path().join("Plan.md"));
        // Missing folders are fine: they'll be created on write.
        assert_eq!(free_path(&dir.path().join("nope"), "A").unwrap(), dir.path().join("nope/A.md"));
    }
}
