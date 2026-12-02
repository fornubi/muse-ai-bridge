use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use thiserror::Error;

pub const MAX_READ_CHARS: usize = 20_000;
pub const MAX_WRITE_BYTES: usize = 1_000_000;

#[derive(Debug, Error)]
#[error("{0}")]
pub struct FsError(pub String);

#[derive(Debug, Clone, Serialize)]
pub struct DirEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub size: u64,
    pub mtime: f64,
}

/// Normalize a root-relative path. `""` means the root itself.
/// Rejects absolute paths, drive letters, `..`, and NUL bytes.
pub fn clean_path(raw: &str) -> Result<String, FsError> {
    if raw.contains('\0') {
        return Err(FsError("invalid path".to_string()));
    }
    let normalized = raw.trim().replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(FsError("'..' is not allowed in paths".to_string()));
    }
    if let Some(first) = parts.first()
        && first.contains(':')
    {
        return Err(FsError("absolute paths are not allowed".to_string()));
    }
    Ok(parts.join("/"))
}

#[derive(Debug, Clone)]
pub struct LocalFS {
    root: PathBuf,
}

impl LocalFS {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, FsError> {
        let raw = root.as_ref();
        let canonical = dunce::canonicalize(raw)
            .map_err(|_| FsError(format!("files root does not exist: {}", raw.display())))?;
        if !canonical.is_dir() {
            return Err(FsError(format!(
                "files root does not exist: {}",
                raw.display()
            )));
        }
        Ok(Self { root: canonical })
    }

    fn resolve_inside(&self, rel_raw: &str) -> Result<PathBuf, FsError> {
        let rel = clean_path(rel_raw)?;
        if rel.is_empty() {
            return Ok(self.root.clone());
        }

        // Walk existing components and canonicalize the deepest existing ancestor
        // so symlinks pointing outside `self.root` are caught even for new files.
        let mut cur = self.root.clone();
        let parts: Vec<&str> = rel.split('/').collect();
        let mut idx = 0;
        while idx < parts.len() {
            let next = cur.join(parts[idx]);
            if next.exists() || fs::symlink_metadata(&next).is_ok() {
                cur = dunce::canonicalize(&next)
                    .map_err(|_| FsError("path is outside the files root".to_string()))?;
                if cur != self.root && !cur.starts_with(&self.root) {
                    return Err(FsError("path is outside the files root".to_string()));
                }
                idx += 1;
            } else {
                break;
            }
        }
        for part in &parts[idx..] {
            cur.push(part);
        }
        if cur != self.root && !cur.starts_with(&self.root) {
            return Err(FsError("path is outside the files root".to_string()));
        }
        Ok(cur)
    }

    fn require_inside(&self, rel_raw: &str) -> Result<PathBuf, FsError> {
        if clean_path(rel_raw)?.is_empty() {
            return Err(FsError(
                "this needs a path inside the project folder, not the folder itself".to_string(),
            ));
        }
        self.resolve_inside(rel_raw)
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let p = self.resolve_inside(path)?;
        if !p.is_dir() {
            let label = if path.is_empty() { "/" } else { path };
            return Err(FsError(format!("not a folder: {label}")));
        }
        let read_dir = fs::read_dir(&p).map_err(|e| FsError(format!("cannot read folder: {e}")))?;
        let mut entries = Vec::new();
        for item in read_dir {
            let Ok(entry) = item else { continue };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let is_dir = meta.is_dir();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            entries.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                kind: if is_dir { "dir" } else { "file" }.to_string(),
                size: meta.len(),
                mtime,
            });
        }
        entries.sort_by(|a, b| {
            let a_is_file = a.kind != "dir";
            let b_is_file = b.kind != "dir";
            a_is_file
                .cmp(&b_is_file)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    pub fn read(&self, path: &str) -> Result<(String, usize), FsError> {
        let p = self.require_inside(path)?;
        if !p.exists() {
            return Err(FsError(format!("not found: {path}")));
        }
        if p.is_dir() {
            return Err(FsError(format!("{path} is a folder; use list")));
        }
        let data = fs::read(&p).map_err(|e| FsError(format!("cannot read {path}: {e}")))?;
        let len = data.len();
        let text = String::from_utf8(data)
            .map_err(|_| FsError(format!("{path} is binary and cannot be shown")))?;
        Ok((text, len))
    }

    pub fn write(&self, path: &str, content: &str) -> Result<usize, FsError> {
        let p = self.require_inside(path)?;
        let data = content.as_bytes();
        if data.len() > MAX_WRITE_BYTES {
            return Err(FsError(format!(
                "content too large ({} bytes, max {MAX_WRITE_BYTES})",
                data.len()
            )));
        }
        if p.is_dir() {
            return Err(FsError(format!("{path} is a folder")));
        }
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| FsError(format!("cannot create parent dir: {e}")))?;
        }
        fs::write(&p, data).map_err(|e| FsError(format!("cannot write {path}: {e}")))?;
        Ok(data.len())
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FsError> {
        let p = self.resolve_inside(path)?;
        fs::create_dir_all(&p).map_err(|e| FsError(format!("cannot create folder {path}: {e}")))
    }

    pub fn move_path(&self, src: &str, dst: &str) -> Result<(), FsError> {
        let s = self.require_inside(src)?;
        let d = self.require_inside(dst)?;
        if !s.exists() {
            return Err(FsError(format!("not found: {src}")));
        }
        if d.exists() {
            return Err(FsError(format!("destination already exists: {dst}")));
        }
        if let Some(parent) = d.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| FsError(format!("cannot create parent dir: {e}")))?;
        }
        if fs::rename(&s, &d).is_err() {
            if s.is_dir() {
                copy_dir_all(&s, &d)?;
                fs::remove_dir_all(&s).map_err(|e| FsError(format!("cannot remove {src}: {e}")))?;
            } else {
                fs::copy(&s, &d).map_err(|e| FsError(format!("cannot copy {src}: {e}")))?;
                fs::remove_file(&s).map_err(|e| FsError(format!("cannot remove {src}: {e}")))?;
            }
        }
        Ok(())
    }

    pub fn copy(&self, src: &str, dst: &str) -> Result<(), FsError> {
        let s = self.require_inside(src)?;
        let d = self.require_inside(dst)?;
        if !s.exists() {
            return Err(FsError(format!("not found: {src}")));
        }
        if d.exists() {
            return Err(FsError(format!("destination already exists: {dst}")));
        }
        if let Some(parent) = d.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| FsError(format!("cannot create parent dir: {e}")))?;
        }
        if s.is_dir() {
            copy_dir_all(&s, &d)?;
        } else {
            fs::copy(&s, &d).map_err(|e| FsError(format!("cannot copy {src}: {e}")))?;
        }
        Ok(())
    }

    pub fn delete(&self, path: &str) -> Result<(), FsError> {
        let p = self.require_inside(path)?;
        let meta = fs::symlink_metadata(&p).map_err(|_| FsError(format!("not found: {path}")))?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(&p).map_err(|e| FsError(format!("cannot delete {path}: {e}")))?;
        } else {
            fs::remove_file(&p).map_err(|e| FsError(format!("cannot delete {path}: {e}")))?;
        }
        Ok(())
    }
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), FsError> {
    fs::create_dir_all(dst)
        .map_err(|e| FsError(format!("cannot create dir {}: {e}", dst.display())))?;
    for entry in fs::read_dir(src).map_err(|e| FsError(format!("cannot read dir: {e}")))? {
        let entry = entry.map_err(|e| FsError(format!("cannot read dir entry: {e}")))?;
        let ty = entry
            .file_type()
            .map_err(|e| FsError(format!("cannot read file type: {e}")))?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)
                .map_err(|e| FsError(format!("cannot copy file: {e}")))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn clean_path_rejects_traversal_and_absolute() {
        assert_eq!(clean_path("a\\b/./c").unwrap(), "a/b/c");
        assert_eq!(clean_path("").unwrap(), "");
        assert!(clean_path("../secret").is_err());
        assert!(clean_path("a/../b").is_err());
        assert!(clean_path("C:\\Windows").is_err());
        assert!(clean_path("a\0b").is_err());
    }

    #[test]
    fn localfs_crud_roundtrip() {
        let dir = tempdir().unwrap();
        let fs = LocalFS::new(dir.path()).unwrap();

        fs.mkdir("sub").unwrap();
        let written = fs.write("sub/hello.txt", "world").unwrap();
        assert_eq!(written, 5);

        let (text, size) = fs.read("sub/hello.txt").unwrap();
        assert_eq!(text, "world");
        assert_eq!(size, 5);

        fs.copy("sub/hello.txt", "sub/hello2.txt").unwrap();
        fs.move_path("sub/hello2.txt", "sub/hello3.txt").unwrap();
        let entries = fs.list("sub").unwrap();
        assert_eq!(entries.len(), 2);

        fs.delete("sub/hello3.txt").unwrap();
        assert!(fs.read("sub/hello3.txt").is_err());
    }
}
