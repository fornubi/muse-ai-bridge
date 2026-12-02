use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::db::Database;

/// Id of the built-in account that owns the pre-existing `profile/` folder.
/// It always exists, so the current login keeps working with no migration.
pub const DEFAULT_ACCOUNT: &str = "default";
/// Folder (relative to the base directory) that holds the default account's login.
pub const DEFAULT_PROFILE_DIR: &str = "profile";

/// One account as stored in the `accounts` table of `bridge.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountEntry {
    /// Display name shown in the dashboard.
    pub name: String,
    /// Browser profile directory, as stored: relative to the base directory, or
    /// absolute. The default account uses `profile`; new accounts use
    /// `profiles/<id>`.
    pub profile_dir: String,
}

/// One account as served by `GET /api/accounts`.
#[derive(Debug, Clone, Serialize)]
pub struct AccountRecord {
    pub id: String,
    pub name: String,
    /// Profile directory as stored (relative or absolute).
    pub profile_dir: String,
    pub active: bool,
    /// Projects owned by this account (for the management page).
    #[serde(default)]
    pub project_count: usize,
}

/// Registry of muse.ai accounts, persisted in the `accounts` table of
/// `bridge.db` (see `crate::db`); the active account is the
/// `meta.active_account` row. The public API is unchanged from the old
/// `accounts.json` store; only the constructor changed.
pub struct AccountStore {
    database: Arc<Database>,
    base_dir: PathBuf,
}

/// Account ids use the same charset as project ids: 1-64 letters, digits,
/// `.`, `_` or `-`. `.` and `..` are rejected (they would escape
/// `profiles/` when building the default profile directory).
pub fn valid_account_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 || id == "." || id == ".." {
        return false;
    }
    id.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || character == '.'
            || character == '_'
            || character == '-'
    })
}

impl AccountStore {
    pub fn new(database: Arc<Database>, base_dir: impl AsRef<Path>) -> Self {
        Self {
            database,
            base_dir: base_dir.as_ref().to_path_buf(),
        }
    }

    /// Resolve a stored profile directory against the base directory. Relative values
    /// live under the base directory; absolute values are used as-is.
    pub fn resolve_profile_dir(&self, stored: &str) -> PathBuf {
        let path = Path::new(stored);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.base_dir.join(path)
        }
    }

    pub fn all(&self) -> Vec<AccountRecord> {
        self.database.account_all()
    }

    pub fn active(&self) -> AccountRecord {
        self.database.account_active()
    }

    pub fn active_id(&self) -> String {
        self.database.account_active_id()
    }

    pub fn get(&self, id: &str) -> Option<AccountRecord> {
        self.database.account_get(id)
    }

    /// Absolute profile directory of an account, or `None` when unknown.
    pub fn profile_dir_for(&self, id: &str) -> Option<PathBuf> {
        self.database
            .account_get(id)
            .map(|record| self.resolve_profile_dir(&record.profile_dir))
    }

    /// Mark an account active. The browser itself is restarted by the
    /// caller; this only flips the marker (persisted), so it must be called
    /// after a successful restart.
    pub fn set_active(&self, id: &str) -> Result<AccountRecord, String> {
        self.database.account_set_active(id)
    }

    /// Register a new account. Its profile directory is `profiles/<id>`; the
    /// folder itself is created lazily by the browser launch (or by
    /// `cargo run -- login` with `PROFILE_DIR=profiles/<id>`).
    pub fn add(&self, id: &str, name: &str) -> Result<AccountRecord, String> {
        self.database.account_add(id, name)
    }

    /// Delete an account and everything that belongs to it (projects,
    /// their chat messages and logs) in one transaction. The caller
    /// removes the profile directory separately. Returns (projects, messages,
    /// logs) deleted.
    pub fn delete_cascade(&self, id: &str) -> Result<(usize, usize, usize), String> {
        self.database.account_delete_cascade(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn open_store(directory: &std::path::Path) -> AccountStore {
        let database = Database::open(&directory.join("bridge.db"), directory).unwrap();
        AccountStore::new(database, directory)
    }

    #[test]
    fn missing_file_creates_default_account_and_persists_it() {
        let directory = tempdir().unwrap();
        let store = open_store(directory.path());

        assert_eq!(store.active_id(), "default");
        let all = store.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, "default");
        assert_eq!(all[0].profile_dir, "profile");
        assert!(all[0].active);

        // The registry survives a reopened DB.
        let reloaded = open_store(directory.path());
        assert_eq!(reloaded.all().len(), 1);
        assert_eq!(reloaded.active_id(), "default");
    }

    #[test]
    fn add_and_switch_round_trip_through_disk() {
        let directory = tempdir().unwrap();
        let store = open_store(directory.path());

        let added = store.add("pribadi", "Pribadi").unwrap();
        assert_eq!(added.profile_dir, "profiles/pribadi");
        assert!(!added.active);

        let switched = store.set_active("pribadi").unwrap();
        assert!(switched.active);
        assert_eq!(store.active_id(), "pribadi");
        assert_eq!(
            store.profile_dir_for("pribadi").unwrap(),
            directory.path().join("profiles/pribadi")
        );

        let reloaded = open_store(directory.path());
        assert_eq!(reloaded.active_id(), "pribadi");
        assert_eq!(reloaded.all().len(), 2);
        assert_eq!(reloaded.get("default").unwrap().profile_dir, "profile");
    }

    #[test]
    fn invalid_ids_and_names_are_rejected() {
        let directory = tempdir().unwrap();
        let store = open_store(directory.path());

        for bad in ["", ".", "..", "a/b", "a b", "a:b", &"x".repeat(65)] {
            assert!(store.add(bad, "Nama").is_err(), "id {bad:?} accepted");
        }
        assert!(store.add("ok", "").is_err());
        assert!(store.add("ok", &"n".repeat(65)).is_err());
        // Duplicate and unknown switch.
        store.add("dupe", "Dupe").unwrap();
        assert!(store.add("dupe", "Lagi").is_err());
        assert!(store.set_active("tidak-ada").is_err());
    }

    #[test]
    fn relative_and_absolute_profile_dirs_resolve() {
        let directory = tempdir().unwrap();
        let store = open_store(directory.path());

        assert_eq!(
            store.profile_dir_for("default").unwrap(),
            directory.path().join("profile")
        );
        assert_eq!(
            store.resolve_profile_dir("profiles/x"),
            directory.path().join("profiles/x")
        );
        // On Windows a leading `/` is relative to the current drive, so
        // the Unix-style absolute case only applies elsewhere.
        #[cfg(windows)]
        assert_eq!(
            store.resolve_profile_dir("D:\\lain\\profil"),
            PathBuf::from("D:\\lain\\profil")
        );
        #[cfg(not(windows))]
        assert_eq!(
            store.resolve_profile_dir("/abs/profil"),
            PathBuf::from("/abs/profil")
        );
    }
}
