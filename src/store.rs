use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{DEFAULT_FOLDER, DEFAULT_PROJECT};
use crate::db::Database;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    /// muse.ai account that owns the thread URL. None for rows written
    /// before the column existed; those count as the default account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: String,
    #[serde(flatten)]
    pub entry: ProjectEntry,
}

/// Project registry, persisted in the `projects` table of `bridge.db`
/// (see `crate::db`). The public API is unchanged from the old
/// `projects.json` store; only the constructor changed.
pub struct ProjectStore {
    database: Arc<Database>,
}

impl ProjectStore {
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }

    pub fn get(&self, project_id: &str) -> Option<ProjectEntry> {
        self.database.project_get(project_id)
    }

    /// Record a thread URL; the owner becomes the account that set it.
    pub fn set_url(&self, project_id: &str, url: &str, account_id: &str) {
        let _ = self.database.project_set_url(project_id, url, account_id);
    }

    /// Create the row if missing, owned by the given account. An existing
    /// row keeps its owner: a touch never moves a project between accounts.
    pub fn touch(&self, project_id: &str, account_id: &str) {
        let _ = self.database.project_touch(project_id, account_id);
    }

    pub fn set_folder(&self, project_id: &str, folder: &str, account_id: &str) {
        let _ = self
            .database
            .project_set_folder(project_id, folder, account_id);
    }

    pub fn folder_for(&self, project_id: &str) -> String {
        if let Some(entry) = self.get(project_id)
            && let Some(folder) = entry.folder
        {
            return folder;
        }
        if project_id == DEFAULT_PROJECT {
            DEFAULT_FOLDER.to_string()
        } else {
            project_id.to_string()
        }
    }

    pub fn delete(&self, project_id: &str) -> bool {
        self.database.project_delete(project_id).unwrap_or(false)
    }

    pub fn all(&self) -> Vec<ProjectRecord> {
        self.database.project_all()
    }

    /// Only the projects owned by one account (what the dashboard lists).
    pub fn all_for(&self, account_id: &str) -> Vec<ProjectRecord> {
        self.database.project_all_for(account_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn open_db(directory: &std::path::Path) -> Arc<Database> {
        Database::open(&directory.join("bridge.db"), directory).unwrap()
    }

    #[test]
    fn project_store_crud_and_folder_for() {
        let directory = tempdir().unwrap();
        let store = ProjectStore::new(open_db(directory.path()));

        assert_eq!(store.folder_for("default"), "General");
        assert_eq!(store.folder_for("pong"), "pong");

        store.touch("pong", "default");
        store.set_folder("pong", "Others/Pong", "default");
        store.set_url("pong", "https://muse.ai/thread/123", "default");

        // A store on a reopened DB sees the same rows.
        let reloaded = ProjectStore::new(open_db(directory.path()));
        assert_eq!(reloaded.folder_for("pong"), "Others/Pong");
        assert_eq!(
            reloaded.get("pong").unwrap().url.as_deref(),
            Some("https://muse.ai/thread/123")
        );
        assert!(reloaded.delete("pong"));
        assert!(!reloaded.delete("pong"));
    }

    #[test]
    fn project_store_records_owner_and_filters_by_account() {
        let directory = tempdir().unwrap();
        let store = ProjectStore::new(open_db(directory.path()));

        store.touch("pong", "default");
        store.set_url("pong", "https://muse.ai/thread/123", "default");
        store.touch("other", "tes");
        store.set_folder("other", "Others", "tes");

        let defs = store.all_for("default");
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].id, "pong");
        assert_eq!(defs[0].entry.account_id.as_deref(), Some("default"));

        let tes = store.all_for("tes");
        assert_eq!(tes.len(), 1);
        assert_eq!(tes[0].id, "other");
        assert_eq!(tes[0].entry.account_id.as_deref(), Some("tes"));

        // A touch never moves a project to another account.
        store.touch("pong", "tes");
        assert_eq!(
            store.get("pong").unwrap().account_id.as_deref(),
            Some("default")
        );

        // Setting a new thread URL re-assigns the owner to the setter.
        store.set_url("pong", "https://muse.ai/thread/456", "tes");
        assert_eq!(
            store.get("pong").unwrap().account_id.as_deref(),
            Some("tes")
        );
        assert!(store.all_for("default").is_empty());
        assert_eq!(store.all_for("tes").len(), 2);
    }
}
