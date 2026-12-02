use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::config::{DEFAULT_FOLDER, DEFAULT_PROJECT};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: String,
    #[serde(flatten)]
    pub entry: ProjectEntry,
}

pub struct ProjectStore {
    path: PathBuf,
    data: Mutex<BTreeMap<String, ProjectEntry>>,
}

fn now_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

impl ProjectStore {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let data = match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<BTreeMap<String, ProjectEntry>>(&raw)
                .map_err(|e| format!("Cannot read {}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
        })
    }

    fn save_locked(&self, map: &BTreeMap<String, ProjectEntry>) -> Result<(), String> {
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("projects.json");
        let tmp = self.path.with_file_name(format!("{file_name}.tmp"));
        let mut json =
            serde_json::to_string_pretty(map).map_err(|e| format!("Serialize error: {e}"))?;
        json.push('\n');
        fs::write(&tmp, json).map_err(|e| format!("Write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .map_err(|e| format!("Rename to {}: {e}", self.path.display()))?;
        Ok(())
    }

    pub fn get(&self, pid: &str) -> Option<ProjectEntry> {
        self.data.lock().unwrap().get(pid).cloned()
    }

    pub fn set_url(&self, pid: &str, url: &str) {
        let mut guard = self.data.lock().unwrap();
        let entry = guard.entry(pid.to_string()).or_default();
        entry.url = Some(url.to_string());
        entry.updated = Some(now_timestamp());
        let _ = self.save_locked(&guard);
    }

    pub fn touch(&self, pid: &str) {
        let mut guard = self.data.lock().unwrap();
        if !guard.contains_key(pid) {
            guard.insert(
                pid.to_string(),
                ProjectEntry {
                    updated: Some(now_timestamp()),
                    ..Default::default()
                },
            );
            let _ = self.save_locked(&guard);
        }
    }

    pub fn set_folder(&self, pid: &str, folder: &str) {
        let mut guard = self.data.lock().unwrap();
        let entry = guard.entry(pid.to_string()).or_default();
        entry.folder = Some(folder.to_string());
        entry.updated = Some(now_timestamp());
        let _ = self.save_locked(&guard);
    }

    pub fn folder_for(&self, pid: &str) -> String {
        if let Some(entry) = self.get(pid)
            && let Some(folder) = entry.folder
        {
            return folder;
        }
        if pid == DEFAULT_PROJECT {
            DEFAULT_FOLDER.to_string()
        } else {
            pid.to_string()
        }
    }

    pub fn delete(&self, pid: &str) -> bool {
        let mut guard = self.data.lock().unwrap();
        if guard.remove(pid).is_none() {
            return false;
        }
        let _ = self.save_locked(&guard);
        true
    }

    pub fn all(&self) -> Vec<ProjectRecord> {
        self.data
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| ProjectRecord {
                id: k.clone(),
                entry: v.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn project_store_crud_and_folder_for() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let store = ProjectStore::load(&path).unwrap();

        assert_eq!(store.folder_for("default"), "General");
        assert_eq!(store.folder_for("pong"), "pong");

        store.touch("pong");
        store.set_folder("pong", "Others/Pong");
        store.set_url("pong", "https://muse.ai/thread/123");

        let reloaded = ProjectStore::load(&path).unwrap();
        assert_eq!(reloaded.folder_for("pong"), "Others/Pong");
        assert_eq!(
            reloaded.get("pong").unwrap().url.as_deref(),
            Some("https://muse.ai/thread/123")
        );
        assert!(reloaded.delete("pong"));
        assert!(!reloaded.delete("pong"));
    }
}
