//! Safe file operations on the vault.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::title::numbered;

/// Write `contents` to `path` so that readers (and crashes) only ever see the
/// old file or the complete new one: write a hidden temp file in the same
/// folder, flush it to disk, then rename it over the target.
///
/// The temp file starts with `.`, so vault scans ignore it.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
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
///
/// Comparison is case-insensitive, because macOS and Windows file systems
/// usually are and the vault must survive being copied there.
pub fn free_path(dir: &Path, stem: &str) -> io::Result<PathBuf> {
    let existing: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    (1..)
        .map(|n| format!("{}.md", numbered(stem, n)))
        .find(|candidate| !existing.contains(&candidate.to_lowercase()))
        .map(|name| dir.join(name))
        .ok_or_else(|| io::Error::other("no free file name"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Missing folders are fine: they'll be created on write.
        assert_eq!(free_path(&dir.path().join("nope"), "A").unwrap(), dir.path().join("nope/A.md"));
    }
}
