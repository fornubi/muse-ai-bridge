use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use thiserror::Error;

pub const MAXIMUM_READ_CHARS: usize = 20_000;
pub const MAXIMUM_WRITE_BYTES: usize = 1_000_000;

#[derive(Debug, Error)]
#[error("{0}")]
pub struct FilesystemError(pub String);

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
pub fn clean_path(raw: &str) -> Result<String, FilesystemError> {
    if raw.contains('\0') {
        return Err(FilesystemError("invalid path".to_string()));
    }
    let normalized = raw.trim().replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(FilesystemError("'..' is not allowed in paths".to_string()));
    }
    if let Some(first) = parts.first()
        && first.contains(':')
    {
        return Err(FilesystemError(
            "absolute paths are not allowed".to_string(),
        ));
    }
    Ok(parts.join("/"))
}

#[derive(Debug, Clone)]
pub struct LocalFilesystem {
    root: PathBuf,
}

impl LocalFilesystem {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, FilesystemError> {
        let raw = root.as_ref();
        let canonical = dunce::canonicalize(raw).map_err(|_| {
            FilesystemError(format!("files root does not exist: {}", raw.display()))
        })?;
        if !canonical.is_dir() {
            return Err(FilesystemError(format!(
                "files root does not exist: {}",
                raw.display()
            )));
        }
        Ok(Self { root: canonical })
    }

    fn resolve_inside(&self, rel_raw: &str) -> Result<PathBuf, FilesystemError> {
        let rel = clean_path(rel_raw)?;
        if rel.is_empty() {
            return Ok(self.root.clone());
        }

        // Walk existing components and canonicalize the deepest existing ancestor
        // so symlinks pointing outside `self.root` are caught even for new files.
        let mut cur = self.root.clone();
        let parts: Vec<&str> = rel.split('/').collect();
        let mut index = 0;
        while index < parts.len() {
            let next = cur.join(parts[index]);
            if next.exists() || fs::symlink_metadata(&next).is_ok() {
                cur = dunce::canonicalize(&next)
                    .map_err(|_| FilesystemError("path is outside the files root".to_string()))?;
                if cur != self.root && !cur.starts_with(&self.root) {
                    return Err(FilesystemError(
                        "path is outside the files root".to_string(),
                    ));
                }
                index += 1;
            } else {
                break;
            }
        }
        for part in &parts[index..] {
            cur.push(part);
        }
        if cur != self.root && !cur.starts_with(&self.root) {
            return Err(FilesystemError(
                "path is outside the files root".to_string(),
            ));
        }
        Ok(cur)
    }

    fn require_inside(&self, rel_raw: &str) -> Result<PathBuf, FilesystemError> {
        if clean_path(rel_raw)?.is_empty() {
            return Err(FilesystemError(
                "this needs a path inside the project folder, not the folder itself".to_string(),
            ));
        }
        self.resolve_inside(rel_raw)
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirEntry>, FilesystemError> {
        let resolved_path = self.resolve_inside(path)?;
        if !resolved_path.is_dir() {
            let label = if path.is_empty() { "/" } else { path };
            return Err(FilesystemError(format!("not a folder: {label}")));
        }
        let read_dir = fs::read_dir(&resolved_path)
            .map_err(|error| FilesystemError(format!("cannot read folder: {error}")))?;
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
                .and_then(|modified_time| modified_time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs_f64())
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

    pub fn read(&self, path: &str) -> Result<(String, usize), FilesystemError> {
        let resolved_path = self.require_inside(path)?;
        if !resolved_path.exists() {
            return Err(FilesystemError(format!("not found: {path}")));
        }
        if resolved_path.is_dir() {
            return Err(FilesystemError(format!("{path} is a folder; use list")));
        }
        let data = fs::read(&resolved_path)
            .map_err(|error| FilesystemError(format!("cannot read {path}: {error}")))?;
        let length = data.len();
        let text = String::from_utf8(data)
            .map_err(|_| FilesystemError(format!("{path} is binary and cannot be shown")))?;
        Ok((text, length))
    }

    pub fn write(&self, path: &str, content: &str) -> Result<usize, FilesystemError> {
        let resolved_path = self.require_inside(path)?;
        let data = content.as_bytes();
        if data.len() > MAXIMUM_WRITE_BYTES {
            return Err(FilesystemError(format!(
                "content too large ({} bytes, max {MAXIMUM_WRITE_BYTES})",
                data.len()
            )));
        }
        if resolved_path.is_dir() {
            return Err(FilesystemError(format!("{path} is a folder")));
        }
        if let Some(parent) = resolved_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| FilesystemError(format!("cannot create parent dir: {error}")))?;
        }
        fs::write(&resolved_path, data)
            .map_err(|error| FilesystemError(format!("cannot write {path}: {error}")))?;
        Ok(data.len())
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FilesystemError> {
        let resolved_path = self.resolve_inside(path)?;
        fs::create_dir_all(&resolved_path)
            .map_err(|error| FilesystemError(format!("cannot create folder {path}: {error}")))
    }

    pub fn move_path(&self, source: &str, destination: &str) -> Result<(), FilesystemError> {
        let source_path = self.require_inside(source)?;
        let destination_path = self.require_inside(destination)?;
        if !source_path.exists() {
            return Err(FilesystemError(format!("not found: {source}")));
        }
        if destination_path.exists() {
            return Err(FilesystemError(format!(
                "destination already exists: {destination}"
            )));
        }
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| FilesystemError(format!("cannot create parent dir: {error}")))?;
        }
        if fs::rename(&source_path, &destination_path).is_err() {
            if source_path.is_dir() {
                copy_dir_all(&source_path, &destination_path)?;
                fs::remove_dir_all(&source_path)
                    .map_err(|error| FilesystemError(format!("cannot remove {source}: {error}")))?;
            } else {
                fs::copy(&source_path, &destination_path)
                    .map_err(|error| FilesystemError(format!("cannot copy {source}: {error}")))?;
                fs::remove_file(&source_path)
                    .map_err(|error| FilesystemError(format!("cannot remove {source}: {error}")))?;
            }
        }
        Ok(())
    }

    pub fn copy(&self, source: &str, destination: &str) -> Result<(), FilesystemError> {
        let source_path = self.require_inside(source)?;
        let destination_path = self.require_inside(destination)?;
        if !source_path.exists() {
            return Err(FilesystemError(format!("not found: {source}")));
        }
        if destination_path.exists() {
            return Err(FilesystemError(format!(
                "destination already exists: {destination}"
            )));
        }
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| FilesystemError(format!("cannot create parent dir: {error}")))?;
        }
        if source_path.is_dir() {
            copy_dir_all(&source_path, &destination_path)?;
        } else {
            fs::copy(&source_path, &destination_path)
                .map_err(|error| FilesystemError(format!("cannot copy {source}: {error}")))?;
        }
        Ok(())
    }

    pub fn delete(&self, path: &str) -> Result<(), FilesystemError> {
        let resolved_path = self.require_inside(path)?;
        let meta = fs::symlink_metadata(&resolved_path)
            .map_err(|_| FilesystemError(format!("not found: {path}")))?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(&resolved_path)
                .map_err(|error| FilesystemError(format!("cannot delete {path}: {error}")))?;
        } else {
            fs::remove_file(&resolved_path)
                .map_err(|error| FilesystemError(format!("cannot delete {path}: {error}")))?;
        }
        Ok(())
    }
}

fn copy_dir_all(source: &Path, destination: &Path) -> Result<(), FilesystemError> {
    fs::create_dir_all(destination).map_err(|error| {
        FilesystemError(format!(
            "cannot create dir {}: {error}",
            destination.display()
        ))
    })?;
    for entry in fs::read_dir(source)
        .map_err(|error| FilesystemError(format!("cannot read dir: {error}")))?
    {
        let entry =
            entry.map_err(|error| FilesystemError(format!("cannot read dir entry: {error}")))?;
        let ty = entry
            .file_type()
            .map_err(|error| FilesystemError(format!("cannot read file type: {error}")))?;
        let target = destination.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)
                .map_err(|error| FilesystemError(format!("cannot copy file: {error}")))?;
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
        let directory = tempdir().unwrap();
        let filesystem = LocalFilesystem::new(directory.path()).unwrap();

        filesystem.mkdir("sub").unwrap();
        let written = filesystem.write("sub/hello.txt", "world").unwrap();
        assert_eq!(written, 5);

        let (text, size) = filesystem.read("sub/hello.txt").unwrap();
        assert_eq!(text, "world");
        assert_eq!(size, 5);

        filesystem.copy("sub/hello.txt", "sub/hello2.txt").unwrap();
        filesystem
            .move_path("sub/hello2.txt", "sub/hello3.txt")
            .unwrap();
        let entries = filesystem.list("sub").unwrap();
        assert_eq!(entries.len(), 2);

        filesystem.delete("sub/hello3.txt").unwrap();
        assert!(filesystem.read("sub/hello3.txt").is_err());
    }
}
